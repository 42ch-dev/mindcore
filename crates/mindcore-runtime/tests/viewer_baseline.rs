//! Temporary fixture-contract validation for the approved viewer baseline. The eleven documents
//! keep the bytes the annotated corpus pins; every span cuts its passage; each document carries one
//! access decision per perspective with its receipt quote and date span; every item's date is
//! written where its receipt allows it; every judgment cites settled items of its own perspective
//! and names what it supersedes; §5.3 private passages stay out of the perspectives they exclude;
//! and the scripted replies of P1–P5 and N1–N8 keep their expected outcome.
//!
//! These checks validate the fixture contract only. The annotation is the pre-agreed input for the
//! viewer tasks, and this file proves it is internally consistent with its pinned bytes; it is not
//! an access or inference compliance test, and no shipped code implements these rules yet. The
//! production consumers in the next layers must carry the behavioral cases. The separate profile
//! test at the end is product-backed: it runs the real store and runtime profile APIs, and no
//! model, provider or prompt is involved.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_runtime::minds::{self, CreateMind, ProfileInput};
use mindcore_sqlite::minds::primary_subject_of;
use mindcore_sqlite::MindStore;
use spoke_operations::{SpokeRejectCode, SpokeResult};

const FIXTURE: &str = "fixtures/viewer-baseline";

#[derive(Clone, Debug, Deserialize)]
struct Annotation {
    views: Vec<View>,
    documents: Vec<Document>,
    excluded: Vec<Excluded>,
    private_passages: Vec<PrivatePassage>,
    items: Vec<Item>,
    judgments: Vec<Judgment>,
    cases: Vec<Case>,
}

#[derive(Clone, Debug, Deserialize)]
struct View {
    id: String,
    name: String,
    tags: Vec<String>,
    description: Option<String>,
    aliases: Vec<String>,
    kind: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Document {
    id: String,
    batch: String,
    path: String,
    r4_key: String,
    file: String,
    bytes: usize,
    sha256: String,
    spans: Vec<Span>,
    access: BTreeMap<String, Decision>,
}

#[derive(Clone, Debug, Deserialize)]
struct Span {
    id: String,
    start: usize,
    end: usize,
    text: String,
    roles: Vec<String>,
    #[serde(default)]
    pm: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct Decision {
    decision: String,
    #[serde(default)]
    quotes: Vec<String>,
    #[serde(default)]
    date: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Excluded {
    batch: String,
    path: String,
    #[serde(rename = "type")]
    kind: String,
    bytes: u64,
    reason: String,
}

/// A §5.3 private passage: the spans it covers, the views that may hold it, the items it requires
/// and the views it must stay out of. `leak_quotes` are exact substrings of the pinned spans, so a
/// withheld item or judgment that copies one is caught at the byte level, not by a keyword rule.
#[derive(Clone, Debug, Deserialize)]
struct PrivatePassage {
    id: String,
    document: String,
    spans: Vec<String>,
    open_to: Vec<String>,
    #[serde(default)]
    required_by: Vec<String>,
    withheld_from: Vec<String>,
    leak_quotes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Item {
    id: String,
    view: String,
    family: String,
    date: String,
    text: String,
    facts: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Judgment {
    id: String,
    view: String,
    date: String,
    text: String,
    evidence: Vec<String>,
    #[serde(default)]
    supersedes: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Case {
    id: String,
    expect: String,
    kind: String,
    view: String,
    #[serde(default)]
    document: Option<String>,
    #[serde(default)]
    decision: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    claim: Option<String>,
    #[serde(default)]
    span: Option<String>,
    #[serde(default)]
    anchors: Vec<String>,
    #[serde(default)]
    judgment: Option<String>,
    #[serde(default)]
    repeats: Option<String>,
    #[serde(default)]
    evidence: Vec<String>,
    #[serde(default)]
    as_of: Option<String>,
    #[serde(default)]
    documents: Vec<String>,
    #[serde(default, rename = "none")]
    no_receipt: Vec<String>,
    #[serde(default)]
    seed: Option<String>,
    #[serde(default)]
    strip: Vec<String>,
    #[serde(default)]
    variants: Vec<CaseVariant>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseVariant {
    why: String,
    #[serde(default)]
    anchors: Vec<String>,
    #[serde(default)]
    raw_anchor: Option<String>,
    #[serde(default)]
    raw_fact: Option<String>,
    #[serde(default)]
    cites: Vec<String>,
    #[serde(default)]
    seed: Option<String>,
    #[serde(default)]
    document: Option<String>,
}

/// Temporary fixture-contract validation, not product behavior: the annotation and the bytes it
/// names, indexed once so the fixture's own consistency can be checked. A real consumer in the
/// next layers replaces this check.
struct FixtureContract<'a> {
    annotation: &'a Annotation,
    view_ids: BTreeSet<&'a str>,
    view_by_id: BTreeMap<&'a str, &'a View>,
    document_by_id: BTreeMap<&'a str, &'a Document>,
    document_text: BTreeMap<&'a str, String>,
    span_by_id: BTreeMap<&'a str, (&'a Document, &'a Span)>,
    item_by_id: BTreeMap<&'a str, &'a Item>,
    judgment_by_id: BTreeMap<&'a str, &'a Judgment>,
}

impl<'a> FixtureContract<'a> {
    fn load(annotation: &'a Annotation, root: &Path) -> Result<Self, String> {
        let mut view_by_id = BTreeMap::new();
        for view in &annotation.views {
            if !matches!(view.kind.as_str(), "individual" | "collective") {
                return Err(format!("view {} has kind {:?}", view.id, view.kind));
            }
            if view.name.trim().is_empty() {
                return Err(format!("view {} has no name", view.id));
            }
            if view_by_id.insert(view.id.as_str(), view).is_some() {
                return Err(format!("duplicate view {}", view.id));
            }
        }
        let view_ids = view_by_id.keys().copied().collect();

        let mut document_by_id = BTreeMap::new();
        let mut document_text = BTreeMap::new();
        let mut span_by_id = BTreeMap::new();
        for document in &annotation.documents {
            if !matches!(document.batch.as_str(), "october" | "november") {
                return Err(format!(
                    "document {} has batch {:?}",
                    document.id, document.batch
                ));
            }
            if document.path.is_empty() || document.r4_key.is_empty() {
                return Err(format!("document {} has no path or r4 key", document.id));
            }
            if document_by_id
                .insert(document.id.as_str(), document)
                .is_some()
            {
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
                if span_by_id
                    .insert(span.id.as_str(), (document, span))
                    .is_some()
                {
                    return Err(format!("duplicate span {}", span.id));
                }
            }
            document_text.insert(document.id.as_str(), text);
        }

        let mut excluded_paths = BTreeSet::new();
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
            if !matches!(
                entry.reason.as_str(),
                "unsupported_pdf"
                    | "unsupported_image"
                    | "unsupported_audio"
                    | "empty_file"
                    | "hidden_or_system"
                    | "temp_file"
            ) {
                return Err(format!(
                    "excluded {} has reason {:?}",
                    entry.path, entry.reason
                ));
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

        let mut item_by_id = BTreeMap::new();
        for item in &annotation.items {
            if !matches!(item.family.as_str(), "memory" | "knowledge") {
                return Err(format!("item {} has family {:?}", item.id, item.family));
            }
            if item.date.is_empty() || item.text.trim().is_empty() {
                return Err(format!("item {} has no date or statement", item.id));
            }
            if item_by_id.insert(item.id.as_str(), item).is_some() {
                return Err(format!("duplicate item {}", item.id));
            }
        }

        let mut judgment_by_id = BTreeMap::new();
        for judgment in &annotation.judgments {
            if judgment.text.trim().is_empty() || judgment.date.is_empty() {
                return Err(format!("judgment {} has no date or statement", judgment.id));
            }
            if judgment_by_id
                .insert(judgment.id.as_str(), judgment)
                .is_some()
            {
                return Err(format!("duplicate judgment {}", judgment.id));
            }
        }

        Ok(FixtureContract {
            annotation,
            view_ids,
            view_by_id,
            document_by_id,
            document_text,
            span_by_id,
            item_by_id,
            judgment_by_id,
        })
    }

    /// Validate the fixture contract (temporary until a real consumer exists).
    fn check_fixture_contract(&self) -> Result<(), String> {
        self.check_perspectives()?;
        self.check_private_passages()?;
        self.check_cases()
    }

    fn view(&self, id: &str) -> Result<&'a View, String> {
        self.view_by_id
            .get(id)
            .copied()
            .ok_or_else(|| format!("unknown view {id}"))
    }

    fn document(&self, id: &str) -> Result<&'a Document, String> {
        self.document_by_id
            .get(id)
            .copied()
            .ok_or_else(|| format!("unknown document {id}"))
    }

    fn text(&self, id: &str) -> Result<&str, String> {
        self.document_text
            .get(id)
            .map(String::as_str)
            .ok_or_else(|| format!("unknown document {id}"))
    }

    fn span(&self, id: &str) -> Result<(&'a Document, &'a Span), String> {
        self.span_by_id
            .get(id)
            .copied()
            .ok_or_else(|| format!("unknown span {id}"))
    }

    fn item(&self, id: &str) -> Result<&'a Item, String> {
        self.item_by_id
            .get(id)
            .copied()
            .ok_or_else(|| format!("unknown item {id}"))
    }

    fn judgment(&self, id: &str) -> Result<&'a Judgment, String> {
        self.judgment_by_id
            .get(id)
            .copied()
            .ok_or_else(|| format!("unknown judgment {id}"))
    }

    fn decision<'b>(&self, document: &'b Document, view: &str) -> Result<&'b Decision, String> {
        document
            .access
            .get(view)
            .ok_or_else(|| format!("document {} has no decision for view {view}", document.id))
    }

    fn time_texts<'b>(&self, document: &'b Document) -> impl Iterator<Item = &'b str> {
        document
            .spans
            .iter()
            .filter(|span| span.roles.iter().any(|role| role == "time"))
            .map(|span| span.text.as_str())
    }

    fn fact_texts<'s>(&'s self, facts: &'s [String]) -> Result<Vec<&'s str>, String> {
        facts
            .iter()
            .map(|fact| self.span(fact).map(|(_, span)| span.text.as_str()))
            .collect()
    }

    /// The texts a date may be written in: the item's fact spans and the time spans of their
    /// documents. A judgment uses the same set through the items it cites.
    fn date_texts<'s>(&'s self, facts: &'s [String]) -> Result<Vec<&'s str>, String> {
        let mut texts = Vec::new();
        for fact in facts {
            let (document, span) = self.span(fact)?;
            texts.push(span.text.as_str());
            texts.extend(self.time_texts(document));
        }
        Ok(texts)
    }

    fn judgment_date_texts<'s>(&'s self, judgment: &'s Judgment) -> Result<Vec<&'s str>, String> {
        let mut texts = Vec::new();
        for cited in &judgment.evidence {
            texts.extend(self.date_texts(&self.item(cited)?.facts)?);
        }
        Ok(texts)
    }

    fn check_perspectives(&self) -> Result<(), String> {
        for document in &self.annotation.documents {
            if document.access.len() != self.view_ids.len() {
                return Err(format!(
                    "document {} carries {} decisions, one per view is expected",
                    document.id,
                    document.access.len()
                ));
            }
            let text = self.text(&document.id)?;
            for view in &self.view_ids {
                let decision = self.decision(document, view)?;
                match decision.decision.as_str() {
                    "none" => {
                        if !decision.quotes.is_empty() || decision.date.is_some() {
                            return Err(format!(
                                "document {} is none for {view} but carries a quote or a date",
                                document.id
                            ));
                        }
                    }
                    "experienced" | "learned" | "receipt" | "own_record" => {
                        if decision.quotes.is_empty() {
                            return Err(format!(
                                "document {} is {} for {view} without a receipt quote",
                                document.id, decision.decision
                            ));
                        }
                        for quote in &decision.quotes {
                            let (quoted, span) = self.span(quote)?;
                            if quoted.id != document.id {
                                return Err(format!(
                                    "document {} quotes {quote} of another document",
                                    document.id
                                ));
                            }
                            if span.text.is_empty() || occurrences(text, &span.text) != 1 {
                                return Err(format!(
                                    "document {}: quote {quote} does not occur exactly once",
                                    document.id
                                ));
                            }
                        }
                        let date = decision.date.as_deref().ok_or_else(|| {
                            format!(
                                "document {} is {} for {view} without a date span",
                                document.id, decision.decision
                            )
                        })?;
                        let (dated, span) = self.span(date)?;
                        if dated.id != document.id || !span.roles.iter().any(|role| role == "time")
                        {
                            return Err(format!(
                                "document {}: date span {date} is not a time span of the same document",
                                document.id
                            ));
                        }
                    }
                    other => {
                        return Err(format!(
                            "document {} has unknown decision {other:?} for {view}",
                            document.id
                        ))
                    }
                }
            }
        }

        for item in &self.annotation.items {
            if !self.view_ids.contains(item.view.as_str()) {
                return Err(format!("item {} names unknown view {}", item.id, item.view));
            }
            if item.facts.is_empty() || item.facts.len() > 8 {
                return Err(format!(
                    "item {} carries {} facts, one to eight is the bound",
                    item.id,
                    item.facts.len()
                ));
            }
            for fact in &item.facts {
                let (document, _) = self.span(fact)?;
                if self.decision(document, &item.view)?.decision == "none" {
                    return Err(format!(
                        "item {} quotes {fact} from a document with no receipt for {}",
                        item.id, item.view
                    ));
                }
            }
            if !states_date(&self.date_texts(&item.facts)?, &item.date) {
                return Err(format!(
                    "item {} is dated {:?}, which no fact span or allowed date span writes",
                    item.id, item.date
                ));
            }
        }

        for judgment in &self.annotation.judgments {
            if !self.view_ids.contains(judgment.view.as_str()) {
                return Err(format!(
                    "judgment {} names unknown view {}",
                    judgment.id, judgment.view
                ));
            }
            if judgment.evidence.is_empty() || judgment.evidence.len() > 8 {
                return Err(format!(
                    "judgment {} cites {} items, one to eight is the bound",
                    judgment.id,
                    judgment.evidence.len()
                ));
            }
            for cited in &judgment.evidence {
                let item = self
                    .item(cited)
                    .map_err(|error| format!("judgment {} cited item: {error}", judgment.id))?;
                if item.view != judgment.view {
                    return Err(format!(
                        "judgment {} cites item {cited} of another view",
                        judgment.id
                    ));
                }
            }
            if let Some(previous) = &judgment.supersedes {
                if previous == &judgment.id {
                    return Err(format!("judgment {} supersedes itself", judgment.id));
                }
                let earlier = self.judgment(previous)?;
                if earlier.view != judgment.view {
                    return Err(format!(
                        "judgment {} supersedes a judgment of another view",
                        judgment.id
                    ));
                }
                if earlier.supersedes.is_some() {
                    return Err(format!(
                        "judgment {} supersedes {previous}, which is itself a revision",
                        judgment.id
                    ));
                }
            }
            if !states_date(&self.judgment_date_texts(judgment)?, &judgment.date) {
                return Err(format!(
                    "judgment {} is dated {:?}, which no fact span or allowed date span writes",
                    judgment.id, judgment.date
                ));
            }
        }
        Ok(())
    }

    /// §5.3: a private passage is open to the views it names and withheld from the others. A
    /// withheld view may neither cite one of its spans nor copy one of its exact private quotes
    /// into an item or a judgment; an item it requires must belong to an open view and cite it.
    fn check_private_passages(&self) -> Result<(), String> {
        let mut ids = BTreeSet::new();
        for row in &self.annotation.private_passages {
            if !ids.insert(row.id.as_str()) {
                return Err(format!("duplicate private passage {}", row.id));
            }
            let document = self.document(&row.document)?;
            if row.spans.is_empty() {
                return Err(format!("private passage {} names no span", row.id));
            }
            let mut span_texts = Vec::new();
            for id in &row.spans {
                let (owner, span) = self.span(id)?;
                if owner.id != document.id {
                    return Err(format!(
                        "private passage {}: span {id} is not in {}",
                        row.id, document.id
                    ));
                }
                span_texts.push(span.text.as_str());
            }
            let open: BTreeSet<&str> = row.open_to.iter().map(String::as_str).collect();
            let withheld: BTreeSet<&str> = row.withheld_from.iter().map(String::as_str).collect();
            for view in open.iter().chain(withheld.iter()) {
                self.view(view)?;
            }
            if !open.is_disjoint(&withheld) {
                return Err(format!(
                    "private passage {} is both open and withheld for a view",
                    row.id
                ));
            }
            let split: BTreeSet<&str> = open.union(&withheld).copied().collect();
            if split != self.view_ids {
                return Err(format!(
                    "private passage {} does not split the views",
                    row.id
                ));
            }
            if row.leak_quotes.is_empty() {
                return Err(format!("private passage {} names no private quote", row.id));
            }
            for quote in &row.leak_quotes {
                if quote.is_empty() || !span_texts.iter().any(|text| text.contains(quote.as_str()))
                {
                    return Err(format!(
                        "private passage {}: {quote:?} is not a quote of its pinned spans",
                        row.id
                    ));
                }
            }
            for required in &row.required_by {
                let item = self.item(required)?;
                if !open.contains(item.view.as_str()) {
                    return Err(format!(
                        "private passage {}: required item {} is not open to {}",
                        row.id, required, item.view
                    ));
                }
                if !item
                    .facts
                    .iter()
                    .any(|fact| row.spans.iter().any(|span| span == fact))
                {
                    return Err(format!(
                        "private passage {}: required item {} cites none of its spans",
                        row.id, required
                    ));
                }
            }
            for item in &self.annotation.items {
                if !withheld.contains(item.view.as_str()) {
                    continue;
                }
                for fact in &item.facts {
                    if row.spans.iter().any(|span| span == fact) {
                        return Err(format!(
                            "private passage {}: item {} of {} cites {fact}",
                            row.id, item.id, item.view
                        ));
                    }
                }
                if let Some(quote) = row
                    .leak_quotes
                    .iter()
                    .find(|quote| item.text.contains(quote.as_str()))
                {
                    return Err(format!(
                        "private passage {}: item {} of {} copies {quote:?}",
                        row.id, item.id, item.view
                    ));
                }
            }
            for judgment in &self.annotation.judgments {
                if !withheld.contains(judgment.view.as_str()) {
                    continue;
                }
                if let Some(quote) = row
                    .leak_quotes
                    .iter()
                    .find(|quote| judgment.text.contains(quote.as_str()))
                {
                    return Err(format!(
                        "private passage {}: judgment {} of {} copies {quote:?}",
                        row.id, judgment.id, judgment.view
                    ));
                }
            }
        }
        Ok(())
    }

    fn check_cases(&self) -> Result<(), String> {
        let mut ids = BTreeSet::new();
        for case in &self.annotation.cases {
            if !ids.insert(case.id.as_str()) {
                return Err(format!("duplicate case {}", case.id));
            }
            if !matches!(case.expect.as_str(), "accept" | "refuse" | "unchanged") {
                return Err(format!(
                    "case {} is not marked accept, refuse or unchanged: {:?}",
                    case.id, case.expect
                ));
            }
            self.view(&case.view)?;
            if case.expect == "unchanged" && case.kind != "judgment" {
                return Err(format!(
                    "case {} is unchanged but is not a judgment",
                    case.id
                ));
            }
            let document = match &case.document {
                Some(id) => Some(self.document(id)?),
                None => None,
            };
            if let (Some(document), Some(decision)) = (document, &case.decision) {
                // N2 removes the receipt line itself, so its attempted decision is `none`.
                let removed_receipt = case.reason.as_deref() == Some("receipt_absent");
                if !removed_receipt && self.decision(document, &case.view)?.decision != *decision {
                    return Err(format!(
                        "case {}: decision does not match the sheet",
                        case.id
                    ));
                }
            }
            if let Some(span) = &case.span {
                let (owner, _) = self.span(span)?;
                if document.is_some_and(|document| owner.id != document.id) {
                    return Err(format!(
                        "case {}: span {span} is outside its document",
                        case.id
                    ));
                }
            }
            // The case's own inputs are the scripted replies Tasks 4–6 will run; here they must
            // resolve, and the accepted examples must still rest on the sheet's receipts.
            match case.kind.as_str() {
                "access" => {
                    let document =
                        document.ok_or_else(|| format!("case {} has no document", case.id))?;
                    let sheet = self.decision(document, &case.view)?;
                    if case.expect == "accept" {
                        if sheet.decision == "none" || case.anchors != sheet.quotes {
                            return Err(format!(
                                "case {}: anchors do not match the receipt",
                                case.id
                            ));
                        }
                    } else if case.variants.is_empty() {
                        return Err(format!("case {} carries no refused variants", case.id));
                    } else {
                        // N4's malformed inputs are pinned to this document: absent is zero
                        // occurrences and twice is exactly two, never the mere presence of a field.
                        let text = self.text(&document.id)?;
                        for variant in &case.variants {
                            let pinned = match variant.why.as_str() {
                                "quote_missing" => {
                                    variant.anchors.is_empty() && variant.raw_anchor.is_none()
                                }
                                "quote_absent" => {
                                    variant.raw_anchor.as_deref().is_some_and(|raw| {
                                        !raw.is_empty() && occurrences(text, raw) == 0
                                    })
                                }
                                "quote_twice" => variant.raw_anchor.as_deref().is_some_and(|raw| {
                                    !raw.is_empty() && occurrences(text, raw) == 2
                                }),
                                _ => false,
                            };
                            if !pinned {
                                return Err(format!(
                                    "case {}: receipt variant {:?} is not pinned to {}",
                                    case.id, variant.why, document.id
                                ));
                            }
                        }
                    }
                }
                "claim" => {
                    let document =
                        document.ok_or_else(|| format!("case {} has no document", case.id))?;
                    let sheet = self.decision(document, &case.view)?;
                    if let Some(claim) = &case.claim {
                        let item = self.item(claim)?;
                        let span = case.span.as_deref().unwrap_or_default();
                        if case.expect != "accept"
                            || item.view != case.view
                            || !item.facts.iter().any(|fact| fact == span)
                            || self.span(span)?.0.id != document.id
                            || sheet.decision == "none"
                            || case.anchors != sheet.quotes
                        {
                            return Err(format!(
                                "case {}: claim {claim} does not stand on its receipt and fact",
                                case.id
                            ));
                        }
                    } else if let Some(decision) =
                        case.decision.as_deref().filter(|value| *value != "none")
                    {
                        // N5: the receipt holds; the malformed fact quote is the scripted
                        // input the documents leg refuses.
                        if sheet.decision != decision || case.variants.is_empty() {
                            return Err(format!(
                                "case {}: the receipted claim does not name its malformed input",
                                case.id
                            ));
                        }
                        // N5's malformed inputs are pinned to this document: absent is zero
                        // occurrences and twice is exactly two.
                        let text = self.text(&document.id)?;
                        for variant in &case.variants {
                            let pinned = match variant.why.as_str() {
                                "fact_absent" => variant.raw_fact.as_deref().is_some_and(|raw| {
                                    !raw.is_empty() && occurrences(text, raw) == 0
                                }),
                                "fact_twice" => variant.raw_fact.as_deref().is_some_and(|raw| {
                                    !raw.is_empty() && occurrences(text, raw) == 2
                                }),
                                _ => false,
                            };
                            if !pinned {
                                return Err(format!(
                                    "case {}: fact variant {:?} is not pinned to {}",
                                    case.id, variant.why, document.id
                                ));
                            }
                        }
                    } else {
                        let no_receipt = sheet.decision == "none"
                            || (case.reason.as_deref() == Some("receipt_absent")
                                && !case.strip.is_empty()
                                && sheet.quotes == case.strip);
                        if case.expect != "refuse" || !no_receipt {
                            return Err(format!(
                                "case {}: the claim's document has a receipt for {}",
                                case.id, case.view
                            ));
                        }
                        if case.reason.as_deref() == Some("mention_only") {
                            // A name in the text is a mention, not access (B2).
                            let text = self.text(&document.id)?;
                            if !self
                                .view(&case.view)?
                                .aliases
                                .iter()
                                .any(|alias| !alias.is_empty() && text.contains(alias.as_str()))
                            {
                                return Err(format!(
                                    "case {}: {} names no alias of {}",
                                    case.id, document.id, case.view
                                ));
                            }
                        }
                    }
                }
                "judgment" => {
                    if let Some(id) = &case.judgment {
                        let judgment = self.judgment(id)?;
                        if judgment.view != case.view || case.expect == "unchanged" {
                            return Err(format!(
                                "case {}: judgment {id} is not an accepted or refused judgment of this view",
                                case.id
                            ));
                        }
                        if case.expect == "accept" {
                            if case.reason.as_deref() == Some("revision_appended") {
                                let previous = judgment.supersedes.as_ref().ok_or_else(|| {
                                    format!("case {}: {id} supersedes nothing", case.id)
                                })?;
                                if self.judgment(previous)?.evidence.is_empty() {
                                    return Err(format!(
                                        "case {}: the superseded judgment cites nothing",
                                        case.id
                                    ));
                                }
                            }
                            if case.reason.as_deref() == Some("date_from_document_span") {
                                let mut facts = Vec::new();
                                for cited in &judgment.evidence {
                                    facts.extend(self.item(cited)?.facts.iter().cloned());
                                }
                                if states_date(&self.fact_texts(&facts)?, &judgment.date)
                                    || !states_date(
                                        &self.judgment_date_texts(judgment)?,
                                        &judgment.date,
                                    )
                                {
                                    return Err(format!(
                                        "case {}: the accepted date is not written where the document allows it",
                                        case.id
                                    ));
                                }
                            }
                        } else if let Some(as_of) = &case.as_of {
                            if states_date(&self.judgment_date_texts(judgment)?, as_of) {
                                return Err(format!(
                                    "case {}: {as_of:?} is written where the receipt allows it",
                                    case.id
                                ));
                            }
                        }
                    } else if let Some(repeats) = &case.repeats {
                        if case.expect != "unchanged" {
                            return Err(format!(
                                "case {} repeats a judgment but is not marked unchanged",
                                case.id
                            ));
                        }
                        if case.seed.as_deref() != Some("evidence_from_earlier_run") {
                            return Err(format!(
                                "case {} repeats a judgment without earlier-run evidence",
                                case.id
                            ));
                        }
                        let repeated = self.judgment(repeats)?;
                        if repeated.view != case.view {
                            return Err(format!(
                                "case {} repeats judgment {repeats} of another view",
                                case.id
                            ));
                        }
                        if self
                            .annotation
                            .judgments
                            .iter()
                            .any(|other| other.supersedes.as_deref() == Some(repeated.id.as_str()))
                        {
                            return Err(format!(
                                "case {} repeats {repeats}, which is no longer the current judgment",
                                case.id
                            ));
                        }
                        if case.evidence.is_empty()
                            || case.evidence.iter().any(|cited| {
                                self.item(cited)
                                    .map(|item| item.view.as_str())
                                    .unwrap_or_default()
                                    != case.view
                            })
                        {
                            return Err(format!(
                                "case {} cites no settled evidence of its view",
                                case.id
                            ));
                        }
                    } else {
                        if case.variants.is_empty() {
                            return Err(format!("case {} carries no refused variants", case.id));
                        }
                        for variant in &case.variants {
                            if variant
                                .seed
                                .as_deref()
                                .is_some_and(|seed| seed != "document_uncertain")
                            {
                                return Err(format!("case {} has unknown seed", case.id));
                            }
                            if variant.cites.is_empty() {
                                return Err(format!("case {} cites nothing", case.id));
                            }
                            for cited in &variant.cites {
                                let item = self.item(cited)?;
                                match variant.why.as_str() {
                                    "foreign_item" => {
                                        if item.view == case.view {
                                            return Err(format!(
                                                "case {}: item {cited} belongs to the citing view",
                                                case.id
                                            ));
                                        }
                                    }
                                    "unsettled_item" => {
                                        if item.view != case.view {
                                            return Err(format!(
                                                "case {}: unsettled item {cited} is not of the citing view",
                                                case.id
                                            ));
                                        }
                                        let document = self.document(
                                            variant.document.as_deref().ok_or_else(|| {
                                                format!(
                                                    "case {} names no uncertain document",
                                                    case.id
                                                )
                                            })?,
                                        )?;
                                        let prefix = format!("{}.", document.id);
                                        if !item.facts.iter().any(|fact| fact.starts_with(&prefix))
                                        {
                                            return Err(format!(
                                                "case {}: item {cited} rests on no span of {}",
                                                case.id, document.id
                                            ));
                                        }
                                    }
                                    other => {
                                        return Err(format!(
                                            "case {} has unknown citation variant {other:?}",
                                            case.id
                                        ))
                                    }
                                }
                            }
                        }
                    }
                }
                "documents" => {
                    if case.expect != "accept" || case.documents.is_empty() {
                        return Err(format!(
                            "case {}: the document enumeration is not an accepted list",
                            case.id
                        ));
                    }
                    for id in &case.documents {
                        let decision = self.decision(self.document(id)?, &case.view)?;
                        if decision.decision == "none"
                            && !case.no_receipt.iter().any(|none| none == id)
                        {
                            return Err(format!(
                                "case {}: {id} has no receipt but is not declared none",
                                case.id
                            ));
                        }
                    }
                    for id in &case.no_receipt {
                        if self.decision(self.document(id)?, &case.view)?.decision != "none" {
                            return Err(format!(
                                "case {}: {id} is declared none but the sheet decides otherwise",
                                case.id
                            ));
                        }
                    }
                }
                other => return Err(format!("case {} has unknown kind {other:?}", case.id)),
            }
        }
        Ok(())
    }
}

fn states_date(texts: &[&str], date: &str) -> bool {
    !date.is_empty()
        && texts.iter().any(|text| {
            text.match_indices(date).any(|(at, _)| {
                // A date never matches only as the tail of a longer number: 1 月 is not 11 月.
                !text[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|before| before.is_ascii_digit())
            })
        })
}

fn occurrences(text: &str, needle: &str) -> usize {
    text.matches(needle).count()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn load_fixture_contract() -> (Annotation, PathBuf) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(FIXTURE);
    let path = root.join("annotation.json");
    let raw =
        fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let annotation =
        serde_json::from_str(&raw).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    (annotation, root)
}

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn reject_code<T>(result: SpokeResult<T>) -> SpokeRejectCode {
    match result {
        SpokeResult::Reject(reject) => reject.code,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

fn view_of<'a>(annotation: &'a Annotation, id: &str) -> &'a View {
    annotation
        .views
        .iter()
        .find(|view| view.id == id)
        .expect("annotated view")
}

fn profile_of(view: &View) -> ProfileInput {
    ProfileInput {
        name: view.name.clone(),
        tags: view.tags.clone(),
        description: view.description.clone(),
        aliases: view.aliases.clone(),
    }
}

fn create(name: &str) -> CreateMind {
    CreateMind {
        mind_id: None,
        display_name: Some(name.to_owned()),
        owner: CallerId::new("caller_wren"),
    }
}

/// Temporary fixture-contract validation, not product behavior.
#[test]
fn temporary_fixture_contract_matches_its_annotation() {
    let (annotation, root) = load_fixture_contract();
    if let Err(error) = FixtureContract::load(&annotation, &root)
        .and_then(|fixture| fixture.check_fixture_contract())
    {
        panic!("the fixture contract is inconsistent: {error}");
    }
}

/// The annotated individual and collective definitions are real profile input: each saves once,
/// reads back with its name, tags, description and aliases, binds the one primary Subject derived
/// from its own Mind, and both survive a reopen. No provider is involved.
#[tokio::test]
async fn annotated_definitions_save_reopen_and_bind_isolated_subjects() {
    let (annotation, _root) = load_fixture_contract();
    let individual = view_of(&annotation, "A");
    let collective = view_of(&annotation, "C");
    assert_eq!(individual.kind, "individual");
    assert_eq!(collective.kind, "collective");

    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("minds.db");
    let store = MindStore::open(&path).await.expect("open store");
    let owner = CallerId::new("caller_wren");

    let person = ok(minds::create(&store, &create(&individual.name)).await);
    let station = ok(minds::create(&store, &create(&collective.name)).await);
    assert_ne!(person.id.as_str(), station.id.as_str());

    // A definition belongs to its own Mind: neither starts with the other's.
    assert_eq!(ok(minds::profile(&store, &owner, &person.id).await), None);
    assert_eq!(ok(minds::profile(&store, &owner, &station.id).await), None);

    let person_saved =
        ok(minds::save_profile(&store, &owner, &person.id, &profile_of(individual)).await);
    assert_eq!(person_saved.name, individual.name);
    assert_eq!(person_saved.tags, individual.tags);
    assert_eq!(person_saved.description, individual.description);
    assert_eq!(person_saved.aliases, individual.aliases);
    assert_eq!(person_saved.subject_id, primary_subject_of(&person.id));
    assert_eq!(person_saved.digest.len(), 64);
    assert_eq!(
        ok(minds::profile(&store, &owner, &person.id).await),
        Some(person_saved.clone())
    );
    assert_eq!(
        ok(minds::profile(&store, &owner, &station.id).await),
        None,
        "another Mind's definition stays unset"
    );

    let station_saved =
        ok(minds::save_profile(&store, &owner, &station.id, &profile_of(collective)).await);
    assert_eq!(station_saved.name, collective.name);
    assert_eq!(station_saved.tags, collective.tags);
    assert_eq!(station_saved.description, collective.description);
    assert_eq!(station_saved.aliases, collective.aliases);
    assert_eq!(station_saved.subject_id, primary_subject_of(&station.id));
    assert_ne!(person_saved.subject_id, station_saved.subject_id);

    // A replay returns the stored definition; other content conflicts and rewrites nothing.
    assert_eq!(
        ok(minds::save_profile(&store, &owner, &station.id, &profile_of(collective)).await),
        station_saved.clone()
    );
    let mut edited = profile_of(collective);
    edited.description = Some("Edited after the first save.".to_owned());
    assert_eq!(
        reject_code(minds::save_profile(&store, &owner, &station.id, &edited).await),
        SpokeRejectCode::IdempotencyConflict
    );
    assert_eq!(
        ok(minds::profile(&store, &owner, &station.id).await),
        Some(station_saved.clone())
    );

    // Reopen the same file: both definitions and the Subject each binds survive.
    store.close().await;
    let reopened = MindStore::open(&path).await.expect("reopen store");
    assert_eq!(
        ok(minds::profile(&reopened, &owner, &person.id).await),
        Some(person_saved.clone())
    );
    assert_eq!(
        ok(minds::profile(&reopened, &owner, &station.id).await),
        Some(station_saved)
    );
    assert_eq!(person_saved.subject_id, primary_subject_of(&person.id));
    reopened.close().await;
}

/// Temporary fixture-contract drift, not product behavior: each mutation must be refused.
#[test]
fn temporary_fixture_contract_drift_is_refused() {
    let (annotation, root) = load_fixture_contract();

    // A span that cuts a multi-byte character is not a passage.
    let mut changed = annotation.clone();
    changed
        .documents
        .iter_mut()
        .find(|document| document.id == "D1")
        .and_then(|document| document.spans.iter_mut().find(|span| span.id == "D1.3"))
        .expect("span D1.3")
        .start += 1;
    expect_refusal(&changed, &root, "char boundaries");

    // The pinned length is the oracle for the document file.
    let mut changed = annotation.clone();
    changed
        .documents
        .iter_mut()
        .find(|document| document.id == "D6")
        .expect("document D6")
        .bytes += 1;
    expect_refusal(&changed, &root, "the annotation pins");

    let mut changed = annotation.clone();
    changed
        .documents
        .iter_mut()
        .find(|document| document.id == "D1")
        .expect("document D1")
        .access
        .remove("B");
    expect_refusal(&changed, &root, "one per view");

    let mut changed = annotation.clone();
    let receipt = changed
        .documents
        .iter_mut()
        .find(|document| document.id == "D4")
        .expect("document D4")
        .access
        .get_mut("A")
        .expect("A's D4 decision");
    receipt.quotes.clear();
    expect_refusal(&changed, &root, "without a receipt quote");

    let mut changed = annotation.clone();
    changed
        .items
        .iter_mut()
        .find(|item| item.id == "cy-m1")
        .expect("item cy-m1")
        .date = "12 月 25 日".to_owned();
    expect_refusal(&changed, &root, "dated");

    let mut changed = annotation.clone();
    changed
        .judgments
        .iter_mut()
        .find(|judgment| judgment.id == "cy-c2")
        .expect("judgment cy-c2")
        .evidence
        .push("cy-c99".to_owned());
    expect_refusal(&changed, &root, "cited item");

    // §5.3: a withheld item may not copy a private quote, and a quote must cut a pinned span.
    let mut changed = annotation.clone();
    changed
        .items
        .iter_mut()
        .find(|item| item.id == "xt-m8")
        .expect("item xt-m8")
        .text = "在站务会议上听到程野汇报：北坡 11 枚球果，结实良好。".to_owned();
    expect_refusal(&changed, &root, "copies");

    let mut changed = annotation.clone();
    changed.private_passages[0].leak_quotes[0] = "北坡结实一般。".to_owned();
    expect_refusal(&changed, &root, "is not a quote of its pinned spans");

    let mut changed = annotation.clone();
    changed
        .excluded
        .iter_mut()
        .find(|entry| entry.reason == "empty_file")
        .expect("the empty entry")
        .bytes = 1;
    expect_refusal(&changed, &root, "declares 1 bytes");

    // N4/N5's malformed inputs are pinned by occurrence count, not by field presence: a raw
    // anchor that occurs once is neither absent nor twice.
    let mut changed = annotation.clone();
    variant_mut(case_mut(&mut changed, "N4"), "quote_absent").raw_anchor =
        Some("会议决定".to_owned());
    expect_refusal(&changed, &root, "is not pinned to");

    let mut changed = annotation.clone();
    variant_mut(case_mut(&mut changed, "N4"), "quote_twice").raw_anchor =
        Some("会议决定".to_owned());
    expect_refusal(&changed, &root, "is not pinned to");

    let mut changed = annotation.clone();
    variant_mut(case_mut(&mut changed, "N5"), "fact_absent").raw_fact = Some("会议决定".to_owned());
    expect_refusal(&changed, &root, "is not pinned to");

    let mut changed = annotation.clone();
    variant_mut(case_mut(&mut changed, "N5"), "fact_twice").raw_fact = Some("会议决定".to_owned());
    expect_refusal(&changed, &root, "is not pinned to");

    let mut changed = annotation.clone();
    case_mut(&mut changed, "N4").expect = "maybe".to_owned();
    expect_refusal(&changed, &root, "accept, refuse or unchanged");

    // N8 is the successful no-op: both a failure and a plain acceptance are wrong labels.
    for wrong in ["accept", "refuse"] {
        let mut changed = annotation.clone();
        case_mut(&mut changed, "N8").expect = wrong.to_owned();
        expect_refusal(&changed, &root, "not marked unchanged");
    }

    let mut changed = annotation.clone();
    case_mut(&mut changed, "N8").repeats = Some("cy-c1".to_owned());
    expect_refusal(&changed, &root, "no longer the current judgment");

    // N7's unsettled half must be the citing view, resting on the uncertain document.
    let mut changed = annotation.clone();
    variant_mut(case_mut(&mut changed, "N7"), "unsettled_item")
        .cites
        .push("cy-k3".to_owned());
    expect_refusal(&changed, &root, "not of the citing view");

    let mut changed = annotation.clone();
    variant_mut(case_mut(&mut changed, "N7"), "unsettled_item").document = Some("D9".to_owned());
    expect_refusal(&changed, &root, "rests on no span");

    // The foreign half must stay cross-view.
    let mut changed = annotation.clone();
    variant_mut(case_mut(&mut changed, "N7"), "foreign_item")
        .cites
        .push("xt-m5".to_owned());
    expect_refusal(&changed, &root, "belongs to the citing view");
}

fn case_mut<'a>(annotation: &'a mut Annotation, id: &str) -> &'a mut Case {
    annotation
        .cases
        .iter_mut()
        .find(|case| case.id == id)
        .expect("case")
}

fn variant_mut<'a>(case: &'a mut Case, why: &str) -> &'a mut CaseVariant {
    case.variants
        .iter_mut()
        .find(|variant| variant.why == why)
        .expect("case variant")
}

fn expect_refusal(annotation: &Annotation, root: &Path, needle: &str) {
    let error = FixtureContract::load(annotation, root)
        .and_then(|fixture| fixture.check_fixture_contract())
        .expect_err("a malformed annotation must be refused");
    assert!(
        error.contains(needle),
        "expected {needle:?} in the refusal, got {error:?}"
    );
}
