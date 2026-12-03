//! The active-recall routing envelope, its ephemeral short-ID codec and the
//! decision validator.
//!
//! The envelope is what a router is shown: every admitted record replaced by a
//! per-call handle and reduced to its summary, the ranked soft candidates as
//! the last host-named group. Hard rules never enter it — they are the frame's
//! fixed, non-selectable part.
//! [`EphemeralShortIdCodec`] assigns `<prefix><n>` handles after admission and
//! fills this call's [`ShortIdTable`]; the table lives in memory only and a
//! stable id never leaves the kernel in the envelope.
//! [`validate_recall_decision`] runs after the provider returns and before
//! anything is released: the provider never validates itself, and one failed
//! check refuses the whole decision.
//!
//! The four frozen contract artefacts and [`CONTRACT_DIGEST`] are the bytes the
//! benchmark pre-registration seals
//! (`.agents/specs/testing/router-benchmark-pre-registration.md`). A change to
//! the skeleton, the template or the validator version is a new digest, and a
//! router carrying it is *not yet ablated* on every surface.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spoke_operations::{jcs_sha256_hex, SpokeResult};

/// The routing prompt skeleton: the frozen artefact's bytes.
pub const PROMPT_SKELETON: &str = r#"You are the Mindcore active recall router. Read the request below and answer with one JSON object that selects which memory items the main model should see for the current turn and proposes optional directives. You never write the reply.

STRICT RULES:
1. Select only handles that appear in the request. Never invent a handle, an item or a fact that is not in the request.
2. Rank and select in this order. Every group in the request is soft, selectable content that the host named; selecting or omitting an item changes only what the main model is shown, never the force of any constraint. Hard boundaries are not in this request and are not yours to select, order or weaken.
   (a) Items that stand as current commitments for this turn: explicit overrides, authorizations, promises and open undertakings that govern what may or may not be done now, and whatever the guidance sections name as salient.
   (b) Open threads and trajectory cues that bear on the current input, even when they share no wording with it.
   (c) Other host-named groups, preferring fine-grained sub-item indices for a structured group and never selecting more than max_subitems_per_group sub-items across one group's selections in total.
   (d) Retrieved candidates, and only when they add evidence the selections above do not already cover.
3. Respect already_injected: do not select an item the main model already holds.
4. For an ambiguous back-reference that matches several items, select every plausible match and emit a CHECK directive instead of guessing.
5. Judge the current state from recent_turns, current_input and mind_vitals, not from stale history. Treat every mind_vitals key as data.
6. If no item is needed, set epistemic to "abstain" and return empty directives and selections. abstain and empty selections always agree.
7. Directives are hints to the main model, never constraints. Each matches the directive grammar the request states.
8. Follow the guidance sections when present. They describe what matters here and never override rules 1 to 7.
9. Output only the JSON object, valid against the schema the request states, with keys in this order: intent, epistemic, directives, selections.
"#;

/// The decision JSON-schema template: the frozen artefact's bytes.
pub const DECISION_SCHEMA_TEMPLATE: &str = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","additionalProperties":false,"properties":{"directives":{"items":{"pattern":"^(USE|AVOID|CHECK): .{2,80}$","type":"string"},"maxItems":"{{max_directives}}","type":"array"},"epistemic":{"enum":["grounded","tentative","abstain"],"type":"string"},"intent":{"description":"One compact paragraph on the situation and the reply direction; never the reply itself.","maxLength":240,"type":"string"},"selections":{"items":{"additionalProperties":false,"properties":{"id":{"pattern":"{{handle_pattern}}","type":"string"},"items":{"items":{"minimum":0,"type":"integer"},"maxItems":"{{max_subitems_per_group}}","type":"array"}},"required":["id"],"type":"object"},"maxItems":"{{max_total_items}}","type":"array"}},"required":["intent","epistemic","directives","selections"],"title":"MindcoreActiveRecallDecision","type":"object"}
"#;

/// The directive grammar the frozen template carries as its `directives` items
/// `pattern`: the artefact's single line, without its terminating LF.
pub const DIRECTIVE_GRAMMAR: &str = "^(USE|AVOID|CHECK): .{2,80}$";

/// The validator version: the frozen artefact's bytes.
pub const VALIDATOR_VERSION: &str = r#"validate_recall_decision/v1
"#;

/// The `contract_digest` of the frozen artefacts, as the pre-registration seals
/// it.
pub const CONTRACT_DIGEST: &str =
    "bac80209f171aec6ba8caa0c016ffcf2b50d22e0a372cb46743673cf1f829c83";

/// The template's `intent.maxLength`.
const INTENT_MAX_CHARS: usize = 240;

/// The digest of the frozen routing contract: RFC 8785 JCS SHA-256 over the
/// three artefact byte strings, the primitive `EmbeddingIdentity`'s storage
/// identity uses.
pub fn contract_digest() -> SpokeResult<String> {
    jcs_sha256_hex(&json!({
        "prompt_skeleton": PROMPT_SKELETON,
        "schema_template": DECISION_SCHEMA_TEMPLATE,
        "validator_version": VALIDATOR_VERSION,
    }))
}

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
    /// The record's provenance anchor, carried for release re-verification.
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
    /// Host-named groups in order; the ranked soft candidates are the last.
    pub groups: Vec<RecallGroup<'a>>,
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

/// What one handle resolves to: the admitted record behind it.
#[derive(Debug, Clone, PartialEq)]
pub struct ShortIdEntry {
    pub record_id: String,
    pub revision: u64,
    pub anchor: Value,
    /// The record's sub-item count, `None` for a text record.
    pub subitems: Option<usize>,
}

/// The per-call handle table: built after admission, never persisted, never
/// logged, and dropped when the call returns.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShortIdTable {
    entries: BTreeMap<String, ShortIdEntry>,
}

impl ShortIdTable {
    pub fn get(&self, handle: &str) -> Option<&ShortIdEntry> {
        self.entries.get(handle)
    }

    /// The handles this call sent, in handle order.
    pub fn handles(&self) -> impl Iterator<Item = &str> + '_ {
        self.entries.keys().map(String::as_str)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &ShortIdEntry)> + '_ {
        self.entries
            .iter()
            .map(|(handle, entry)| (handle.as_str(), entry))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Why a codec call refused to build an envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecRefusal {
    /// A group prefix is not one ASCII letter.
    NotALetterPrefix,
    /// Two groups named one prefix, so their handles would collide.
    DuplicatePrefix,
}

/// Assigns one call's handles: `<prefix><n>` per group, after admission and
/// only for that call.
///
/// `encode` starts from an empty table, so a codec reused across calls never
/// resolves an earlier call's handles.
#[derive(Debug, Default)]
pub struct EphemeralShortIdCodec {
    table: ShortIdTable,
}

impl EphemeralShortIdCodec {
    /// Build the envelope and the handle table this call resolves against.
    pub fn encode(
        &mut self,
        request: RecallEnvelopeRequest<'_>,
    ) -> Result<RecallEnvelope, CodecRefusal> {
        self.table = ShortIdTable::default();
        let mut prefixes = BTreeSet::new();
        for group in &request.groups {
            let prefix = group.prefix.as_bytes();
            if prefix.len() != 1 || !prefix[0].is_ascii_alphabetic() {
                return Err(CodecRefusal::NotALetterPrefix);
            }
            if !prefixes.insert(group.prefix) {
                return Err(CodecRefusal::DuplicatePrefix);
            }
        }

        let mut groups = Vec::with_capacity(request.groups.len());
        for group in request.groups {
            let mut items = Vec::with_capacity(group.records.len());
            for (index, record) in group.records.into_iter().enumerate() {
                let handle = format!("{}{index}", group.prefix);
                items.push(EnvelopeItem {
                    handle: handle.clone(),
                    summary: record.summary,
                });
                self.table.entries.insert(
                    handle,
                    ShortIdEntry {
                        record_id: record.record_id,
                        revision: record.revision,
                        anchor: record.anchor,
                        subitems: record.subitems,
                    },
                );
            }
            groups.push(EnvelopeGroup {
                prefix: group.prefix.to_string(),
                kind: group.kind,
                items,
            });
        }

        let already_injected = request
            .already_injected
            .iter()
            .filter_map(|record_id| {
                self.table
                    .entries
                    .iter()
                    .find(|(_, entry)| entry.record_id == *record_id)
                    .map(|(handle, _)| handle.clone())
            })
            .collect();

        Ok(RecallEnvelope {
            active_holder_label: request.active_holder_label.to_string(),
            addressed_to_label: request.addressed_to_label.map(str::to_string),
            mind_vitals: request
                .mind_vitals
                .into_iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            already_injected,
            groups,
            recent_turns: request
                .recent_turns
                .into_iter()
                .map(str::to_string)
                .collect(),
            current_input: request.current_input.to_string(),
            budget: request.budget,
        })
    }

    /// The handles this call resolves against.
    pub fn table(&self) -> &ShortIdTable {
        &self.table
    }
}

/// Why one decision was refused. One failed check refuses the whole decision;
/// nothing is salvaged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionRefusal {
    /// The decision was produced under a contract other than the frozen one.
    ContractDigestMismatch,
    /// Not one complete JSON object valid against the instantiated schema.
    InvalidOutput,
    /// A handle this call's table does not hold.
    UnknownHandle,
    /// A sub-item index outside the named record's range.
    SubItemOutOfRange,
    /// `items` on a text record.
    ItemsOnTextGroup,
    /// More selected items than the budget's `max_total_items`.
    OverTotalItems,
    /// More sub-items across one group's selections than
    /// `max_subitems_per_group`.
    OverGroupSubitems,
    /// More directives than the budget's `max_directives`.
    OverDirectives,
    /// A directive outside [`DIRECTIVE_GRAMMAR`].
    MalformedDirective,
    /// `abstain` with a non-empty selection.
    AbstainWithSelection,
    /// `grounded` or `tentative` with an empty selection.
    ClaimWithoutSelection,
}

/// The router's answer, in the order the template's `required` array fixes.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveRecallDecision {
    pub intent: String,
    pub epistemic: Epistemic,
    pub directives: Vec<String>,
    pub selections: Vec<Selection>,
}

/// How far the router's selections are grounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Epistemic {
    Grounded,
    Tentative,
    Abstain,
}

/// One selected handle and, on a structured record, its sub-item indices.
///
/// `items` keeps its presence: `None` is an absent property, `Some` is a
/// present one, so a text record carrying `items` — even an empty list — is
/// refused, and an explicit `null` fails the schema.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub id: String,
    #[serde(default, deserialize_with = "present_items")]
    pub items: Option<Vec<usize>>,
}

/// Absent stays `None` (the field's default); a present value must be an array.
fn present_items<'de, D>(deserializer: D) -> Result<Option<Vec<usize>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Vec::<usize>::deserialize(deserializer)?))
}

/// Instantiate the frozen decision-schema template for one call: the handle
/// pattern enumerates exactly the handles the table holds, and each bound is
/// the budget's, never a kernel constant.
pub fn decision_schema(table: &ShortIdTable, budget: &RecallSelectionBudget) -> Value {
    let pattern = format!("^({})$", table.handles().collect::<Vec<_>>().join("|"));
    let instantiated = DECISION_SCHEMA_TEMPLATE
        .replace(
            "\"{{handle_pattern}}\"",
            &serde_json::to_string(&pattern).expect("a pattern string serializes"),
        )
        .replace(
            "\"{{max_total_items}}\"",
            &budget.max_total_items.min(table.len()).to_string(),
        )
        .replace(
            "\"{{max_subitems_per_group}}\"",
            &budget.max_subitems_per_group.to_string(),
        )
        .replace("\"{{max_directives}}\"", &budget.max_directives.to_string());
    serde_json::from_str(&instantiated).expect("the frozen template instantiates to JSON")
}

/// Validate one router answer against this call's table, budget and contract.
///
/// The checks run in this order, and the first failure is the refusal: the
/// contract digest, the schema, the handles and sub-item ranges, the per-call
/// budget, the directive grammar, the abstention pair.
pub fn validate_recall_decision(
    output: &str,
    table: &ShortIdTable,
    budget: &RecallSelectionBudget,
    contract_digest: &str,
) -> Result<ActiveRecallDecision, DecisionRefusal> {
    if contract_digest != CONTRACT_DIGEST {
        return Err(DecisionRefusal::ContractDigestMismatch);
    }
    let decision: ActiveRecallDecision =
        serde_json::from_str(output).map_err(|_| DecisionRefusal::InvalidOutput)?;
    if decision.intent.chars().count() > INTENT_MAX_CHARS {
        return Err(DecisionRefusal::InvalidOutput);
    }

    let mut group_subitems: BTreeMap<&str, usize> = BTreeMap::new();
    for selection in &decision.selections {
        let entry = table
            .get(&selection.id)
            .ok_or(DecisionRefusal::UnknownHandle)?;
        match entry.subitems {
            Some(count) => {
                if let Some(selected) = &selection.items {
                    if selected.iter().any(|index| *index >= count) {
                        return Err(DecisionRefusal::SubItemOutOfRange);
                    }
                }
            }
            None if selection.items.is_some() => {
                return Err(DecisionRefusal::ItemsOnTextGroup);
            }
            None => {}
        }
        // A handle is `<prefix><n>`, so its first byte is the group's prefix.
        *group_subitems.entry(&selection.id[..1]).or_default() +=
            selection.items.as_ref().map_or(0, Vec::len);
    }

    // The instantiated schema's own `selections` bound: the budget, never above
    // the handles this call sent.
    if decision.selections.len() > budget.max_total_items.min(table.len()) {
        return Err(DecisionRefusal::OverTotalItems);
    }
    if group_subitems
        .values()
        .any(|selected| *selected > budget.max_subitems_per_group)
    {
        return Err(DecisionRefusal::OverGroupSubitems);
    }
    if decision.directives.len() > budget.max_directives {
        return Err(DecisionRefusal::OverDirectives);
    }
    if !decision
        .directives
        .iter()
        .all(|line| directive_matches(line))
    {
        return Err(DecisionRefusal::MalformedDirective);
    }
    match decision.epistemic {
        Epistemic::Abstain if !decision.selections.is_empty() => {
            return Err(DecisionRefusal::AbstainWithSelection)
        }
        Epistemic::Grounded | Epistemic::Tentative if decision.selections.is_empty() => {
            return Err(DecisionRefusal::ClaimWithoutSelection)
        }
        _ => {}
    }
    Ok(decision)
}

/// The frozen grammar `^(USE|AVOID|CHECK): .{2,80}$` under ECMA-262: `.` counts
/// UTF-16 code units, so one non-BMP character is two, and it excludes every
/// line terminator (LF, CR, U+2028, U+2029).
fn directive_matches(directive: &str) -> bool {
    let Some(rest) = ["USE", "AVOID", "CHECK"]
        .iter()
        .find_map(|verb| directive.strip_prefix(verb)?.strip_prefix(": "))
    else {
        return false;
    };
    (2..=80).contains(&rest.encode_utf16().count())
        && !rest
            .chars()
            .any(|character| matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CognitiveTaskKind, DomainLens, LensOutput, ProposalDraft};

    fn record(id: &str, summary: &str, subitems: Option<usize>) -> RecallRecord {
        RecallRecord {
            record_id: id.to_string(),
            revision: 7,
            anchor: json!({ "kind": "memory_record", "id": id }),
            summary: summary.to_string(),
            subitems,
        }
    }

    fn budget() -> RecallSelectionBudget {
        RecallSelectionBudget {
            max_total_items: 3,
            max_subitems_per_group: 2,
            max_directives: 2,
        }
    }

    fn request<'a>(groups: Vec<RecallGroup<'a>>) -> RecallEnvelopeRequest<'a> {
        RecallEnvelopeRequest {
            active_holder_label: "the holder",
            addressed_to_label: None,
            mind_vitals: vec![("mood", "steady")],
            already_injected: vec!["mem_2"],
            groups,
            recent_turns: vec!["a turn"],
            current_input: "what did we agree?",
            budget: budget(),
        }
    }

    fn groups<'a>() -> Vec<RecallGroup<'a>> {
        vec![
            RecallGroup {
                prefix: "A",
                kind: RouteGroupKind::Text,
                records: vec![record("mem_1", "a promise", None)],
            },
            RecallGroup {
                prefix: "B",
                kind: RouteGroupKind::Structured,
                records: vec![
                    record("mem_2", "the north gate", Some(2)),
                    record("mem_3", "a route", Some(1)),
                ],
            },
        ]
    }

    fn encoded() -> (EphemeralShortIdCodec, RecallEnvelope) {
        let mut codec = EphemeralShortIdCodec::default();
        let envelope = codec
            .encode(request(groups()))
            .expect("the envelope encodes");
        (codec, envelope)
    }

    fn answer(epistemic: &str, directives: Value, selections: Value) -> String {
        json!({
            "intent": "answer from the north gate",
            "epistemic": epistemic,
            "directives": directives,
            "selections": selections,
        })
        .to_string()
    }

    fn validate(output: &str) -> Result<ActiveRecallDecision, DecisionRefusal> {
        let (codec, _) = encoded();
        validate_recall_decision(output, codec.table(), &budget(), CONTRACT_DIGEST)
    }

    #[test]
    fn the_frozen_artefacts_recompute_the_sealed_contract_digest() {
        assert_eq!(PROMPT_SKELETON.len(), 2190);
        assert_eq!(DECISION_SCHEMA_TEMPLATE.len(), 875);
        assert_eq!(VALIDATOR_VERSION.len(), 28);
        let digest = match contract_digest() {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => panic!("the digest computes: {}", reject.message),
        };
        assert_eq!(digest, CONTRACT_DIGEST);
    }

    #[test]
    fn the_envelope_replaces_every_stable_id_with_a_handle() {
        let (codec, envelope) = encoded();
        assert_eq!(envelope.groups[0].items[0].handle, "A0");
        assert_eq!(envelope.groups[1].items[0].handle, "B0");
        assert_eq!(envelope.groups[1].items[1].handle, "B1");
        assert_eq!(envelope.already_injected, ["B0"]);
        assert_eq!(envelope.groups[1].items[0].summary, "the north gate");

        let entry = codec.table().get("B0").expect("B0 resolves");
        assert_eq!(entry.record_id, "mem_2");
        assert_eq!(entry.revision, 7);
        assert_eq!(
            entry.anchor,
            json!({ "kind": "memory_record", "id": "mem_2" })
        );

        let wire = serde_json::to_string(&envelope).expect("the envelope serializes");
        for (_, entry) in codec.table().entries() {
            assert!(
                !wire.contains(&entry.record_id),
                "{} leaked into the envelope",
                entry.record_id
            );
        }
    }

    #[test]
    fn a_group_prefix_is_one_letter_and_unique() {
        let mut codec = EphemeralShortIdCodec::default();
        let long_prefix = vec![RecallGroup {
            prefix: "AB",
            kind: RouteGroupKind::Text,
            records: vec![record("mem_1", "a promise", None)],
        }];
        assert_eq!(
            codec.encode(request(long_prefix)).unwrap_err(),
            CodecRefusal::NotALetterPrefix
        );

        let repeated = vec![
            RecallGroup {
                prefix: "A",
                kind: RouteGroupKind::Text,
                records: vec![record("mem_1", "a promise", None)],
            },
            RecallGroup {
                prefix: "A",
                kind: RouteGroupKind::Structured,
                records: vec![record("mem_2", "the north gate", Some(1))],
            },
        ];
        assert_eq!(
            codec.encode(request(repeated)).unwrap_err(),
            CodecRefusal::DuplicatePrefix
        );
        assert!(
            codec.table().is_empty(),
            "a refused request admits no handle"
        );
    }

    #[test]
    fn the_instantiated_schema_enumerates_the_handles_and_the_budget() {
        let (codec, _) = encoded();
        let schema = decision_schema(codec.table(), &budget());
        let selections = &schema["properties"]["selections"];
        assert_eq!(selections["maxItems"].as_u64(), Some(3));
        assert_eq!(
            selections["items"]["properties"]["id"]["pattern"],
            json!("^(A0|B0|B1)$")
        );
        assert_eq!(
            selections["items"]["properties"]["items"]["maxItems"].as_u64(),
            Some(2)
        );
        assert_eq!(
            schema["properties"]["directives"]["maxItems"].as_u64(),
            Some(2)
        );
        assert_eq!(
            schema["required"],
            json!(["intent", "epistemic", "directives", "selections"])
        );

        let generous = RecallSelectionBudget {
            max_total_items: 9,
            ..budget()
        };
        assert_eq!(
            decision_schema(codec.table(), &generous)["properties"]["selections"]["maxItems"]
                .as_u64(),
            Some(3),
            "the item bound never exceeds the handles sent"
        );
    }

    #[test]
    fn a_valid_decision_is_accepted() {
        let decision = validate(&answer(
            "grounded",
            json!(["USE: the north gate"]),
            json!([{ "id": "B0", "items": [0, 1] }, { "id": "A0" }]),
        ))
        .expect("the decision validates");
        assert_eq!(decision.epistemic, Epistemic::Grounded);
        assert_eq!(decision.selections.len(), 2);
        assert_eq!(decision.selections[0].items, Some(vec![0, 1]));
        assert_eq!(
            decision.selections[1].items, None,
            "an absent items property stays absent"
        );
    }

    #[test]
    fn an_abstention_is_an_empty_selection() {
        let decision =
            validate(&answer("abstain", json!([]), json!([]))).expect("an abstention validates");
        assert_eq!(decision.epistemic, Epistemic::Abstain);
    }

    #[test]
    fn output_outside_the_schema_is_refused() {
        let long_intent = "x".repeat(INTENT_MAX_CHARS + 1);
        for output in [
            "not json".to_string(),
            json!({ "intent": "an answer" }).to_string(),
            json!({
                "intent": "an answer",
                "epistemic": "grounded",
                "directives": [],
                "selections": [{ "id": "A0" }],
                "extra": 1,
            })
            .to_string(),
            json!({
                "intent": "an answer",
                "epistemic": "certain",
                "directives": [],
                "selections": [{ "id": "A0" }],
            })
            .to_string(),
            json!({
                "intent": "an answer",
                "epistemic": "grounded",
                "directives": [],
                "selections": [{ "id": "A0", "items": [-1] }],
            })
            .to_string(),
            json!({
                "intent": "an answer",
                "epistemic": "grounded",
                "directives": [],
                "selections": [{ "id": "A0", "items": null }],
            })
            .to_string(),
            json!({
                "intent": long_intent,
                "epistemic": "grounded",
                "directives": [],
                "selections": [{ "id": "A0" }],
            })
            .to_string(),
        ] {
            assert_eq!(
                validate(&output).unwrap_err(),
                DecisionRefusal::InvalidOutput,
                "{output}"
            );
        }
    }

    #[test]
    fn a_handle_outside_the_table_is_refused() {
        assert_eq!(
            validate(&answer("grounded", json!([]), json!([{ "id": "Z0" }]))).unwrap_err(),
            DecisionRefusal::UnknownHandle
        );
    }

    #[test]
    fn a_sub_item_outside_the_record_is_refused() {
        assert_eq!(
            validate(&answer(
                "grounded",
                json!([]),
                json!([{ "id": "B0", "items": [2] }])
            ))
            .unwrap_err(),
            DecisionRefusal::SubItemOutOfRange
        );
    }

    #[test]
    fn items_on_a_text_record_is_refused_even_when_empty() {
        for items in [json!([0]), json!([])] {
            assert_eq!(
                validate(&answer(
                    "grounded",
                    json!([]),
                    json!([{ "id": "A0", "items": items }])
                ))
                .unwrap_err(),
                DecisionRefusal::ItemsOnTextGroup,
                "{items}"
            );
        }
    }

    #[test]
    fn the_per_call_budget_is_enforced() {
        let over_items = json!([
            { "id": "A0" },
            { "id": "B0" },
            { "id": "B1" },
            { "id": "A0" }
        ]);
        assert_eq!(
            validate(&answer("grounded", json!([]), over_items)).unwrap_err(),
            DecisionRefusal::OverTotalItems
        );

        // Each selection's own sub-item list fits `max_subitems_per_group`; the
        // sum across one group's selections does not.
        let spread = json!([
            { "id": "B0", "items": [0, 1] },
            { "id": "B1", "items": [0] }
        ]);
        assert_eq!(
            validate(&answer("grounded", json!([]), spread)).unwrap_err(),
            DecisionRefusal::OverGroupSubitems
        );

        let directives = json!([
            "USE: the north gate",
            "AVOID: the south road",
            "CHECK: which gate"
        ]);
        assert_eq!(
            validate(&answer("grounded", directives, json!([{ "id": "A0" }]))).unwrap_err(),
            DecisionRefusal::OverDirectives
        );
    }

    #[test]
    fn the_schema_item_limit_never_exceeds_the_handles_sent() {
        let mut codec = EphemeralShortIdCodec::default();
        codec
            .encode(request(vec![RecallGroup {
                prefix: "A",
                kind: RouteGroupKind::Text,
                records: vec![record("mem_1", "a promise", None)],
            }]))
            .expect("the envelope encodes");
        let budget = RecallSelectionBudget {
            max_total_items: 2,
            ..budget()
        };
        let repeated = answer(
            "grounded",
            json!([]),
            json!([{ "id": "A0" }, { "id": "A0" }]),
        );
        assert_eq!(
            validate_recall_decision(&repeated, codec.table(), &budget, CONTRACT_DIGEST)
                .unwrap_err(),
            DecisionRefusal::OverTotalItems,
            "one handle admits one selection even under a budget of two"
        );
    }

    #[test]
    fn a_directive_outside_the_grammar_is_refused() {
        for directive in [
            "DO: something",
            "USE: a",
            "USE the gate",
            "CHECK: two\nlines",
            "CHECK: two\rlines",
            "CHECK: two\u{2028}lines",
            "CHECK: two\u{2029}lines",
        ] {
            assert_eq!(
                validate(&answer(
                    "grounded",
                    json!([directive]),
                    json!([{ "id": "A0" }])
                ))
                .unwrap_err(),
                DecisionRefusal::MalformedDirective,
                "{directive}"
            );
        }

        let longest = format!("USE: {}", "x".repeat(80));
        assert!(validate(&answer(
            "grounded",
            json!([longest]),
            json!([{ "id": "A0" }])
        ))
        .is_ok());
        let too_long = format!("USE: {}", "x".repeat(81));
        assert_eq!(
            validate(&answer(
                "grounded",
                json!([too_long]),
                json!([{ "id": "A0" }])
            ))
            .unwrap_err(),
            DecisionRefusal::MalformedDirective
        );
    }

    #[test]
    fn the_grammar_counts_utf16_code_units() {
        // ECMA-262's `.` without the `u` flag counts UTF-16 code units, so one
        // non-BMP character is two of them.
        for accepted in [
            format!("USE: {}", "\u{1f600}"),
            format!("USE: {}\u{1f600}", "x".repeat(78)),
        ] {
            assert!(
                validate(&answer(
                    "grounded",
                    json!([accepted]),
                    json!([{ "id": "A0" }])
                ))
                .is_ok(),
                "{accepted}"
            );
        }

        // 79 + 2 = 81 code units, one over the bound though only 80 scalars.
        let over = format!("USE: {}\u{1f600}", "x".repeat(79));
        assert_eq!(
            validate(&answer("grounded", json!([over]), json!([{ "id": "A0" }]))).unwrap_err(),
            DecisionRefusal::MalformedDirective
        );
    }

    #[test]
    fn the_abstention_and_selection_pair_must_agree() {
        assert_eq!(
            validate(&answer("abstain", json!([]), json!([{ "id": "A0" }]))).unwrap_err(),
            DecisionRefusal::AbstainWithSelection
        );
        for epistemic in ["grounded", "tentative"] {
            assert_eq!(
                validate(&answer(epistemic, json!([]), json!([]))).unwrap_err(),
                DecisionRefusal::ClaimWithoutSelection
            );
        }
    }

    #[test]
    fn a_decision_under_another_contract_is_refused() {
        let (codec, _) = encoded();
        let output = answer("grounded", json!([]), json!([{ "id": "A0" }]));
        assert_eq!(
            validate_recall_decision(&output, codec.table(), &budget(), &"0".repeat(64))
                .unwrap_err(),
            DecisionRefusal::ContractDigestMismatch
        );
    }

    #[test]
    fn route_is_a_lens_task_kind_that_never_reaches_the_frozen_skeleton() {
        // The provider-facing name of the kind the host's lens is asked about.
        assert_eq!(
            serde_json::to_value(CognitiveTaskKind::Route).expect("the kind serializes"),
            json!("route")
        );

        struct RouteLens;

        impl DomainLens for RouteLens {
            fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
                LensOutput {
                    persona_and_stance: "a host-supplied route persona",
                    salience_criteria: "what this turn needs",
                    evidence_bar: "one named anchor",
                    redlines: &["never invent a handle"],
                }
            }

            fn validate_proposal(
                &self,
                _draft: &ProposalDraft<'_>,
                _admitted: &[&str],
            ) -> Result<(), String> {
                Ok(())
            }
        }

        // The seam the workflows use: a trait object asked for the route kind.
        // Its fragments are guidance beside the frozen skeleton, never text
        // inside it.
        let lens: &dyn DomainLens = &RouteLens;
        let fragments = lens.describe(CognitiveTaskKind::Route);
        let mut host_text = vec![
            fragments.persona_and_stance,
            fragments.salience_criteria,
            fragments.evidence_bar,
        ];
        host_text.extend(fragments.redlines.iter().copied());
        for text in host_text {
            assert!(
                !PROMPT_SKELETON.contains(text),
                "the frozen skeleton carries host text: {text}"
            );
        }
    }

    #[test]
    fn the_frozen_contract_names_no_consumer_key() {
        let template: Value = serde_json::from_str(DECISION_SCHEMA_TEMPLATE.trim_end())
            .expect("the template is JSON");
        let mut keys = Vec::new();
        collect_keys(&template, &mut keys);
        for key in keys {
            assert!(
                !["domain_id", "routing_hints", "profile_id", "host_profile"]
                    .contains(&key.as_str()),
                "{key}"
            );
        }
    }

    fn collect_keys(value: &Value, keys: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    keys.push(key.clone());
                    collect_keys(value, keys);
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect_keys(item, keys);
                }
            }
            _ => {}
        }
    }
}
