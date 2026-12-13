//! The annotated viewer corpus and the scripted host that drives it through the public
//! production driver.
//!
//! This module is test-only. It loads `fixtures/viewer-baseline/annotation.json`, keeps the pinned
//! bytes, spans, items and judgments the corpus declares, and answers a real role request with the
//! annotated content: the access decision of the view, one claim per annotated item that a chunk
//! actually carries, an accepting review, and the judgments the run is meant to make. Every answer
//! travels through `Mind::start_production`, `Mind::ingest_step` and `Mind::ingest_answer`, so the
//! library validates, journals and settles it; nothing here re-implements access, chunking,
//! quotations or settlement.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use mindcore_runtime::ingest::{
    source_identity, DocumentImportResult, DocumentProgressState, IngestRole, IngestStatusView,
    IngestStep, ProductionStart, RoleReply, RoleRequest, SourceDocumentInput,
};
use mindcore_runtime::minds::{self, CreateMind, ProfileInput};
use mindcore_runtime::{
    activation, journal_dir, CallerId, Mind, MindId, MindStore, SpokeReject, SpokeResult,
    TenantAuthorities, TenantRepos,
};
use spoke_schemas::Principal;

pub const FIXTURE: &str = "fixtures/viewer-baseline";
const OWNER: &str = "caller_wren";
const TENANT: &str = "acme";

#[derive(Clone, Debug, Deserialize)]
pub struct Annotation {
    pub views: Vec<View>,
    pub documents: Vec<Document>,
    pub excluded: Vec<Excluded>,
    pub items: Vec<Item>,
    pub judgments: Vec<Judgment>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct View {
    pub id: String,
    pub name: String,
    pub tags: Vec<String>,
    pub description: Option<String>,
    pub aliases: Vec<String>,
    pub kind: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Document {
    pub id: String,
    pub batch: String,
    pub path: String,
    pub file: String,
    pub bytes: usize,
    pub sha256: String,
    pub spans: Vec<Span>,
    pub access: BTreeMap<String, Decision>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Span {
    pub id: String,
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub roles: Vec<String>,
    #[serde(default)]
    pub pm: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Decision {
    pub decision: String,
    #[serde(default)]
    pub quotes: Vec<String>,
    #[serde(default)]
    pub date: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Excluded {
    pub batch: String,
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub bytes: u64,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Item {
    pub id: String,
    pub view: String,
    pub family: String,
    pub date: String,
    pub text: String,
    pub facts: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Judgment {
    pub id: String,
    pub view: String,
    pub date: String,
    pub text: String,
    pub evidence: Vec<String>,
    #[serde(default)]
    pub supersedes: Option<String>,
}

/// Read and validate the pinned corpus: the eleven documents keep the bytes the annotation pins,
/// every span cuts its passage on character boundaries, and the excluded paths declare the reason
/// their bytes justify. This is the byte and annotation integrity of the fixture itself; access,
/// dates, citations and quotations are proven by the driver cases, not by a second rule engine.
pub fn load() -> Corpus {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(FIXTURE);
    let path = root.join("annotation.json");
    let raw =
        fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let annotation: Annotation =
        serde_json::from_str(&raw).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    validate(&annotation, &root)
        .unwrap_or_else(|error| panic!("the pinned corpus is invalid: {error}"));
    Corpus { root, annotation }
}

/// The fixture's own byte and annotation integrity, exposed so a drift case can prove a changed
/// document or a split span is refused.
pub fn validate_for_test(annotation: &Annotation, root: &Path) -> Result<(), String> {
    validate(annotation, root)
}

fn validate(annotation: &Annotation, root: &Path) -> Result<(), String> {
    let mut view_ids = std::collections::BTreeSet::new();
    for view in &annotation.views {
        if !matches!(view.kind.as_str(), "individual" | "collective") {
            return Err(format!("view {} has kind {:?}", view.id, view.kind));
        }
        if view.name.trim().is_empty() {
            return Err(format!("view {} has no name", view.id));
        }
        if !view_ids.insert(view.id.as_str()) {
            return Err(format!("duplicate view {}", view.id));
        }
    }

    let mut document_ids = std::collections::BTreeSet::new();
    for document in &annotation.documents {
        if !matches!(document.batch.as_str(), "october" | "november") {
            return Err(format!(
                "document {} has batch {:?}",
                document.id, document.batch
            ));
        }
        if document.path.is_empty() || document.file.is_empty() {
            return Err(format!("document {} has no path or file", document.id));
        }
        if !document_ids.insert(document.id.as_str()) {
            return Err(format!("duplicate document {}", document.id));
        }
        let bytes = fs::read(root.join(&document.file))
            .map_err(|error| format!("{}: {error}", document.file))?;
        if bytes.len() != document.bytes {
            return Err(format!(
                "{} holds {} bytes, the annotation pins {}",
                document.file,
                bytes.len(),
                document.bytes
            ));
        }
        let digest = sha256_hex(&bytes);
        if digest != document.sha256 {
            return Err(format!(
                "{} hashes {digest}, the annotation pins {}",
                document.file, document.sha256
            ));
        }
        let text = String::from_utf8(bytes)
            .map_err(|error| format!("{} is not UTF-8: {error}", document.file))?;
        let mut span_ids = std::collections::BTreeSet::new();
        for span in &document.spans {
            if span.start > span.end || span.end > text.len() {
                return Err(format!(
                    "span {} has [{}, {}) outside {} ({} bytes)",
                    span.id,
                    span.start,
                    span.end,
                    document.file,
                    text.len()
                ));
            }
            if !text.is_char_boundary(span.start) || !text.is_char_boundary(span.end) {
                return Err(format!(
                    "span {} does not lie on char boundaries of {}",
                    span.id, document.file
                ));
            }
            let passage = &text[span.start..span.end];
            if passage != span.text {
                return Err(format!(
                    "span {} holds {passage:?} at [{}, {}), the annotation says {:?}",
                    span.id, span.start, span.end, span.text
                ));
            }
            if span.roles.is_empty() {
                return Err(format!("span {} carries no role", span.id));
            }
            if span.pm && !span.roles.iter().any(|role| role == "access") {
                return Err(format!(
                    "span {} is marked pm but is not an access line",
                    span.id
                ));
            }
            if !span_ids.insert(span.id.as_str()) {
                return Err(format!("duplicate span {}", span.id));
            }
        }
    }

    let mut excluded_paths = std::collections::BTreeSet::new();
    for entry in &annotation.excluded {
        if !matches!(entry.batch.as_str(), "october" | "november") {
            return Err(format!(
                "excluded {} has batch {:?}",
                entry.path, entry.batch
            ));
        }
        if !matches!(
            entry.kind.as_str(),
            "pdf" | "image" | "audio" | "text" | "system"
        ) {
            return Err(format!("excluded {} has type {:?}", entry.path, entry.kind));
        }
        if (entry.reason == "empty_file") != (entry.bytes == 0) {
            return Err(format!(
                "excluded {} declares {} bytes for reason {:?}",
                entry.path, entry.bytes, entry.reason
            ));
        }
        if !excluded_paths.insert((entry.batch.as_str(), entry.path.as_str())) {
            return Err(format!("duplicate excluded path {:?}", entry.path));
        }
        if annotation
            .documents
            .iter()
            .any(|document| document.path == entry.path)
        {
            return Err(format!(
                "excluded {} repeats a pinned document path",
                entry.path
            ));
        }
    }

    let mut item_ids = std::collections::BTreeSet::new();
    for item in &annotation.items {
        if !matches!(item.family.as_str(), "memory" | "knowledge") {
            return Err(format!("item {} has family {:?}", item.id, item.family));
        }
        if item.date.is_empty() || item.text.trim().is_empty() {
            return Err(format!("item {} has no date or statement", item.id));
        }
        if !view_ids.contains(item.view.as_str()) {
            return Err(format!("item {} names an unknown view", item.id));
        }
        if !item_ids.insert(item.id.as_str()) {
            return Err(format!("duplicate item {}", item.id));
        }
    }

    let mut judgment_ids = std::collections::BTreeSet::new();
    for judgment in &annotation.judgments {
        if judgment.text.trim().is_empty() || judgment.date.is_empty() {
            return Err(format!("judgment {} has no date or statement", judgment.id));
        }
        if !view_ids.contains(judgment.view.as_str()) {
            return Err(format!("judgment {} names an unknown view", judgment.id));
        }
        if !judgment_ids.insert(judgment.id.as_str()) {
            return Err(format!("duplicate judgment {}", judgment.id));
        }
    }
    // Every supersession chain must name an annotated judgment and reach a root, so a missing
    // referent or a cycle (a self-link included) is refused instead of walked. The judgment count
    // bounds the walk.
    for judgment in &annotation.judgments {
        let mut current = judgment;
        let mut steps = 0usize;
        while let Some(previous) = &current.supersedes {
            steps += 1;
            if steps > annotation.judgments.len() {
                return Err(format!(
                    "judgment {} supersedes a chain that never reaches a root",
                    judgment.id
                ));
            }
            current = annotation
                .judgments
                .iter()
                .find(|candidate| &candidate.id == previous)
                .ok_or_else(|| {
                    format!(
                        "judgment {} supersedes {previous}, which is not annotated",
                        judgment.id
                    )
                })?;
        }
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The corpus, indexed by the ids the annotation gives it. `entry` derives a document's content
/// identity from its exact bytes.
pub struct Corpus {
    pub root: PathBuf,
    pub annotation: Annotation,
}

impl Corpus {
    pub fn view(&self, id: &str) -> &View {
        self.annotation
            .views
            .iter()
            .find(|view| view.id == id)
            .unwrap_or_else(|| panic!("view {id} is annotated"))
    }

    pub fn document(&self, id: &str) -> &Document {
        self.annotation
            .documents
            .iter()
            .find(|document| document.id == id)
            .unwrap_or_else(|| panic!("document {id} is annotated"))
    }

    pub fn bytes(&self, id: &str) -> String {
        fs::read_to_string(self.root.join(&self.document(id).file))
            .unwrap_or_else(|error| panic!("{}: {error}", self.document(id).file))
    }

    pub fn digest(&self, id: &str) -> String {
        blake3::hash(self.bytes(id).as_bytes()).to_hex().to_string()
    }

    /// The document entry id the gate derives from this document's exact bytes.
    pub fn entry(&self, id: &str) -> String {
        source_identity(&self.bytes(id)).entry_id
    }

    pub fn span(&self, span_id: &str) -> (&Document, &Span) {
        for document in &self.annotation.documents {
            if let Some(span) = document.spans.iter().find(|span| span.id == span_id) {
                return (document, span);
            }
        }
        panic!("span {span_id} is annotated")
    }

    pub fn item(&self, id: &str) -> &Item {
        self.annotation
            .items
            .iter()
            .find(|item| item.id == id)
            .unwrap_or_else(|| panic!("item {id} is annotated"))
    }

    pub fn judgment(&self, id: &str) -> &Judgment {
        self.annotation
            .judgments
            .iter()
            .find(|judgment| judgment.id == id)
            .unwrap_or_else(|| panic!("judgment {id} is annotated"))
    }

    pub fn decision(&self, document: &str, view: &str) -> &Decision {
        self.document(document)
            .access
            .get(view)
            .unwrap_or_else(|| panic!("document {document} has no decision for {view}"))
    }

    pub fn document_ids(&self, batch: &str) -> Vec<&str> {
        self.annotation
            .documents
            .iter()
            .filter(|document| document.batch == batch)
            .map(|document| document.id.as_str())
            .collect()
    }

    /// The annotated access answer: the decision, its receipt quotes in full and its date quote.
    pub fn decision_value(&self, document: &str, view: &str) -> Value {
        let decision = self.decision(document, view);
        let anchors: Vec<String> = decision
            .quotes
            .iter()
            .map(|quote| self.span(quote).1.text.clone())
            .collect();
        let date = decision
            .date
            .as_ref()
            .map(|span| self.span(span).1.text.clone());
        json!({
            "access": decision.decision,
            "anchors": anchors,
            "date_quote": date,
        })
    }

    /// The claim one annotated item makes, when the chunk really carries every fact it quotes.
    pub fn claim_value(&self, item: &Item, chunk: &str) -> Option<Value> {
        let mut facts = Vec::with_capacity(item.facts.len());
        for fact in &item.facts {
            let (_, span) = self.span(fact);
            if chunk.matches(span.text.as_str()).count() != 1 {
                return None;
            }
            facts.push(span.text.clone());
        }
        let kind = match item.family.as_str() {
            "memory" => "observation",
            _ => "condition",
        };
        Some(json!({
            "family": item.family,
            "kind": kind,
            "text": item.text,
            "as_of": item.date,
            "facts": facts,
            "prior": [],
        }))
    }

    /// The items a view settles from one chunk: only those whose whole fact set the chunk carries,
    /// because the library locates every fact inside the chunk being read.
    pub fn claims_for(&self, view: &str, document: &str, chunk: &str) -> Vec<Value> {
        self.annotation
            .items
            .iter()
            .filter(|item| item.view == view)
            .filter(|item| {
                item.facts
                    .iter()
                    .all(|fact| self.span(fact).0.id == document)
            })
            .filter_map(|item| self.claim_value(item, chunk))
            .collect()
    }
}

/// The judgment target one judgment keeps across its revisions: the earliest judgment of the chain
/// it supersedes. The corpus lists judgments, not targets; a target is the synthesis's own stable
/// handle, so two judgments of one view with different subjects keep different targets.
pub fn target_of(corpus: &Corpus, id: &str) -> String {
    let mut current = corpus.judgment(id);
    while let Some(previous) = &current.supersedes {
        current = corpus.judgment(previous);
    }
    current.id.clone()
}

/// One real tenant authority, store and journal root, with the owner's handles over them.
pub struct Harness<'a> {
    _dir: TempDir,
    _authorities: Arc<TenantAuthorities>,
    _authority: Arc<mindcore_runtime::TenantDb>,
    repos: Arc<TenantRepos>,
    pub store: MindStore,
    journal: PathBuf,
    owner: CallerId,
    principal: Principal,
    corpus: &'a Corpus,
}

impl<'a> Harness<'a> {
    pub async fn open(corpus: &'a Corpus) -> Self {
        let dir = TempDir::new().expect("a temporary authority root");
        let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
        let authority = ok(authorities.for_tenant(TENANT).await);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        ok(repos.for_tenant(TENANT).await);
        ok(activation::activate(&authority.connection).await);
        let store = MindStore::open(&authority.directory.join("authority.sqlite3"))
            .await
            .expect("the authority store");
        let journal = dir.path().join("journal");
        fs::create_dir_all(&journal).expect("the journal medium");
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": {"mindcore": {"tenant": TENANT}},
        }))
        .expect("the host principal");
        Harness {
            _dir: dir,
            _authorities: authorities,
            _authority: authority,
            repos,
            store,
            journal,
            owner: CallerId::new(OWNER),
            principal,
            corpus,
        }
    }

    /// The annotated definition one view is created from.
    pub fn definition(&self, view: &str) -> &View {
        self.corpus.view(view)
    }

    /// A Mind with its annotated definition saved, and its one primary Subject.
    pub async fn mind(&self, view: &str) -> (String, String) {
        let definition = self.definition(view);
        let created = ok(minds::create(
            &self.store,
            &CreateMind {
                mind_id: None,
                display_name: Some(definition.name.clone()),
                owner: self.owner.clone(),
            },
        )
        .await);
        let id = created.id.clone();
        let subject = self.save_profile(&id, view).await;
        (id.as_str().to_owned(), subject)
    }

    pub async fn save_profile(&self, id: &MindId, view: &str) -> String {
        let definition = self.definition(view);
        let input = ProfileInput {
            name: definition.name.clone(),
            tags: definition.tags.clone(),
            description: definition.description.clone(),
            aliases: definition.aliases.clone(),
        };
        ok(minds::save_profile(&self.store, &self.owner, id, &input).await).subject_id
    }

    pub async fn reopen(&self, id: &str) -> Mind {
        ok(Mind::open_authenticated(&self.store, self.principal.clone(), id, &self.repos).await)
            .with_journal_publisher(journal_dir(self.journal.clone()))
    }

    /// Import the named corpus documents in order, each with the relative path the corpus gives it.
    pub async fn import(
        &self,
        mind: &Mind,
        batch: &str,
        corpus: &Corpus,
        documents: &[&str],
    ) -> DocumentImportResult {
        let sources: Vec<SourceDocumentInput> = documents
            .iter()
            .map(|id| SourceDocumentInput {
                bytes: corpus.bytes(id),
                path: Some(corpus.document(id).path.clone()),
            })
            .collect();
        ok(mind.import_source_documents(batch, &sources).await).result
    }

    /// Import one document under the name a test gives it, so a variant of the corpus keeps its
    /// own content identity.
    pub async fn import_named(
        &self,
        mind: &Mind,
        batch: &str,
        path: &str,
        bytes: &str,
    ) -> DocumentImportResult {
        let sources = [SourceDocumentInput {
            bytes: bytes.to_owned(),
            path: Some(path.to_owned()),
        }];
        ok(mind.import_source_documents(batch, &sources).await).result
    }
}

pub fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

/// One role call the driver made, as the test reads it back.
#[derive(Clone)]
pub struct Observed {
    pub role: IngestRole,
    pub document: Option<String>,
}

/// A scripted answer that must be refused, queued for one role and, when it names one, one
/// document. The queued answer is tried once; the correct answer follows on the same call. A built
/// answer reads the payload the driver sent, so it can name items the batch itself settled.
pub struct Fault {
    role: IngestRole,
    document: Option<String>,
    reply: FaultReply,
    used: bool,
}

enum FaultReply {
    Fixed(RoleReply),
    Built(Box<dyn FnMut(&Value) -> RoleReply>),
}

/// One corpus run scripted from the annotation.
pub struct Case<'a> {
    corpus: &'a Corpus,
    view: &'a str,
    plans: Vec<DocPlan>,
    judgments: Vec<&'a str>,
    explicit: Vec<Value>,
    reopen_each: bool,
    faults: Vec<Fault>,
    pub observed: Vec<Observed>,
    pub refusals: Vec<SpokeReject>,
    /// Every annotated item this Mind settled, keyed by the corpus's own item id.
    pub items: BTreeMap<String, String>,
}

struct DocPlan {
    entry: String,
    document: String,
    /// The access answer a variant document carries instead of the annotation's.
    decision: Option<Value>,
}

impl<'a> Case<'a> {
    /// Script one run over the already imported documents, in their import order.
    pub fn new(
        corpus: &'a Corpus,
        view: &'a str,
        import: &DocumentImportResult,
        documents: &[&str],
    ) -> Self {
        assert_eq!(
            import.documents.len(),
            documents.len(),
            "one admitted document per named corpus document"
        );
        let plans = import
            .documents
            .iter()
            .zip(documents)
            .map(|(admitted, document)| {
                assert_eq!(
                    admitted.entry_id,
                    corpus.entry(document),
                    "the import admitted the corpus document's own content identity"
                );
                DocPlan {
                    entry: admitted.entry_id.clone(),
                    document: (*document).to_owned(),
                    decision: None,
                }
            })
            .collect();
        Case {
            corpus,
            view,
            plans,
            judgments: Vec::new(),
            explicit: Vec::new(),
            reopen_each: false,
            faults: Vec::new(),
            observed: Vec::new(),
            refusals: Vec::new(),
            items: BTreeMap::new(),
        }
    }

    /// Script one run over one document whose bytes differ from the corpus, so its access answer
    /// is the one the test supplies instead of the annotation's.
    pub fn variant(
        corpus: &'a Corpus,
        view: &'a str,
        import: &DocumentImportResult,
        document: &'a str,
        decision: Value,
    ) -> Self {
        let mut plans = Vec::new();
        for admitted in &import.documents {
            plans.push(DocPlan {
                entry: admitted.entry_id.clone(),
                document: document.to_owned(),
                decision: Some(decision.clone()),
            });
        }
        Case {
            corpus,
            view,
            plans,
            judgments: Vec::new(),
            explicit: Vec::new(),
            reopen_each: false,
            faults: Vec::new(),
            observed: Vec::new(),
            refusals: Vec::new(),
            items: BTreeMap::new(),
        }
    }

    /// The judgments this run's synthesis proposes, by corpus id, in order.
    pub fn with_judgments(mut self, judgments: &[&'a str]) -> Self {
        self.judgments = judgments.to_vec();
        self
    }

    /// Judgments whose evidence ids the test already knows, such as a repeat of a judgment settled
    /// before this run.
    pub fn with_explicit_judgments(mut self, judgments: Vec<Value>) -> Self {
        self.explicit = judgments;
        self
    }

    /// Close and reopen the handle after every answer, so the whole run proves it resumes from the
    /// journal alone.
    pub fn reopening_each_answer(mut self) -> Self {
        self.reopen_each = true;
        self
    }

    pub fn fault(&mut self, role: IngestRole, document: Option<&str>, reply: RoleReply) {
        let named = document.map(|document| {
            self.entry_of(document)
                .unwrap_or_else(|| panic!("document {document} is not in this run"))
        });
        self.faults.push(Fault {
            role,
            document: named,
            reply: FaultReply::Fixed(reply),
            used: false,
        });
    }

    /// Queue an answer built from the payload the driver sent.
    pub fn build_fault(
        &mut self,
        role: IngestRole,
        document: Option<&str>,
        builder: impl FnMut(&Value) -> RoleReply + 'static,
    ) {
        let named = document.map(|document| {
            self.entry_of(document)
                .unwrap_or_else(|| panic!("document {document} is not in this run"))
        });
        self.faults.push(Fault {
            role,
            document: named,
            reply: FaultReply::Built(Box::new(builder)),
            used: false,
        });
    }

    /// The state one document of this run reports, by the corpus name the test uses for it.
    pub fn state(&self, status: &IngestStatusView, document: &str) -> DocumentProgressState {
        let entry = self
            .entry_of(document)
            .unwrap_or_else(|| panic!("document {document} is in this run"));
        status
            .documents
            .iter()
            .find(|progress| progress.document_id == entry)
            .unwrap_or_else(|| panic!("the run reports document {document}"))
            .state
    }

    pub fn entry_of(&self, document: &str) -> Option<String> {
        self.plans
            .iter()
            .find(|plan| plan.document == document)
            .map(|plan| plan.entry.clone())
    }

    pub fn calls(&self, role: IngestRole) -> impl Iterator<Item = &Observed> {
        self.observed.iter().filter(move |call| call.role == role)
    }

    /// Drive the run to its finished status, reopening the handle after every answer.
    pub async fn run(
        &mut self,
        harness: &Harness<'_>,
        mind_id: &str,
        run_id: &str,
        import: &DocumentImportResult,
    ) -> IngestStatusView {
        let mut handle = harness.reopen(mind_id).await;
        ok(handle
            .start_production(&ProductionStart {
                run_id: run_id.to_owned(),
                import: import.clone(),
                source_note: None,
            })
            .await);
        for _ in 0..4_000 {
            let step = ok(handle.ingest_step(run_id).await);
            match step {
                IngestStep::Finished(status) => return status,
                IngestStep::Needs(request) => {
                    let reply = self.reply(&request);
                    match handle.ingest_answer(run_id, &request.call_id, &reply).await {
                        SpokeResult::Ok(_) => {}
                        SpokeResult::Reject(reject) => self.refusals.push(reject),
                    }
                }
            }
            if self.reopen_each {
                handle = harness.reopen(mind_id).await;
            }
        }
        panic!("run {run_id} did not finish inside the scripted bound")
    }

    pub fn reply(&mut self, request: &RoleRequest) -> RoleReply {
        let payload: Value = serde_json::from_str(&request.payload).expect("a JSON payload");
        self.observed.push(Observed {
            role: request.role,
            document: request.document_id.clone(),
        });
        if let Some(index) = self.faults.iter().position(|fault| {
            !fault.used && fault.role == request.role && fault.document == request.document_id
        }) {
            self.faults[index].used = true;
            return match &mut self.faults[index].reply {
                FaultReply::Fixed(reply) => reply.clone(),
                FaultReply::Built(builder) => builder(&payload),
            };
        }
        let document = request
            .document_id
            .as_ref()
            .and_then(|entry| self.plans.iter().find(|plan| &plan.entry == entry))
            .map(|plan| plan.document.clone());
        match request.role {
            IngestRole::Access => {
                let document = document.expect("an access call names its document");
                let plan = self
                    .plans
                    .iter()
                    .find(|plan| plan.document == document)
                    .expect("the access document is in this run");
                RoleReply::Output(match &plan.decision {
                    Some(decision) => decision.clone(),
                    None => self.corpus.decision_value(&document, self.view),
                })
            }
            IngestRole::Extractor => {
                let document = document.expect("an extractor call names its document");
                let chunk = payload["chunk_text"].as_str().unwrap_or_default();
                RoleReply::Output(json!({
                    "claims": self.corpus.claims_for(self.view, &document, chunk),
                }))
            }
            IngestRole::Reviewer if request.document_id.is_none() => {
                let judgments = payload["judgments"].as_array().cloned().unwrap_or_default();
                RoleReply::Output(accepting(&judgments))
            }
            IngestRole::Reviewer => {
                let claims = payload["claims"].as_array().cloned().unwrap_or_default();
                RoleReply::Output(accepting(&claims))
            }
            IngestRole::Synthesis => {
                RoleReply::Output(json!({ "judgments": self.judgments(&payload) }))
            }
        }
    }

    /// The judgments this batch makes, resolved against the items the payload carries.
    fn judgments(&mut self, payload: &Value) -> Vec<Value> {
        let batch = payload["batch_items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        self.register_items(&batch);
        if !self.explicit.is_empty() {
            return self.explicit.clone();
        }
        let currents = payload["current_judgments"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        self.judgments
            .clone()
            .into_iter()
            .map(|id| {
                let judgment = self.corpus.judgment(id);
                let evidence: Vec<String> = judgment
                    .evidence
                    .iter()
                    .map(|cited| {
                        let text = &self.corpus.item(cited).text;
                        batch
                            .iter()
                            .find(|item| item["text"] == text.as_str())
                            .and_then(|item| item["id"].as_str())
                            .map(str::to_owned)
                            .unwrap_or_else(|| {
                                panic!(
                                    "judgment {id} cites {cited}, which this batch does not carry"
                                )
                            })
                    })
                    .collect();
                let supersedes = judgment.supersedes.as_ref().map(|previous| {
                    let text = &self.corpus.judgment(previous).text;
                    currents
                        .iter()
                        .find(|current| current["statement"] == text.as_str())
                        .and_then(|current| current["id"].as_str())
                        .unwrap_or_else(|| {
                            panic!("judgment {id} supersedes {previous}, which has no current id")
                        })
                });
                json!({
                    "target": target_of(self.corpus, id),
                    "statement": judgment.text,
                    "as_of": judgment.date,
                    "supersedes": supersedes,
                    "evidence": evidence,
                })
            })
            .collect()
    }

    /// Remember which runtime id each annotated item settled under, by its annotated statement.
    fn register_items(&mut self, batch: &[Value]) {
        for item in batch {
            let Some(text) = item["text"].as_str() else {
                continue;
            };
            let Some(id) = item["id"].as_str() else {
                continue;
            };
            if let Some(annotated) = self
                .corpus
                .annotation
                .items
                .iter()
                .find(|annotated| annotated.text == text && annotated.view == self.view)
            {
                self.items.insert(annotated.id.clone(), id.to_owned());
            }
        }
    }
}

/// One accepting review for the claims or judgments the call carried.
fn accepting(decided: &[Value]) -> Value {
    json!({
        "decisions": decided
            .iter()
            .enumerate()
            .map(|(index, _)| json!({ "index": index, "action": "accept", "reason": "supported" }))
            .collect::<Vec<_>>(),
    })
}

/// The document state of one corpus document in a finished run.
pub fn progress(
    status: &IngestStatusView,
    corpus: &Corpus,
    document: &str,
) -> DocumentProgressState {
    let entry = corpus.entry(document);
    status
        .documents
        .iter()
        .find(|document| document.document_id == entry)
        .unwrap_or_else(|| panic!("the run reports document {document}"))
        .state
}

/// The Memory records one Subject settled, read through the public record list.
pub async fn memory_records(mind: &Mind, subject: &str) -> Vec<Value> {
    let request: spoke_schemas::MemoryRecordsListRequest = serde_json::from_value(json!({
        "space_id": mind.row().id.as_str(),
        "subject_id": subject,
        "selection": { "mode": "subject_all" },
    }))
    .expect("a record list request");
    let response = ok(mind.list_records(&request).await);
    let value = serde_json::to_value(&response).expect("the record page serializes");
    value["records"].as_array().cloned().unwrap_or_default()
}

/// The Memory record one item settled under, or a panic naming what the record list held instead.
pub async fn memory_record(mind: &Mind, subject: &str, id: &str) -> Value {
    let records = memory_records(mind, subject).await;
    records
        .iter()
        .find(|record| record["record_id"].as_str() == Some(id))
        .cloned()
        .unwrap_or_else(|| panic!("the record {id} is not in {records:#?}"))
}

/// The Knowledge entry one item settled under.
pub async fn knowledge_entry(mind: &Mind, id: &str) -> Value {
    let entry = ok(mind.knowledge_get(id, None).await);
    serde_json::to_value(&entry).expect("the entry serializes")
}

/// The provenance one settled item carries: the document the first fact cuts from, and the quoted
/// span with its date and full fact reference set. Records and entries keep it as the claim wrote
/// it, under `source_anchor` and the `mindcore` namespace.
pub struct Provenance<'a> {
    pub source_id: Option<&'a str>,
    pub quote_span: &'a Value,
}

pub fn item_provenance(item: &Value) -> Provenance<'_> {
    fn find_quote_span(value: &Value) -> Option<&Value> {
        match value {
            Value::Object(members) => members
                .get("quote_span")
                .or_else(|| members.values().find_map(find_quote_span)),
            Value::Array(items) => items.iter().find_map(find_quote_span),
            _ => None,
        }
    }
    fn find_source_id(value: &Value) -> Option<&str> {
        match value {
            Value::Object(members) => members
                .get("source_id")
                .and_then(Value::as_str)
                .or_else(|| members.values().find_map(find_source_id)),
            Value::Array(items) => items.iter().find_map(find_source_id),
            _ => None,
        }
    }
    Provenance {
        source_id: find_source_id(item),
        quote_span: find_quote_span(item)
            .unwrap_or_else(|| panic!("the settled item carries no quote span: {item:#?}")),
    }
}
