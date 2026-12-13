//! Scoped knowledge: the one collection a knowledge port serves and the pointer back to a shared entry.

use std::collections::HashMap;
use std::num::NonZeroU64;

use serde_json::{Map, Value};
use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::knowledge_entry::{
    AdoptionAnchor as EntryAdoptionAnchor, AdoptionAnchorSourceEntryId,
    AdoptionAnchorSourceScopeId, Shared1, Shared2,
};
use spoke_schemas::{KnowledgeEntry, Scope};

/// The largest revision the served contract can carry: every revision member lives at or below the
/// IEEE-754 safe-integer ceiling, and a stored value above it cannot form a conformant response.
pub const SERVED_REVISION_BOUND: u64 = (1 << 53) - 1;

/// The fixed message an adoption storage fault carries onto the wire; the diagnostic stays
/// host-side.
pub const ADOPTION_FAULT: &str = "knowledge adoption could not complete";

/// The one `details.kind` every adoption fault carries. The failing stage, the SQL statement and
/// the stored payload are host-side diagnostics: they name local tables and columns, so they never
/// reach the signed refusal.
pub const ADOPTION_FAULT_KIND: &str = "store";

/// The fixed fault an adoption answers with: the fixed message, [`ADOPTION_FAULT_KIND`] as its one
/// `details.kind`, and nothing else. The kind takes no argument, so no caller can put its own value
/// on the wire: the SPI's occupancy classification and the runtime's refusal hygiene build the same
/// refusal, and the diagnostic that caused it stays host-side.
pub fn adoption_fault() -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: ADOPTION_FAULT.into(),
        details: Some(Map::from_iter([(
            "kind".to_string(),
            Value::String(ADOPTION_FAULT_KIND.to_string()),
        )])),
    }
}

/// The collection a knowledge store serves; fixed when the store is built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeScope {
    pub collection: String,
}

impl KnowledgeScope {
    pub fn new(collection: impl Into<String>) -> Self {
        Self {
            collection: collection.into(),
        }
    }
}

/// Builds the adoption anchor of a copy taken from `source_scope_id` at `source_revision`.
///
/// Answers `None` for the shapes an anchor cannot carry — an empty scope id, an empty entry id and
/// a zero revision — so a caller refuses before a copy is anchored on them.
pub fn adoption_anchor(
    source_scope_id: &str,
    source_entry_id: &str,
    source_revision: u64,
) -> Option<EntryAdoptionAnchor> {
    if source_revision == 0 {
        return None;
    }
    Some(EntryAdoptionAnchor {
        extensions: Shared2::from(HashMap::new()),
        schema_version: Shared1::from(NonZeroU64::new(1).expect("non-zero wire baseline")),
        source_entry_id: AdoptionAnchorSourceEntryId::try_from(source_entry_id).ok()?,
        source_revision,
        source_scope_id: AdoptionAnchorSourceScopeId::try_from(source_scope_id).ok()?,
    })
}

/// The source `(scope id, entry id, revision)` triple an adoption anchor names, or `None` when the
/// entry carries no anchor.
pub fn adoption_anchor_parts(entry: &KnowledgeEntry) -> Option<(&str, &str, u64)> {
    let anchor = entry.adoption_anchor.as_ref()?;
    Some((
        anchor.source_scope_id.as_str(),
        anchor.source_entry_id.as_str(),
        anchor.source_revision,
    ))
}

/// The extension namespace the Fact anchor rides in.
const ANCHOR_NAMESPACE: &str = "mindcore";

/// The reason an anchor-less Fact put answers.
pub const SOURCE_ANCHOR_REQUIRED: &str = "SOURCE_ANCHOR_REQUIRED";

/// Whether `entry` carries the mandatory Fact anchor: `source_anchor.extensions.mindcore`.
///
/// The anchor itself is the SPOKE `SourceAnchor`; only the carrier the production boundary
/// requires is decided here. A Mind carrier create and an adopted copy write `source_anchor: None`
/// by design and never pass through this check.
pub fn carries_source_anchor(entry: &KnowledgeEntry) -> bool {
    entry.source_anchor.as_ref().is_some_and(|anchor| {
        anchor
            .extensions
            .0
            .keys()
            .any(|key| key.as_str() == ANCHOR_NAMESPACE)
    })
}

/// The public display path's byte bound (`integration.md` §4): a relative, `/`-separated display
/// path is at most this many bytes.
pub const DISPLAY_PATH_BYTES: usize = 1_024;

/// The public source display path the contract promises, or the reason it is not one.
///
/// The value is display metadata only — never a filesystem path, never resolved and never used for
/// IO. It is relative and `/`-separated, at most [`DISPLAY_PATH_BYTES`] bytes, with no control
/// character, no empty, `.` or `..` segment, no backslash and no root or drive prefix. Both the
/// public import that declares it and the receipt-bound write that carries it apply this one rule.
pub fn validate_display_path(path: &str) -> Result<(), &'static str> {
    if path.is_empty() {
        return Err("the display path is empty");
    }
    if path.len() > DISPLAY_PATH_BYTES {
        return Err("the display path is more than 1,024 bytes");
    }
    if path.chars().any(char::is_control) {
        return Err("the display path carries a control character");
    }
    if path.contains('\\') {
        return Err("the display path carries a backslash");
    }
    if path.starts_with('/') {
        return Err("the display path is absolute");
    }
    if path.as_bytes().get(1) == Some(&b':') {
        return Err("the display path names a drive");
    }
    if path
        .split('/')
        .any(|component| component.is_empty() || component == "." || component == "..")
    {
        return Err("the display path carries an empty, current or parent segment");
    }
    Ok(())
}

/// Whether a public Fact put of `entry` must be refused for want of its source anchor, judged
/// against the stored row.
///
/// A create always requires `source_anchor.extensions.mindcore`, and a payload's `adoption_anchor`
/// grants no exemption there. An update may omit it only over a stored adopted copy — a row that
/// already carries an `adoption_anchor` — because that copy's provenance is its adoption anchor;
/// `assert_adoption_anchor_preserved` still refuses any change to it, so the exemption cannot be
/// used to detach a copy, and [`adoption_anchor_introduced`] keeps a public put from minting one.
/// A Mind carrier create and an adoption copy are created on their own operation paths, which
/// write through `write_entry` and never reach this check.
pub fn fact_put_needs_anchor(entry: &KnowledgeEntry, stored: Option<&KnowledgeEntry>) -> bool {
    !carries_source_anchor(entry) && !stored.is_some_and(|stored| stored.adoption_anchor.is_some())
}

/// The refusal a Fact put answers when the stored-row-aware rule above requires the anchor and the
/// submitted entry carries none; it names the missing anchor.
pub fn source_anchor_required<T>(entry_id: &str) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert(
        "reason".to_string(),
        Value::String(SOURCE_ANCHOR_REQUIRED.to_string()),
    );
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        format!("knowledge entry {entry_id} carries no source anchor"),
        Some(details),
    )
}

/// The reason a public Fact put that would introduce an `adoption_anchor` answers.
pub const ADOPTION_ANCHOR_RESERVED: &str = "ADOPTION_ANCHOR_RESERVED";

/// Whether `entry` would introduce an `adoption_anchor` over a row that carries none.
///
/// Only the adoption create seam writes the first anchor of a row: a public put that could would
/// mint its own exemption from the source anchor, and its next write could strip the source anchor
/// while preserving an anchor no adoption established. A stored anchor — including one a
/// pre-release build wrote — is never re-introduced or replaced here; the preservation rule keeps
/// it exactly as stored.
pub fn adoption_anchor_introduced(entry: &KnowledgeEntry, stored: Option<&KnowledgeEntry>) -> bool {
    entry.adoption_anchor.is_some()
        && !stored.is_some_and(|stored| stored.adoption_anchor.is_some())
}

/// The refusal a public Fact put answers when it would introduce an `adoption_anchor`; it names
/// the reserved field.
pub fn adoption_anchor_reserved<T>(entry_id: &str) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert(
        "reason".to_string(),
        Value::String(ADOPTION_ANCHOR_RESERVED.to_string()),
    );
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        format!(
            "knowledge entry {entry_id} cannot set an adoption anchor; only an adoption writes one"
        ),
        Some(details),
    )
}

/// The adoption destination's internal create seam.
///
/// An adopted copy carries its `adoption_anchor` and its `source_anchor` unset — the helper clears
/// whatever the source had, because the copy's provenance is the adoption anchor, not the source's
/// — so it is not a Fact put and must not pass the public put gate. The adoption helper writes the
/// copy through this seam, which every storage or served destination implements over its internal
/// `write_entry` path. Every other write keeps using the public `KnowledgeEntryPort`.
#[async_trait::async_trait]
pub trait AdoptionWritePort: Send + Sync {
    /// Create `entry` in the destination collection as revision 1; an occupied slot answers the
    /// destination's own create refusal.
    async fn write_adopted_entry(&self, entry: KnowledgeEntry) -> SpokeResult<KnowledgeEntry>;
}

/// The served revocation seam: one method a routed knowledge store implements, so the served face
/// can withdraw a Fact without growing SPOKE's `ScopedKnowledgePort`.
///
/// Revocation is Fact-only. A document is revoked by a new version that omits the section (or a
/// tombstone), so the routed storage store answers a document id as an absent row.
#[async_trait::async_trait]
pub trait KnowledgeRevocation: Send + Sync {
    /// Withdraw the live Fact `entry_id` in the admitted scope without naming a successor, and
    /// answer its new revision.
    async fn revoke_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<u64>;
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};

    fn entry_carrying(anchor: Option<EntryAdoptionAnchor>) -> KnowledgeEntry {
        KnowledgeEntry {
            adoption_anchor: anchor,
            body: KnowledgeEntryBody::default(),
            canonical_name: KnowledgeEntryCanonicalName::try_from("ke_shared name")
                .expect("non-empty canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: "ke_shared".to_string(),
            entry_type: "location".to_string(),
            extensions: HashMap::new(),
            modules: HashMap::new(),
            owner: None,
            revision: None,
            schema_version: NonZeroU64::new(1).expect("non-zero wire baseline"),
            source_anchor: None,
            status: "confirmed".to_string(),
            updated_at: None,
        }
    }

    #[test]
    fn the_anchor_triple_round_trips() {
        let anchor = adoption_anchor("spc_shared", "ke_shared", 3).expect("a named triple");
        assert_eq!(
            adoption_anchor_parts(&entry_carrying(Some(anchor))),
            Some(("spc_shared", "ke_shared", 3))
        );
    }

    #[test]
    fn an_empty_id_or_a_zero_revision_names_no_anchor() {
        assert!(adoption_anchor("", "ke_shared", 1).is_none());
        assert!(adoption_anchor("spc_shared", "", 1).is_none());
        assert!(adoption_anchor("spc_shared", "ke_shared", 0).is_none());
        assert_eq!(adoption_anchor_parts(&entry_carrying(None)), None);
    }
}
