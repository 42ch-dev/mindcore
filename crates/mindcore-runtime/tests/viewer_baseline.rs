//! The pinned viewer baseline: the eleven annotated documents keep the bytes the annotated corpus
//! records, every span cuts its passage out of those bytes, every document carries exactly one
//! access decision per view with a receipt quote and a time span, every item's date is written
//! where its receipt allows it, every judgment cites settled items of its own view and names the
//! judgment it supersedes, and every scripted reply is marked accept or refuse.
//!
//! The checks below are the ones the baseline needs before the first synthesis run: a malformed
//! anchor, a missing decision and an unmarked case are refused, not tolerated. The annotation is
//! the oracle; nothing here re-derives an expected item from model output.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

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

/// A §5.3 private passage: the spans it covers, the views that may hold it, the items it requires,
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

/// The annotation and the bytes it names, indexed once so each check reads the fixture once.
struct Corpus<'a> {
    annotation: &'a Annotation,
    view_ids: BTreeSet<&'a str>,
    view_by_id: BTreeMap<&'a str, &'a View>,
    document_by_id: BTreeMap<&'a str, &'a Document>,
    document_text: BTreeMap<&'a str, String>,
    span_by_id: BTreeMap<&'a str, (&'a Document, &'a Span)>,
    item_by_id: BTreeMap<&'a str, &'a Item>,
    judgment_by_id: BTreeMap<&'a str, &'a Judgment>,
}

impl<'a> Corpus<'a> {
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
            if text.is_empty() {
                return Err(format!("{} is empty", document.file));
            }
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
            let empty = entry.reason == "empty_file";
            if empty != (entry.bytes == 0) {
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

        Ok(Corpus {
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

    fn check(&self) -> Result<(), String> {
        self.check_access()?;
        self.check_items()?;
        self.check_judgments()?;
        self.check_private_passages()?;
        self.check_cases()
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

    fn view(&self, id: &str) -> Result<&'a View, String> {
        self.view_by_id
            .get(id)
            .copied()
            .ok_or_else(|| format!("unknown view {id}"))
    }

    fn decision<'b>(&self, document: &'b Document, view: &str) -> Result<&'b Decision, String> {
        document
            .access
            .get(view)
            .ok_or_else(|| format!("document {} has no decision for view {view}", document.id))
    }

    /// The texts a date may be written in for an item: its fact spans and the time spans of the
    /// documents those facts come from.
    fn item_date_texts(&self, item: &'a Item) -> Result<Vec<String>, String> {
        let mut texts = Vec::new();
        for fact in &item.facts {
            let (document, span) = self.span(fact)?;
            texts.push(span.text.clone());
            for time in document
                .spans
                .iter()
                .filter(|span| span.roles.iter().any(|role| role == "time"))
            {
                texts.push(time.text.clone());
            }
        }
        Ok(texts)
    }

    fn judgment_date_texts(&self, judgment: &'a Judgment) -> Result<Vec<String>, String> {
        let mut texts = Vec::new();
        for cited in &judgment.evidence {
            texts.extend(self.item_date_texts(self.item(cited)?)?);
        }
        Ok(texts)
    }

    fn evidence_fact_texts(&self, judgment: &'a Judgment) -> Result<Vec<String>, String> {
        let mut texts = Vec::new();
        for cited in &judgment.evidence {
            for fact in &self.item(cited)?.facts {
                texts.push(self.span(fact)?.1.text.clone());
            }
        }
        Ok(texts)
    }

    fn check_access(&self) -> Result<(), String> {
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
        Ok(())
    }

    fn check_items(&self) -> Result<(), String> {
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
            let texts = self.item_date_texts(item)?;
            if !states_date(&texts, &item.date) {
                return Err(format!(
                    "item {} is dated {:?}, which no fact span or allowed date span writes",
                    item.id, item.date
                ));
            }
        }
        Ok(())
    }

    fn check_judgments(&self) -> Result<(), String> {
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
            let texts = self.judgment_date_texts(judgment)?;
            if !states_date(&texts, &judgment.date) {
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
            for view in &open {
                self.view(view)?;
            }
            for view in &withheld {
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
            match case.kind.as_str() {
                "access" => self.check_access_case(case)?,
                "claim" => self.check_claim_case(case)?,
                "judgment" => self.check_judgment_case(case)?,
                "documents" => self.check_documents_case(case)?,
                other => return Err(format!("case {} has unknown kind {other:?}", case.id)),
            }
        }
        Ok(())
    }

    fn check_access_case(&self, case: &Case) -> Result<(), String> {
        let document = self.document(
            case.document
                .as_deref()
                .ok_or_else(|| format!("case {} names no document", case.id))?,
        )?;
        let decision = case
            .decision
            .as_deref()
            .ok_or_else(|| format!("case {} names no decision", case.id))?;
        let sheet = self.decision(document, &case.view)?;
        if sheet.decision != decision {
            return Err(format!(
                "case {} attempts {decision:?} where the sheet decides {:?}",
                case.id, sheet.decision
            ));
        }
        let text = self.text(&document.id)?;
        if case.expect == "accept" {
            if sheet.decision == "none" || case.anchors != sheet.quotes {
                return Err(format!(
                    "case {} anchors do not match the receipt quotes of {}",
                    case.id, document.id
                ));
            }
            return Ok(());
        }
        if case.variants.is_empty() {
            return Err(format!("case {} carries no refused variants", case.id));
        }
        for variant in &case.variants {
            match variant.why.as_str() {
                "quote_missing" => {
                    if !variant.anchors.is_empty() || variant.raw_anchor.is_some() {
                        return Err(format!(
                            "case {}: a refused decision without a quote carries one",
                            case.id
                        ));
                    }
                }
                "quote_absent" => {
                    let raw = variant
                        .raw_anchor
                        .as_deref()
                        .ok_or_else(|| format!("case {} names no absent quote", case.id))?;
                    if raw.is_empty() || occurrences(text, raw) != 0 {
                        return Err(format!(
                            "case {}: {raw:?} occurs in {}",
                            case.id, document.id
                        ));
                    }
                }
                "quote_twice" => {
                    let raw = variant
                        .raw_anchor
                        .as_deref()
                        .ok_or_else(|| format!("case {} names no repeated quote", case.id))?;
                    if raw.is_empty() || occurrences(text, raw) < 2 {
                        return Err(format!(
                            "case {}: {raw:?} does not occur twice in {}",
                            case.id, document.id
                        ));
                    }
                }
                other => {
                    return Err(format!(
                        "case {} has unknown receipt variant {other:?}",
                        case.id
                    ))
                }
            }
        }
        Ok(())
    }

    fn check_claim_case(&self, case: &Case) -> Result<(), String> {
        let document = self.document(
            case.document
                .as_deref()
                .ok_or_else(|| format!("case {} names no document", case.id))?,
        )?;
        let text = self.text(&document.id)?;
        if let Some(claim) = &case.claim {
            if case.expect != "accept" {
                return Err(format!(
                    "case {} names a claim but is not marked accept",
                    case.id
                ));
            }
            let item = self.item(claim)?;
            if item.view != case.view {
                return Err(format!(
                    "case {} claims item {claim} of another view",
                    case.id
                ));
            }
            let span = case
                .span
                .as_deref()
                .ok_or_else(|| format!("case {} names no fact span", case.id))?;
            if !item.facts.iter().any(|fact| fact == span) {
                return Err(format!(
                    "case {}: span {span} is not one of {claim}'s facts",
                    case.id
                ));
            }
            let (quoted, _) = self.span(span)?;
            if quoted.id != document.id {
                return Err(format!(
                    "case {}: span {span} is not in {}",
                    case.id, document.id
                ));
            }
            let decision = self.decision(document, &case.view)?;
            if decision.decision == "none" {
                return Err(format!(
                    "case {}: {} has no receipt for {}",
                    case.id, document.id, case.view
                ));
            }
            if case.anchors != decision.quotes {
                return Err(format!(
                    "case {} anchors {:?} do not match the receipt quotes {:?}",
                    case.id, case.anchors, decision.quotes
                ));
            }
            return Ok(());
        }
        if let Some(decision) = case.decision.as_deref().filter(|value| *value != "none") {
            // N5: the receipt holds and the claim's own fact quote is the malformed part.
            let sheet = self.decision(document, &case.view)?;
            if sheet.decision != decision {
                return Err(format!(
                    "case {} attempts {decision:?} where the sheet decides {:?}",
                    case.id, sheet.decision
                ));
            }
            if case.variants.is_empty() {
                return Err(format!("case {} carries no refused variants", case.id));
            }
            for variant in &case.variants {
                let raw = variant
                    .raw_fact
                    .as_deref()
                    .ok_or_else(|| format!("case {} names no fact quote", case.id))?;
                if raw.is_empty() {
                    return Err(format!("case {} names an empty fact quote", case.id));
                }
                match variant.why.as_str() {
                    "fact_absent" => {
                        if occurrences(text, raw) != 0 {
                            return Err(format!(
                                "case {}: {raw:?} occurs in {}",
                                case.id, document.id
                            ));
                        }
                    }
                    "fact_twice" => {
                        if occurrences(text, raw) < 2 {
                            return Err(format!(
                                "case {}: {raw:?} does not occur twice in {}",
                                case.id, document.id
                            ));
                        }
                    }
                    other => {
                        return Err(format!(
                            "case {} has unknown fact variant {other:?}",
                            case.id
                        ))
                    }
                }
            }
            return Ok(());
        }
        // The document has no receipt in this view, so a claim drawn from it has nothing to stand on.
        if case.expect != "refuse" {
            return Err(format!(
                "case {} quotes a document without a receipt but is not marked refuse",
                case.id
            ));
        }
        let span = case
            .span
            .as_deref()
            .ok_or_else(|| format!("case {} names no fact span", case.id))?;
        let (quoted, _) = self.span(span)?;
        if quoted.id != document.id {
            return Err(format!(
                "case {}: span {span} is not in {}",
                case.id, document.id
            ));
        }
        let decision = self.decision(document, &case.view)?;
        if decision.decision == "none" {
            if case.reason.as_deref() == Some("mention_only") {
                let view = self.view(&case.view)?;
                if !view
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
            return Ok(());
        }
        // A receipt that rests on lines the scenario removes leaves the document with no receipt.
        if case.reason.as_deref() == Some("receipt_absent") {
            if case.strip.is_empty() || decision.quotes != case.strip {
                return Err(format!(
                    "case {}: the removed lines are not the receipt of {}",
                    case.id, document.id
                ));
            }
            return Ok(());
        }
        Err(format!(
            "case {} expects no receipt for {} in {}",
            case.id, document.id, case.view
        ))
    }

    fn check_judgment_case(&self, case: &Case) -> Result<(), String> {
        if let Some(id) = &case.judgment {
            let judgment = self.judgment(id)?;
            if judgment.view != case.view {
                return Err(format!(
                    "case {} names judgment {id} of another view",
                    case.id
                ));
            }
            if case.expect == "unchanged" {
                return Err(format!(
                    "case {} names a judgment but is marked unchanged",
                    case.id
                ));
            }
            if case.expect == "accept" {
                match case.reason.as_deref() {
                    Some("revision_appended") => {
                        let previous = judgment.supersedes.as_ref().ok_or_else(|| {
                            format!("case {}: judgment {id} supersedes nothing", case.id)
                        })?;
                        if self.judgment(previous)?.evidence.is_empty() {
                            return Err(format!(
                                "case {}: the superseded judgment cites nothing",
                                case.id
                            ));
                        }
                    }
                    Some("date_from_document_span") => {
                        if states_date(&self.evidence_fact_texts(judgment)?, &judgment.date) {
                            return Err(format!(
                                "case {}: the accepted date is written in a fact span",
                                case.id
                            ));
                        }
                        if !states_date(&self.judgment_date_texts(judgment)?, &judgment.date) {
                            return Err(format!(
                                "case {}: no allowed date span writes the accepted date",
                                case.id
                            ));
                        }
                    }
                    _ => {}
                }
                return Ok(());
            }
            let as_of = case
                .as_of
                .as_deref()
                .ok_or_else(|| format!("case {} names no refused date", case.id))?;
            if states_date(&self.judgment_date_texts(judgment)?, as_of) {
                return Err(format!(
                    "case {}: {as_of:?} is written where the receipt allows it",
                    case.id
                ));
            }
            return Ok(());
        }
        if let Some(seed) = &case.seed {
            if !matches!(
                seed.as_str(),
                "evidence_from_earlier_run" | "document_uncertain"
            ) {
                return Err(format!("case {} has unknown seed {seed:?}", case.id));
            }
        }
        if let Some(repeats) = &case.repeats {
            if case.expect != "unchanged" {
                return Err(format!(
                    "case {} repeats a judgment but is not marked unchanged",
                    case.id
                ));
            }
            if case.seed.as_deref() != Some("evidence_from_earlier_run") {
                return Err(format!(
                    "case {} repeats a judgment but does not declare earlier-run evidence",
                    case.id
                ));
            }
            let judgment = self.judgment(repeats)?;
            if judgment.view != case.view {
                return Err(format!(
                    "case {} repeats judgment {repeats} of another view",
                    case.id
                ));
            }
            if self
                .annotation
                .judgments
                .iter()
                .any(|other| other.supersedes.as_deref() == Some(judgment.id.as_str()))
            {
                return Err(format!(
                    "case {} repeats {repeats}, which is no longer the current judgment",
                    case.id
                ));
            }
            if case.evidence.is_empty() {
                return Err(format!("case {} cites no evidence", case.id));
            }
            for cited in &case.evidence {
                if self.item(cited)?.view != case.view {
                    return Err(format!(
                        "case {} cites item {cited} of another view",
                        case.id
                    ));
                }
            }
            return Ok(());
        }
        if case.expect == "unchanged" {
            return Err(format!(
                "case {} is marked unchanged but repeats no judgment",
                case.id
            ));
        }
        if case.variants.is_empty() {
            return Err(format!("case {} carries no refused variants", case.id));
        }
        for variant in &case.variants {
            if let Some(seed) = &variant.seed {
                if seed != "document_uncertain" {
                    return Err(format!("case {} has unknown seed {seed:?}", case.id));
                }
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
                        let document =
                            self.document(variant.document.as_deref().ok_or_else(|| {
                                format!("case {} names no uncertain document", case.id)
                            })?)?;
                        let prefix = format!("{}.", document.id);
                        if !item.facts.iter().any(|fact| fact.starts_with(&prefix)) {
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
        Ok(())
    }

    fn check_documents_case(&self, case: &Case) -> Result<(), String> {
        if case.expect != "accept" {
            return Err(format!(
                "case {} enumerates documents but is not marked accept",
                case.id
            ));
        }
        if case.documents.is_empty() {
            return Err(format!("case {} enumerates no documents", case.id));
        }
        for id in &case.documents {
            let decision = self.decision(self.document(id)?, &case.view)?;
            if decision.decision == "none" && !case.no_receipt.iter().any(|none| none == id) {
                return Err(format!(
                    "case {}: {id} has no receipt in {} but is not declared none",
                    case.id, case.view
                ));
            }
        }
        for id in &case.no_receipt {
            let decision = self.decision(self.document(id)?, &case.view)?;
            if decision.decision != "none" {
                return Err(format!(
                    "case {}: {id} is declared none for {} but the sheet decides {:?}",
                    case.id, case.view, decision.decision
                ));
            }
        }
        for item in &self.annotation.items {
            if item.view != case.view {
                continue;
            }
            for fact in &item.facts {
                let (document, _) = self.span(fact)?;
                if case.no_receipt.iter().any(|none| none == &document.id) {
                    return Err(format!(
                        "case {}: item {} quotes {fact} from a document that is no receipt of {}",
                        case.id, item.id, case.view
                    ));
                }
            }
        }
        Ok(())
    }
}

fn states_date(texts: &[String], date: &str) -> bool {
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

fn load_fixture() -> (Annotation, PathBuf) {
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

#[test]
fn pinned_baseline_matches_its_annotation() {
    let (annotation, root) = load_fixture();
    if let Err(error) = Corpus::load(&annotation, &root).and_then(|corpus| corpus.check()) {
        panic!("the pinned baseline is inconsistent: {error}");
    }
}

#[test]
fn malformed_annotations_are_refused() {
    let (annotation, root) = load_fixture();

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
    item_mut(&mut changed, "cy-m1").date = "12 月 25 日".to_owned();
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

    let mut changed = annotation.clone();
    case_mut(&mut changed, "N4").expect = "maybe".to_owned();
    expect_refusal(&changed, &root, "accept, refuse or unchanged");

    let mut changed = annotation.clone();
    case_mut(&mut changed, "P1").anchors.clear();
    expect_refusal(&changed, &root, "anchors");

    let mut changed = annotation.clone();
    variant_mut(case_mut(&mut changed, "N4"), "quote_twice").raw_anchor =
        Some("会议决定".to_owned());
    expect_refusal(&changed, &root, "twice");

    let mut changed = annotation.clone();
    changed.excluded[0].reason.clear();
    expect_refusal(&changed, &root, "has reason");

    let mut changed = annotation.clone();
    changed
        .excluded
        .iter_mut()
        .find(|entry| entry.reason == "empty_file")
        .expect("the empty entry")
        .bytes = 1;
    expect_refusal(&changed, &root, "declares 1 bytes");

    // N8 is the successful no-op: both a failure and a plain acceptance are wrong labels.
    for wrong in ["accept", "refuse"] {
        let mut changed = annotation.clone();
        case_mut(&mut changed, "N8").expect = wrong.to_owned();
        expect_refusal(&changed, &root, "not marked unchanged");
    }

    // A repeated statement that is no longer current is not the N8 case.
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

    // §5.3: a withheld item may not copy a private quote, and a quote must cut a pinned span.
    let mut changed = annotation.clone();
    item_mut(&mut changed, "xt-m8").text =
        "在站务会议上听到程野汇报：北坡 11 枚球果，结实良好。".to_owned();
    expect_refusal(&changed, &root, "copies");

    let mut changed = annotation.clone();
    private_passage_mut(&mut changed, "D1.whole").leak_quotes[0] = "北坡结实一般。".to_owned();
    expect_refusal(&changed, &root, "is not a quote of its pinned spans");

    let mut changed = annotation.clone();
    private_passage_mut(&mut changed, "D1.whole")
        .required_by
        .push("xt-m8".to_owned());
    expect_refusal(&changed, &root, "is not open to");

    let mut changed = annotation.clone();
    private_passage_mut(&mut changed, "D1.whole")
        .withheld_from
        .pop();
    expect_refusal(&changed, &root, "does not split the views");
}

fn case_mut<'a>(annotation: &'a mut Annotation, id: &str) -> &'a mut Case {
    annotation
        .cases
        .iter_mut()
        .find(|case| case.id == id)
        .expect("case")
}

fn item_mut<'a>(annotation: &'a mut Annotation, id: &str) -> &'a mut Item {
    annotation
        .items
        .iter_mut()
        .find(|item| item.id == id)
        .expect("item")
}

fn private_passage_mut<'a>(annotation: &'a mut Annotation, id: &str) -> &'a mut PrivatePassage {
    annotation
        .private_passages
        .iter_mut()
        .find(|row| row.id == id)
        .expect("private passage")
}

fn variant_mut<'a>(case: &'a mut Case, why: &str) -> &'a mut CaseVariant {
    case.variants
        .iter_mut()
        .find(|variant| variant.why == why)
        .expect("case variant")
}

fn expect_refusal(annotation: &Annotation, root: &Path, needle: &str) {
    let error = Corpus::load(annotation, root)
        .and_then(|corpus| corpus.check())
        .expect_err("a malformed annotation must be refused");
    assert!(
        error.contains(needle),
        "expected {needle:?} in the refusal, got {error:?}"
    );
}
