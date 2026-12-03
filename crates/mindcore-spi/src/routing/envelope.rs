//! The routing envelope: what one router call is shown.

use serde::Serialize;
use serde_json::Value;

/// The per-call selection budget; every value is the caller's, never a kernel
/// constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RecallSelectionBudget {
    pub max_total_items: usize,
    pub max_subitems_per_group: usize,
    pub max_directives: usize,
}

/// What one host-named group holds: free text, or records with sub-items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteGroupKind {
    Text,
    Structured,
}

/// One admitted record of a host-named group, before any handle exists.
#[derive(Debug, Clone, PartialEq)]
pub struct RecallRecord {
    /// The stable id; it never reaches the envelope.
    pub record_id: String,
    pub revision: u64,
    /// The record's provenance anchor as the caller admitted it; it is not re-read at release
    /// (I-000256).
    pub anchor: Value,
    /// What the router is shown in place of the record.
    pub summary: String,
    /// `Some(count)` for a structured record, whose sub-item indices are
    /// `0..count`; `None` for a text record, which has none.
    pub subitems: Option<usize>,
}

/// One host-named group of admitted records.
#[derive(Debug, Clone, PartialEq)]
pub struct RecallGroup<'a> {
    /// One ASCII letter; the group's handles are `<prefix><n>`.
    pub prefix: &'a str,
    pub kind: RouteGroupKind,
    pub records: Vec<RecallRecord>,
}

/// The host-named parts of one routing request: everything the envelope carries
/// beside the admitted records.
#[derive(Debug, Clone, PartialEq)]
pub struct RecallEnvelopeRequest<'a> {
    pub active_holder_label: &'a str,
    pub addressed_to_label: Option<&'a str>,
    pub mind_vitals: Vec<(&'a str, &'a str)>,
    /// Stable ids the main model already holds; the envelope names their
    /// handles only.
    pub already_injected: Vec<&'a str>,
    /// The host-named groups, in order.
    pub groups: Vec<RecallGroup<'a>>,
    /// The handle prefix of the ranked soft group, appended last by the kernel
    /// that built it. Host-chosen, like every other prefix.
    pub ranked_prefix: &'a str,
    pub recent_turns: Vec<&'a str>,
    pub current_input: &'a str,
    pub budget: RecallSelectionBudget,
}

/// What one router call is shown: the request with every record replaced by its
/// handle and summary.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecallEnvelope {
    pub active_holder_label: String,
    pub addressed_to_label: Option<String>,
    pub mind_vitals: Vec<(String, String)>,
    /// Handles of the records the main model already holds. An injected id
    /// this call did not admit has no handle, so it is not named.
    pub already_injected: Vec<String>,
    /// Host-named groups in order; the ranked soft candidates are the last.
    pub groups: Vec<EnvelopeGroup>,
    pub recent_turns: Vec<String>,
    pub current_input: String,
    pub budget: RecallSelectionBudget,
}

/// One host-named group of the envelope.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvelopeGroup {
    pub prefix: String,
    pub kind: RouteGroupKind,
    pub items: Vec<EnvelopeItem>,
}

/// One envelope item: a handle and nothing but its summary.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvelopeItem {
    pub handle: String,
    pub summary: String,
}
