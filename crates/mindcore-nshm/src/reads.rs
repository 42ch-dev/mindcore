//! The typed reads a Mind handle answers with: one Knowledge entry, one bounded page of a
//! collection, the Mind's cognition and the Memory recall and record pages.
//!
//! Cursors cross this boundary only as opaque `string | null` values. Their grammar, their
//! bindings and every refusal stay the authority's: a malformed, foreign or moved cursor is the
//! runtime's own `CURSOR_INVALID`, never a silent restart or skip. Open SPOKE bags (an entry's
//! body, anchors and modules; a record's scope, content, provenance and tombstone) cross as
//! `unknown` so no field of the stored value is dropped or reinterpreted here.

use std::num::NonZeroU32;

use mindcore_runtime::{
    Cognition, KnowledgeEntry, MemoryRecallResponse, MemoryRecordsListRequest,
    MemoryRecordsListResponse, Mind, Recall,
};
use nsh_core::JsonValue;
use nsh_core::element::{JsError, JsObject, PropEnum};
use serde_json::Map;

use crate::error::{SpokeRejectCode, invalid_input, resolve};
use crate::types::validate_text;

/// The largest page a Knowledge read answers: the collection-bound limit the knowledge surfaces
/// share.
const MAX_PAGE: u32 = 512;
/// The largest page a Memory read answers: `MemoryAdapter`'s own `max_page_size`, which the
/// authority enforces however the caller asks.
const MAX_MEMORY_PAGE: u32 = 100;

/// How the host asks for one page of a Mind's Knowledge collection.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct KnowledgeListPageOptions {
    /// Rows per page, `1` to `512`; anything else is refused `INVALID_INPUT`.
    pub limit: u32,
    /// The `nextCursor` of the previous page; absent starts at the first row.
    pub cursor: Option<String>,
}

/// One Knowledge entry as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct KnowledgeEntryView {
    /// The entry's stable id.
    pub entry_id: String,
    /// Its open entry type.
    pub entry_type: String,
    /// Its human-stable name.
    pub canonical_name: String,
    /// Its open status.
    pub status: String,
    /// Its optimistic-concurrency revision, when the authority assigned one.
    pub revision: Option<u64>,
    /// The entry id of its holder, when it has an owner.
    pub owner: Option<String>,
    /// Its open disclosure vocabulary value, when it carries one.
    pub disclosure: Option<String>,
    /// Its closed body, with its open `state` map untouched.
    pub body: JsonValue,
    /// The provenance anchor it was published under, when it has one.
    pub source_anchor: Option<JsonValue>,
    /// The adoption provenance of an adopted copy, when it is one.
    pub adoption_anchor: Option<JsonValue>,
    /// Its functional-dialect bag, untouched.
    pub modules: JsonValue,
    /// Its product-namespace bag, untouched.
    pub extensions: JsonValue,
}

/// One page of a Mind's Knowledge collection.
#[derive(Debug, Clone, JsObject)]
pub struct KnowledgeEntryPageView {
    /// The page's rows, in ascending entry-id order.
    pub entries: Vec<KnowledgeEntryView>,
    /// The opaque cursor that continues the walk; absent means the collection's end.
    pub next_cursor: Option<String>,
}

/// This Mind's committed cognition.
#[derive(Debug, Clone, JsObject)]
pub struct CognitionView {
    /// The carrier revision the read served.
    pub carrier_revision: u64,
    /// The carrier's current-view cognition records, in carrier order.
    pub records: Vec<JsonValue>,
    /// The derived `MindState` wire value for this read.
    pub mind_state: JsonValue,
}

/// One Memory recall as the host supplies it.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct RecallInput {
    /// The subject whose records are read.
    pub subject: String,
    /// The read selection member, exactly as the wire carries it.
    pub selection: JsonValue,
    /// Records per page, `1` to `100`; anything else is refused `INVALID_INPUT`.
    pub max_items: u32,
    /// The byte budget of a page, when the caller sets one.
    pub max_bytes: Option<u64>,
    /// The query the authority ranks against, when the caller sends one.
    pub query: Option<String>,
    /// The opaque `nextCursor` of the previous page; absent starts a fresh recall.
    pub cursor: Option<String>,
}

/// One Memory record as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct MemoryRecordView {
    /// The record's provider-assigned id.
    pub record_id: String,
    /// The Mind that holds it.
    pub space_id: String,
    /// The subject it belongs to.
    pub subject_id: String,
    /// Its open kind.
    pub kind: String,
    /// Its optimistic-concurrency revision.
    pub revision: u64,
    /// Its write placement, untouched.
    pub scope: JsonValue,
    /// Its content, untouched.
    pub content: JsonValue,
    /// Who captured it and when, untouched.
    pub provenance: JsonValue,
    /// The tombstone of a deleted record; absent on a live one.
    pub tombstone: Option<JsonValue>,
    /// The RFC 3339 timestamp it was captured at.
    pub created_at: String,
    /// The RFC 3339 timestamp it was last written at.
    pub updated_at: String,
    /// Its product-namespace bag, untouched.
    pub extensions: JsonValue,
}

/// One page of ranked Memory records.
#[derive(Debug, Clone, JsObject)]
pub struct MemoryRecallPageView {
    /// The page's records, in the authority's ranked order.
    pub records: Vec<MemoryRecordView>,
    /// The opaque cursor that continues the walk; absent means the recall's end.
    pub next_cursor: Option<String>,
    /// Whether the budget cut the authorized set.
    #[prop(default)]
    pub truncated: bool,
}

/// The bounded Knowledge read a context pack plans.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct KnowledgeReadPlan {
    /// Rows per release page step, `1` to `512`; absent reads the maximum.
    pub page_size: Option<u32>,
    /// The opaque cursor a previous `knowledgeListPage` answered; absent starts the sequence.
    pub cursor: Option<String>,
}

/// One context pack as the host asks for it.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct RecallContextInput {
    /// The Memory recall the pack serves.
    pub recall: RecallInput,
    /// The byte budget: one token per UTF-8 byte of each packed item.
    pub max_tokens: u32,
    /// The bounded Knowledge read; absent reads the whole collection, page by page.
    pub knowledge: Option<KnowledgeReadPlan>,
}

/// One packed context as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct ContextPackView {
    /// The packed records, in the authority's ranked order.
    pub records: Vec<MemoryRecordView>,
    /// The packed Knowledge entries, in collection order.
    pub knowledge: Vec<KnowledgeEntryView>,
    /// The tokens the whole pack charged.
    pub tokens_used: u64,
}

/// One record list as the host supplies it.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct RecordsListInput {
    /// The subject listed; absent names the handle's own authenticated principal.
    pub subject_id: Option<String>,
    /// The read selection member; absent lists every record of the subject.
    pub scope: Option<JsonValue>,
    /// Whether deleted records are listed too.
    pub include_tombstoned: Option<bool>,
    /// Records per page, `1` to `100`; anything else is refused `INVALID_INPUT`.
    pub limit: Option<u32>,
    /// The opaque `nextCursor` of the previous page; absent starts at the first record.
    pub cursor: Option<String>,
}

/// One page of a subject's Memory records.
#[derive(Debug, Clone, JsObject)]
pub struct MemoryRecordsPageView {
    /// The page's records, in the authority's order.
    pub records: Vec<MemoryRecordView>,
    /// The opaque cursor that continues the walk; absent means the list's end.
    pub next_cursor: Option<String>,
}

/// One entry of this Mind's collection, or its stored revision when `revision` names one.
pub(crate) async fn knowledge_get(
    mind: &Mind,
    entry_id: String,
    revision: Option<u64>,
) -> Result<KnowledgeEntryView, JsError> {
    validate_text(&entry_id, "ENTRY_ID_INVALID", "the entry id")?;
    let entry = resolve(mind.knowledge_get(&entry_id, revision).await)?;
    KnowledgeEntryView::of(entry)
}

/// One keyset page of this Mind's live non-document rows.
pub(crate) async fn knowledge_list_page(
    mind: &Mind,
    options: KnowledgeListPageOptions,
) -> Result<KnowledgeEntryPageView, JsError> {
    let limit = page_size(options.limit, "limit")?;
    let page = resolve(
        mind.knowledge_list_page(limit, options.cursor.as_deref())
            .await,
    )?;
    Ok(KnowledgeEntryPageView {
        entries: page
            .entries
            .into_iter()
            .map(KnowledgeEntryView::of)
            .collect::<Result<_, _>>()?,
        next_cursor: page.next_cursor,
    })
}

/// This Mind's committed cognition, or `null` for a Mind that has judged nothing.
pub(crate) async fn cognition_read(mind: &Mind) -> Result<Option<CognitionView>, JsError> {
    let cognition = resolve(mind.cognition_read().await)?;
    Ok(cognition.map(CognitionView::of))
}

/// One page of this Mind's settled Memory records.
pub(crate) async fn recall(
    mind: &Mind,
    input: RecallInput,
) -> Result<MemoryRecallPageView, JsError> {
    validate_text(&input.subject, "SUBJECT_INVALID", "the subject")?;
    let max_items = u64::from(memory_page_size(input.max_items, "maxItems")?.get());
    let recall = Recall {
        subject: &input.subject,
        selection: &input.selection,
        max_items,
        max_bytes: input.max_bytes,
        query: input.query.as_deref(),
        cursor: input.cursor.as_deref(),
    };
    match resolve(mind.recall(&recall).await)? {
        MemoryRecallResponse::Variant0 {
            records,
            next_cursor,
            truncated,
            ..
        } => Ok(MemoryRecallPageView {
            records: records
                .into_iter()
                .map(|record| MemoryRecordView::of(serde_json::to_value(&record)))
                .collect::<Result<_, _>>()?,
            next_cursor: next_cursor.map(String::from),
            truncated,
        }),
        MemoryRecallResponse::Variant1 { .. } => Err(unexpected(
            "the authority's recall answer is an error envelope",
        )),
    }
}

/// One packed context: the Memory page ranked and the Knowledge collection streamed into the
/// bytes the records left behind.
///
/// The pack reads the Knowledge slot in bounded pages under the plan's `pageSize`, starting after
/// the row its cursor names, and revalidates the whole admitted snapshot before returning: a row
/// or covering grant that moved during provider work is `REVISION_CONFLICT`, never a partial pack.
pub(crate) async fn recall_context(
    mind: &Mind,
    input: RecallContextInput,
) -> Result<ContextPackView, JsError> {
    validate_text(&input.recall.subject, "SUBJECT_INVALID", "the subject")?;
    let max_tokens = match std::num::NonZeroUsize::new(input.max_tokens as usize) {
        Some(max_tokens) => max_tokens,
        None => {
            return Err(invalid_input(
                "MAX_TOKENS_INVALID",
                "`maxTokens` must be at least one",
            ));
        }
    };
    let max_items = u64::from(memory_page_size(input.recall.max_items, "maxItems")?.get());
    let knowledge = input.knowledge.unwrap_or(KnowledgeReadPlan {
        page_size: None,
        cursor: None,
    });
    let page = match knowledge.page_size {
        Some(value) => page_size(value, "pageSize")?,
        None => NonZeroU32::new(MAX_PAGE).expect("the shared page bound"),
    };
    let recall = Recall {
        subject: &input.recall.subject,
        selection: &input.recall.selection,
        max_items,
        max_bytes: input.recall.max_bytes,
        query: input.recall.query.as_deref(),
        cursor: input.recall.cursor.as_deref(),
    };
    let plan = mindcore_runtime::KnowledgeReadPlan {
        page_size: std::num::NonZeroUsize::new(page.get() as usize)
            .expect("a bounded page is positive"),
        cursor: knowledge.cursor,
    };
    let pack = resolve(
        mind.recall_context_with_plan(&recall, max_tokens, &plan)
            .await,
    )?;
    Ok(ContextPackView {
        records: pack
            .records
            .into_iter()
            .map(|record| MemoryRecordView::of(serde_json::to_value(&record)))
            .collect::<Result<_, _>>()?,
        knowledge: pack
            .knowledge
            .into_iter()
            .map(KnowledgeEntryView::of)
            .collect::<Result<_, _>>()?,
        tokens_used: pack.tokens_used as u64,
    })
}

/// One page of one subject's Memory records.
///
/// The subject is the caller's or the handle's own principal when the host names none; the
/// selection defaults to every record of that subject.
pub(crate) async fn records_list(
    mind: &Mind,
    space_id: String,
    principal_id: String,
    input: RecordsListInput,
) -> Result<MemoryRecordsPageView, JsError> {
    let limit = match input.limit {
        Some(limit) => Some(memory_page_size(limit, "limit")?.get()),
        None => None,
    };
    let subject_id = match input.subject_id {
        Some(subject) => {
            validate_text(&subject, "SUBJECT_INVALID", "the subject id")?;
            subject
        }
        None => principal_id,
    };
    let selection = input
        .scope
        .unwrap_or_else(|| serde_json::json!({"mode": "subject_all"}));
    let request: MemoryRecordsListRequest = serde_json::from_value(serde_json::json!({
        "space_id": space_id,
        "subject_id": subject_id,
        "selection": selection,
        "include_tombstoned": input.include_tombstoned.unwrap_or(false),
        "limit": limit,
        "cursor": input.cursor,
    }))
    .map_err(|error| {
        invalid_input(
            "RECORDS_LIST_INVALID",
            format!("the record list request does not decode: {error}"),
        )
    })?;
    match resolve(mind.list_records(&request).await)? {
        MemoryRecordsListResponse::Variant0 {
            records,
            next_cursor,
            ..
        } => Ok(MemoryRecordsPageView {
            records: records
                .into_iter()
                .map(|record| MemoryRecordView::of(serde_json::to_value(&record)))
                .collect::<Result<_, _>>()?,
            next_cursor: next_cursor.map(String::from),
        }),
        MemoryRecordsListResponse::Variant1 { .. } => Err(unexpected(
            "the authority's record list answer is an error envelope",
        )),
    }
}

impl CognitionView {
    /// The boundary shape of one cognition read.
    fn of(cognition: Cognition) -> Self {
        Self {
            carrier_revision: cognition.carrier_revision,
            records: cognition.records,
            mind_state: cognition.mind_state,
        }
    }
}

impl KnowledgeEntryView {
    /// The boundary shape of one stored entry: its typed identity, its bags untouched.
    pub(crate) fn of(entry: KnowledgeEntry) -> Result<Self, JsError> {
        let mut fields = object(serde_json::to_value(&entry))?;
        Ok(Self {
            entry_id: text(&mut fields, "entry_id")?,
            entry_type: text(&mut fields, "entry_type")?,
            canonical_name: text(&mut fields, "canonical_name")?,
            status: text(&mut fields, "status")?,
            revision: match fields.remove("revision") {
                Some(JsonValue::Number(revision)) => Some(uint(revision, "revision")?),
                _ => None,
            },
            owner: optional_text(&mut fields, "owner"),
            disclosure: optional_text(&mut fields, "disclosure"),
            body: bag(&mut fields, "body"),
            source_anchor: optional_bag(&mut fields, "source_anchor"),
            adoption_anchor: optional_bag(&mut fields, "adoption_anchor"),
            modules: bag(&mut fields, "modules"),
            extensions: bag(&mut fields, "extensions"),
        })
    }
}

impl MemoryRecordView {
    /// The boundary shape of one record: its typed identity, its bags untouched.
    ///
    /// Each response module prints its own record type, so the projection takes the printed wire
    /// object rather than naming one of them.
    fn of(record: Result<JsonValue, serde_json::Error>) -> Result<Self, JsError> {
        let mut fields = object(record)?;
        Ok(Self {
            record_id: text(&mut fields, "record_id")?,
            space_id: text(&mut fields, "space_id")?,
            subject_id: text(&mut fields, "subject_id")?,
            kind: text(&mut fields, "kind")?,
            revision: match fields.remove("revision") {
                Some(JsonValue::Number(revision)) => uint(revision, "revision")?,
                _ => return Err(unexpected("the authority's record carries no `revision`")),
            },
            scope: bag(&mut fields, "scope"),
            content: bag(&mut fields, "content"),
            provenance: bag(&mut fields, "provenance"),
            tombstone: optional_bag(&mut fields, "tombstone"),
            created_at: text(&mut fields, "created_at")?,
            updated_at: text(&mut fields, "updated_at")?,
            extensions: bag(&mut fields, "extensions"),
        })
    }
}

/// One Knowledge page bound as the authority takes it: `1..=512`, anything else the caller's own
/// refusal.
fn page_size(value: u32, member: &str) -> Result<NonZeroU32, JsError> {
    bounded_page(value, member, MAX_PAGE, "rows")
}

/// One Memory page bound as the authority takes it: `1..=100`, anything else the caller's own
/// refusal. The authority's own `max_page_size` is the bound; this surface never raises it.
fn memory_page_size(value: u32, member: &str) -> Result<NonZeroU32, JsError> {
    bounded_page(value, member, MAX_MEMORY_PAGE, "records")
}

fn bounded_page(value: u32, member: &str, bound: u32, unit: &str) -> Result<NonZeroU32, JsError> {
    NonZeroU32::new(value)
        .filter(|size| size.get() <= bound)
        .ok_or_else(|| {
            invalid_input(
                "PAGE_LIMIT_INVALID",
                format!("`{member}` is 1 to {bound} {unit}, not {value}"),
            )
        })
}

/// One authority value as the wire object its own schema prints.
fn object(value: Result<JsonValue, serde_json::Error>) -> Result<Map<String, JsonValue>, JsError> {
    match value {
        Ok(JsonValue::Object(fields)) => Ok(fields),
        Ok(_) => Err(unexpected("the authority's answer is not a JSON object")),
        Err(error) => Err(unexpected(format!(
            "the authority's answer does not print: {error}"
        ))),
    }
}

/// One required text member, moved out of a wire object.
fn text(fields: &mut Map<String, JsonValue>, member: &str) -> Result<String, JsError> {
    match fields.remove(member) {
        Some(JsonValue::String(value)) => Ok(value),
        _ => Err(unexpected(format!(
            "the authority's answer carries no textual `{member}`"
        ))),
    }
}

/// One optional text member: absent or `null` is no value.
fn optional_text(fields: &mut Map<String, JsonValue>, member: &str) -> Option<String> {
    match fields.remove(member) {
        Some(JsonValue::String(value)) => Some(value),
        _ => None,
    }
}

/// One whole number, as the wire printed it.
fn uint(number: serde_json::Number, member: &str) -> Result<u64, JsError> {
    number.as_u64().ok_or_else(|| {
        unexpected(format!(
            "the authority's `{member}` is not a whole non-negative number"
        ))
    })
}

/// One bag member, untouched; an absent bag is `null`.
fn bag(fields: &mut Map<String, JsonValue>, member: &str) -> JsonValue {
    fields.remove(member).unwrap_or(JsonValue::Null)
}

/// One bag member a record may or may not carry.
fn optional_bag(fields: &mut Map<String, JsonValue>, member: &str) -> Option<JsonValue> {
    fields.remove(member).filter(|value| !value.is_null())
}

/// A refusal for an authority answer this surface cannot project: the module's own fault, so the
/// host learns the answer's shape is wrong instead of reading an invented value.
fn unexpected(message: impl Into<String>) -> JsError {
    JsError::Error(message.into())
        .with_code(SpokeRejectCode::InternalError.js_name())
        .with(
            "details",
            serde_json::json!({"reason": "RESPONSE_UNEXPECTED", "retry_class": "terminal"}),
        )
}
