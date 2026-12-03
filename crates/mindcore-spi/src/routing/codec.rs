//! The ephemeral short-ID codec: one call's handles and the table that
//! resolves them back to admitted records.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::envelope::{EnvelopeGroup, EnvelopeItem, RecallEnvelope, RecallEnvelopeRequest};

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
