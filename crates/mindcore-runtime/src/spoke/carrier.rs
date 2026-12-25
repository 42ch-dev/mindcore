//! The `mindcore` extension carrier: the one request namespace this face admits, the selectors a
//! layered read takes from it, and the payloads it writes back on an entry.
//!
//! It is the same product namespace the write path carries its intent in (`entry/split.rs`), and
//! the read side uses three members only: `view_levels`, `span_handles` and `document_ref`.
//! Admission (`mindcore_sqlite::validate_admission_scope`) admits this namespace beside the caller
//! binding and refuses every other, so no second product's selection can ride along, and the
//! selectors change no generated type: extension maps and one product tool are the additive phase
//! before standardisation.
//!
//! Layer selection is explicit. A list serves `l0` cards and `l1` outlines; `l2` is served only as
//! pinned spans by an explicit handle, never as an implicit whole-document body. A layer this
//! surface does not serve answers `VIEW_LAYER_UNSUPPORTED`, never a cheaper answer.

use serde::Serialize;
use serde_json::{json, Map, Value};

use mindcore_spi::knowledge::{DocumentRef, HydratedSpan, KnowledgeError, SectionHandle};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::knowledge_entry::ExtensionKey as EntryKey;
use spoke_schemas::{ExtensionKey, KnowledgeEntry, Scope};

use crate::spoke::served_knowledge::{
    ContainerCursor, ContainerView, L0Card, MindKnowledgePort, OutlineView, B_L1,
};

/// The product namespace the read carriers ride in.
pub const NAMESPACE: &str = "mindcore";

/// The capability names this face declares in the manifest's `extensions.mindcore.features`.
///
/// Only what the extension phase serves is declared: a peer that requires a feature never has to
/// tell an omission from a refusal.
pub const FEATURES: [&str; 10] = [
    "batch",
    "knowledge.assemble_mind_frame",
    "knowledge.document_ref",
    "knowledge.history",
    "knowledge.read_container_view",
    "knowledge.source_anchor",
    "knowledge.spec_delete",
    "knowledge.span_handles",
    "knowledge.view_levels",
    "knowledge.write_receipt",
];

/// The requested layer set: a single layer is a one-element array.
pub const VIEW_LEVELS: &str = "view_levels";
/// The pinned handles an `l2` get hydrates.
pub const SPAN_HANDLES: &str = "span_handles";
/// The collection-qualified document a get addresses, and the document a provenance anchor pins.
pub const DOCUMENT_REF: &str = "document_ref";
/// The list-only outline continuation: the document, its pinned version and the section position.
pub const OUTLINE_CURSOR: &str = "outline_cursor";

/// `details.reason` of a layer this surface does not serve.
pub const VIEW_LAYER_UNSUPPORTED: &str = "VIEW_LAYER_UNSUPPORTED";
/// `details.reason` of an `l2` selection that names no handle to serve.
pub const SPAN_SELECTION_REQUIRED: &str = "SPAN_SELECTION_REQUIRED";
/// `details.reason` of a handle that names another document than the get reads.
pub const SPAN_HANDLE_MISMATCH: &str = "SPAN_HANDLE_MISMATCH";
/// `details.reason` of a span selection whose target entry is not a document.
pub const SPAN_TARGET_NOT_DOCUMENT: &str = "SPAN_TARGET_NOT_DOCUMENT";
/// `details.reason` of a namespace member this carrier does not write.
pub const MEMBER_UNSUPPORTED: &str = "MEMBER_UNSUPPORTED";
/// `details.reason` of an outline cursor sent without the `l1` layer it continues.
pub const OUTLINE_CURSOR_REQUIRES_L1: &str = "OUTLINE_CURSOR_REQUIRES_L1";
/// `details.reason` of an `l0`+`l1` request carrying a cursor: the card is the head and the
/// outline a pinned version, so one answer cannot carry both.
pub const OUTLINE_CURSOR_MIXED_SELECTION: &str = "OUTLINE_CURSOR_MIXED_SELECTION";
/// `details.reason` of a cursor naming a document this list does not serve.
pub const OUTLINE_CURSOR_TARGET_ABSENT: &str = "OUTLINE_CURSOR_TARGET_ABSENT";

/// One requested view layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewLayer {
    L0,
    L1,
    L2,
}

impl ViewLayer {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::L0 => "l0",
            Self::L1 => "l1",
            Self::L2 => "l2",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "l0" => Some(Self::L0),
            "l1" => Some(Self::L1),
            "l2" => Some(Self::L2),
            _ => None,
        }
    }
}

/// What one request's carrier names, most specific first. Both the standard and the legacy branch
/// read this one classification instead of re-testing the members themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarrierClass {
    /// A collection-qualified document read (`document_ref`).
    Qualified,
    /// An outline continuation of one pinned document (`outline_cursor`).
    Continuation,
    /// A retired primary-collection selection (`view_levels` or `span_handles`).
    RetiredPrimary,
    /// No carrier member at all.
    Plain,
}

/// What one request's scope asks the carrier for. Absent members are empty, so a scope that names
/// no carrier answers today's response unchanged.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub view_levels: Vec<ViewLayer>,
    pub span_handles: Vec<SectionHandle>,
    pub document_ref: Option<DocumentRef>,
    pub outline_cursor: Option<OutlineCursorRequest>,
    /// The scope named `view_levels`, even as an empty array: the retired primary spelling is a
    /// member's presence, not its content.
    view_levels_present: bool,
    /// The scope named `span_handles`, even as an empty array.
    span_handles_present: bool,
}

/// A resume request for one document's truncated outline: the document, the version its handles
/// are pinned to and the position to resume at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineCursorRequest {
    pub document_ref: DocumentRef,
    pub version: u64,
    pub after: usize,
}

impl Request {
    /// Decode the request's carrier namespace, refusing a member or layer this face does not
    /// serve by name rather than silently ignoring it.
    pub fn from_scope(scope: &Scope) -> SpokeResult<Self> {
        let namespace = match namespace_of(scope) {
            Ok(namespace) => namespace,
            Err(reject) => return SpokeResult::Reject(reject),
        };
        let Some(namespace) = namespace else {
            return SpokeResult::Ok(Self::default());
        };
        match Self::decode(namespace) {
            Ok(request) => SpokeResult::Ok(request),
            Err(reject) => SpokeResult::Reject(reject),
        }
    }

    fn decode(namespace: &Map<String, Value>) -> Result<Self, SpokeReject> {
        let mut request = Self::default();
        for (member, value) in namespace {
            match member.as_str() {
                VIEW_LEVELS => {
                    request.view_levels = layers(value)?;
                    request.view_levels_present = true;
                }
                SPAN_HANDLES => {
                    request.span_handles = handles(value)?;
                    request.span_handles_present = true;
                }
                DOCUMENT_REF => request.document_ref = Some(document_ref(value)?),
                OUTLINE_CURSOR => request.outline_cursor = Some(outline_cursor(value)?),
                other => {
                    return Err(invalid(
                        MEMBER_UNSUPPORTED,
                        format!("extensions.mindcore.{other} is not a read carrier"),
                    ))
                }
            }
        }
        Ok(request)
    }

    /// The one classification of this request: `Qualified` outranks `Continuation`, which outranks
    /// `RetiredPrimary`, so a continuation that also names `l1` stays a continuation and a
    /// qualified read never retires. A retired spelling counts by membership, so a present empty
    /// `view_levels` or `span_handles` array still retires.
    pub fn class(&self) -> CarrierClass {
        if self.document_ref.is_some() {
            CarrierClass::Qualified
        } else if self.outline_cursor.is_some() {
            CarrierClass::Continuation
        } else if self.view_levels_present
            || self.span_handles_present
            || !self.view_levels.is_empty()
            || !self.span_handles.is_empty()
        {
            CarrierClass::RetiredPrimary
        } else {
            CarrierClass::Plain
        }
    }

    /// Whether the request names `layer`.
    pub fn wants(&self, layer: ViewLayer) -> bool {
        self.view_levels.contains(&layer)
    }
}

/// The carrier payload one entry answers with. Every item names the layers it carries, so a caller
/// never infers a layer from the presence of a member.
#[derive(Clone, Debug, Default, Serialize)]
pub struct EntryPayload {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<L0Card>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline: Option<OutlineView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_ref: Option<DocumentRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<Span>,
}

/// Decode the list-only outline continuation.
fn outline_cursor(value: &Value) -> Result<OutlineCursorRequest, SpokeReject> {
    let object = value.as_object().ok_or_else(|| {
        invalid(
            MEMBER_UNSUPPORTED,
            "extensions.mindcore.outline_cursor is an object",
        )
    })?;
    let document_ref = document_ref(object.get("document_ref").ok_or_else(|| {
        invalid(
            MEMBER_UNSUPPORTED,
            "extensions.mindcore.outline_cursor names no document_ref",
        )
    })?)?;
    let version = object
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            invalid(
                MEMBER_UNSUPPORTED,
                "extensions.mindcore.outline_cursor names no pinned version",
            )
        })?;
    let after = object.get("after").and_then(Value::as_u64).ok_or_else(|| {
        invalid(
            MEMBER_UNSUPPORTED,
            "extensions.mindcore.outline_cursor names no section position",
        )
    })?;
    Ok(OutlineCursorRequest {
        document_ref,
        version,
        after: after as usize,
    })
}

/// One pinned span: the section's coordinates, its digest and the text at that version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Span {
    pub document_ref: DocumentRef,
    pub version: u64,
    pub section_id: String,
    pub byte_start: u64,
    pub byte_end: u64,
    pub span_digest: String,
    pub text: String,
}

impl Span {
    /// The pinned handle's bytes as the text the layer carries. A section that is not UTF-8 has no
    /// text to serve, so it is refused rather than replaced with a lossy rendering.
    pub fn from_hydrated(hydrated: &HydratedSpan) -> SpokeResult<Self> {
        let Ok(text) = String::from_utf8(hydrated.bytes.clone()) else {
            return spoke_operations::spoke_reject(
                SpokeRejectCode::InvalidInput,
                "a pinned section is not UTF-8 text",
                None,
            );
        };
        let handle = &hydrated.handle;
        SpokeResult::Ok(Self {
            document_ref: handle.document.clone(),
            version: handle.version,
            section_id: handle.section.clone(),
            byte_start: handle.span.start as u64,
            byte_end: handle.span.end as u64,
            span_digest: handle.span_digest.clone(),
            text,
        })
    }
}

/// Write the carrier payload onto an entry's extensions, replacing anything already under this
/// namespace.
pub fn attach(entry: &mut KnowledgeEntry, payload: EntryPayload) -> SpokeResult<()> {
    let value = match serde_json::to_value(&payload) {
        Ok(value) => value,
        Err(error) => {
            return spoke_operations::spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the carrier payload does not encode: {error}"),
                None,
            )
        }
    };
    let Some(namespace) = value.as_object().cloned() else {
        return spoke_operations::spoke_reject(
            SpokeRejectCode::InternalError,
            "the carrier payload is not an object",
            None,
        );
    };
    entry.extensions.insert(entry_key(), namespace);
    SpokeResult::Ok(())
}

/// The carrier names the manifest declares, as the `features` array.
pub fn features() -> Value {
    Value::Array(
        FEATURES
            .into_iter()
            .map(|feature| Value::String(feature.to_owned()))
            .collect(),
    )
}

/// A provenance anchor as `source_anchor.extensions.mindcore` carries it: the pinned document,
/// version, section and byte range, with the digest of the exact bytes. The document member is the
/// same `document_ref` the read selectors use, so an anchor and a request name one spelling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceAnchorCarrier {
    pub document: DocumentRef,
    pub version: u64,
    pub section_id: String,
    pub byte_start: u64,
    pub byte_end: u64,
    pub span_digest: String,
}

impl SourceAnchorCarrier {
    /// The anchor an entry carries, or `None` when it carries none under this namespace.
    pub fn from_entry(entry: &KnowledgeEntry) -> Option<Self> {
        let anchor = entry.source_anchor.as_ref()?;
        Self::from_value(&Value::Object(
            anchor.extensions.0.get(&entry_key())?.clone(),
        ))
    }

    /// The anchor an extension namespace value carries, or `None` when it names no document.
    pub fn from_value(value: &Value) -> Option<Self> {
        let namespace = value.as_object()?;
        let document = namespace.get(DOCUMENT_REF).and_then(document_ref_value)?;
        Some(Self {
            document,
            version: namespace.get("version")?.as_u64()?,
            section_id: namespace.get("section_id")?.as_str()?.to_owned(),
            byte_start: namespace.get("byte_start")?.as_u64()?,
            byte_end: namespace.get("byte_end")?.as_u64()?,
            span_digest: namespace.get("span_digest")?.as_str()?.to_owned(),
        })
    }

    /// The pinned handle this anchor names, for a hydration that must answer those bytes or none.
    pub fn handle(&self) -> SectionHandle {
        SectionHandle {
            document: self.document.clone(),
            version: self.version,
            section: self.section_id.clone(),
            span: self.byte_start as usize..self.byte_end as usize,
            span_digest: self.span_digest.clone(),
        }
    }
}

/// A Memory provenance anchor as `source_anchor.extensions.mindcore.quote_span` carries it: the
/// same pinned document shape as the Fact anchor, under the Memory key. A legacy `{start, end}`
/// span names no document, version or digest, so it parses to `None` and stays unverifiable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryAnchorCarrier(pub SourceAnchorCarrier);

impl MemoryAnchorCarrier {
    /// The full document quote span, or `None` when the shape is incomplete.
    pub fn from_quote_span(value: &Value) -> Option<Self> {
        SourceAnchorCarrier::from_value(value).map(Self)
    }

    /// The pinned handle this anchor names, for a hydration that must answer those bytes or none.
    pub fn handle(&self) -> SectionHandle {
        self.0.handle()
    }
}

/// Serve `read_container_view` for one admitted scope: the bounded L0 card and/or the bounded L1
/// child navigation of one container path, never a child body and never a fabricated container
/// version.
///
/// A request naming `l2` is refused: a container has no leaf body to hand out, and an implicit
/// expansion is exactly what the layer contract forbids.
pub async fn read_container_view(
    port: &MindKnowledgePort,
    scope: &Scope,
    collection: Option<&str>,
    path: &str,
    layers: &[String],
    after: Option<&ContainerCursor>,
) -> SpokeResult<Value> {
    if let Err(reject) = container_path(path) {
        return SpokeResult::Reject(reject);
    }
    let layers = match container_layers(layers) {
        Ok(layers) => layers,
        Err(reject) => return SpokeResult::Reject(reject),
    };
    match container_view_selected(port, scope, collection, path, after).await {
        SpokeResult::Ok(view) => SpokeResult::Ok(container_value(&layers, &view)),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The typed container read the shared scoped entry serves: one admitted scope's bounded L0 card
/// and L1 child navigation, with the wire tool's own path, collection and layer rules.
pub async fn container_view(
    port: &MindKnowledgePort,
    scope: &Scope,
    collection: Option<&str>,
    path: &str,
    layers: &[ViewLayer],
    after: Option<&ContainerCursor>,
) -> SpokeResult<ContainerView> {
    if let Err(reject) = container_path(path) {
        return SpokeResult::Reject(reject);
    }
    if let Err(reject) = container_selection(layers) {
        return SpokeResult::Reject(reject);
    }
    container_view_selected(port, scope, collection, path, after).await
}

/// The one derivation both the wire and typed entries run: the collection is explicit or the
/// registered primary collection, and the answer is the bounded container view. The path and
/// layer checks precede it, in that order, on both entries.
async fn container_view_selected(
    port: &MindKnowledgePort,
    scope: &Scope,
    collection: Option<&str>,
    path: &str,
    after: Option<&ContainerCursor>,
) -> SpokeResult<ContainerView> {
    let layered = match port.layered_read(scope).await {
        SpokeResult::Ok(layered) => layered,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    // The container's collection is explicit when the caller names an admitted shared collection;
    // `scope_id` remains the admission input, and the primary collection is only the default.
    let collection = match collection {
        Some(collection) if !collection.is_empty() => collection.to_owned(),
        _ => match layered.registered_collection().await {
            Ok(collection) => collection,
            Err(error) => return SpokeResult::Reject(read_refusal(error)),
        },
    };
    match layered.container(&collection, path, after, B_L1).await {
        Ok(view) => SpokeResult::Ok(view),
        Err(error) => SpokeResult::Reject(read_refusal(error)),
    }
}

/// The wire answer of one typed container read: the requested layers and exactly the members
/// those layers carry, never a fabricated container version.
pub fn container_value(layers: &[ViewLayer], view: &ContainerView) -> Value {
    let mut body = Map::new();
    body.insert(
        "layers".to_owned(),
        json!(layers
            .iter()
            .map(|layer| layer.as_str())
            .collect::<Vec<_>>()),
    );
    if layers.contains(&ViewLayer::L0) {
        body.insert("card".to_owned(), json!(view.card));
    }
    if layers.contains(&ViewLayer::L1) {
        body.insert("children".to_owned(), json!(view.children));
        body.insert("truncated".to_owned(), json!(view.truncated));
        body.insert("omitted".to_owned(), json!(view.omitted));
        body.insert("continuation".to_owned(), json!(view.continuation));
    }
    Value::Object(body)
}

/// The one refusal an unnamed container path answers, before any layer is parsed. Both the wire
/// and typed entries check it first, so `path: ""` with a bad layer keeps the original refusal.
pub fn container_path(path: &str) -> Result<(), SpokeReject> {
    if path.is_empty() {
        return Err(SpokeReject {
            code: SpokeRejectCode::InvalidInput,
            message: "read_container_view requires a container path".to_owned(),
            details: None,
        });
    }
    Ok(())
}

/// The one selection rule both inputs run: an empty selection, an `l2` token and the first-seen
/// dedup order, in token order. The wire adapter parses its tokens first; the typed adapter
/// supplies the layers it already holds.
fn select_container_layers(
    tokens: impl IntoIterator<Item = Result<ViewLayer, String>>,
) -> Result<Vec<ViewLayer>, SpokeReject> {
    let mut requested = Vec::new();
    for token in tokens {
        let layer = match token {
            Ok(layer) => layer,
            Err(token) => return Err(unsupported_layer(&token)),
        };
        if layer == ViewLayer::L2 {
            return Err(leaf_layer_not_served());
        }
        if !requested.contains(&layer) {
            requested.push(layer);
        }
    }
    if requested.is_empty() {
        return Err(no_view_layer());
    }
    Ok(requested)
}

/// The container tool's requested layers: a container serves `l0` and `l1` only. The parse order
/// and the selection rules are the wire tool's own, so a mixed request answers the same refusal.
pub fn container_layers(layers: &[String]) -> Result<Vec<ViewLayer>, SpokeReject> {
    select_container_layers(
        layers
            .iter()
            .map(|layer| ViewLayer::parse(layer).ok_or_else(|| layer.clone())),
    )
}

/// The typed selection a facade caller's `ViewLayer` list gets: the same empty and `l2` refusals
/// and the same first-seen dedup order as a wire request.
pub fn container_selection(layers: &[ViewLayer]) -> Result<Vec<ViewLayer>, SpokeReject> {
    select_container_layers(layers.iter().copied().map(Ok))
}

/// The one refusal a request naming no layer answers.
fn no_view_layer() -> SpokeReject {
    invalid(VIEW_LAYER_UNSUPPORTED, "the request names no view layer")
}

/// The one refusal a token outside `l0`, `l1` and `l2` answers.
fn unsupported_layer(layer: &str) -> SpokeReject {
    invalid(
        VIEW_LAYER_UNSUPPORTED,
        format!("the host serves l0, l1 and l2, not {layer}"),
    )
}

/// The one refusal a container request naming `l2` answers: a container has no leaf body.
fn leaf_layer_not_served() -> SpokeReject {
    invalid(
        VIEW_LAYER_UNSUPPORTED,
        "a container view serves l0 and l1 only; l2 is a document section",
    )
}

/// A read failure as the tool states it: a capability refusal stays the fixed no-detail refusal,
/// a named layer fault keeps its reason, and everything else is the fixed storage text.
fn read_refusal(error: KnowledgeError) -> SpokeReject {
    if let Some(reject) = error.host_blocking_refusal() {
        return reject;
    }
    match error {
        KnowledgeError::CapabilityUnavailable(_) => SpokeReject {
            code: SpokeRejectCode::NotAuthorized,
            message: "the caller's grant does not cover knowledge_read".to_owned(),
            details: None,
        },
        KnowledgeError::InvalidDocument(reason) => invalid(&reason, reason.clone()),
        _ => SpokeReject {
            code: SpokeRejectCode::InternalError,
            message: "the container view could not be read".to_owned(),
            details: None,
        },
    }
}

/// The carrier member of a scope's extensions, when the scope names this namespace.
fn namespace_of(scope: &Scope) -> Result<Option<&Map<String, Value>>, SpokeReject> {
    let Some(extensions) = scope.extensions.as_ref() else {
        return Ok(None);
    };
    Ok(extensions.0.get(&namespace_key()))
}

fn namespace_key() -> ExtensionKey {
    ExtensionKey::try_from(NAMESPACE).expect("the carrier namespace matches the extension pattern")
}

fn entry_key() -> EntryKey {
    EntryKey::try_from(NAMESPACE).expect("the carrier namespace matches the extension pattern")
}

fn layers(value: &Value) -> Result<Vec<ViewLayer>, SpokeReject> {
    let Some(items) = value.as_array() else {
        return Err(invalid(
            VIEW_LAYER_UNSUPPORTED,
            "extensions.mindcore.view_levels must be an array of layers",
        ));
    };
    let mut requested = Vec::with_capacity(items.len());
    for item in items {
        let layer = item.as_str().and_then(ViewLayer::parse).ok_or_else(|| {
            invalid(
                VIEW_LAYER_UNSUPPORTED,
                format!("{item} is not a view layer the host serves"),
            )
        })?;
        if !requested.contains(&layer) {
            requested.push(layer);
        }
    }
    Ok(requested)
}

fn handles(value: &Value) -> Result<Vec<SectionHandle>, SpokeReject> {
    let Some(items) = value.as_array() else {
        return Err(invalid(
            MEMBER_UNSUPPORTED,
            "extensions.mindcore.span_handles must be an array of pinned handles",
        ));
    };
    items
        .iter()
        .map(|item| {
            serde_json::from_value(item.clone()).map_err(|error| {
                invalid(
                    MEMBER_UNSUPPORTED,
                    format!("a pinned span handle does not decode: {error}"),
                )
            })
        })
        .collect()
}

fn document_ref(value: &Value) -> Result<DocumentRef, SpokeReject> {
    document_ref_value(value).ok_or_else(|| {
        invalid(
            MEMBER_UNSUPPORTED,
            "extensions.mindcore.document_ref must name a non-empty collection and entry_id",
        )
    })
}

fn document_ref_value(value: &Value) -> Option<DocumentRef> {
    let object = value.as_object()?;
    if object.len() != 2 {
        return None;
    }
    let collection = object.get("collection")?.as_str()?;
    let entry_id = object.get("entry_id")?.as_str()?;
    if collection.is_empty() || entry_id.is_empty() {
        return None;
    }
    Some(DocumentRef {
        collection: collection.to_owned(),
        entry_id: entry_id.to_owned(),
    })
}

fn invalid(reason: &str, message: impl Into<String>) -> SpokeReject {
    let mut details = Map::new();
    details.insert("reason".to_owned(), Value::String(reason.to_owned()));
    SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: message.into(),
        details: Some(details),
    }
}

/// Q01-AC18: the carrier view keeps a host blocking failure's own refusal.
#[cfg(test)]
mod refusal_tests {
    use super::*;

    #[test]
    fn a_join_failure_keeps_the_hosts_refusal() {
        let mut details = serde_json::Map::new();
        details.insert(
            "kind".to_owned(),
            serde_json::Value::String("blocking_join_failed".to_owned()),
        );
        details.insert(
            "retry_class".to_owned(),
            serde_json::Value::String("retryable".to_owned()),
        );
        let reject = read_refusal(KnowledgeError::HostBlockingFailed {
            message: "the host blocking service failed to finish a job".to_owned(),
            details,
        });
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        let details = reject.details.expect("the frozen details");
        assert_eq!(
            details.get("kind").and_then(|value| value.as_str()),
            Some("blocking_join_failed")
        );
        assert_eq!(
            details.get("retry_class").and_then(|value| value.as_str()),
            Some("retryable")
        );
    }
}
