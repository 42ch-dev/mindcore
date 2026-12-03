//! The instantiated decision schema and the validator that refuses a decision
//! outside this call's table, budget, grammar or abstention pair.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use super::codec::ShortIdTable;
use super::envelope::RecallSelectionBudget;
use super::{CONTRACT_DIGEST, DECISION_SCHEMA_TEMPLATE, INTENT_MAX_CHARS};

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
    /// A directive outside the frozen directive grammar.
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
