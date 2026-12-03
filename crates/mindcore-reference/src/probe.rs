//! Declared host-side probe inputs and features.

use std::collections::HashSet;

/// A host-supplied projection of vitals, not a state store.
pub trait CognitiveMod {
    fn project_vitals(&self) -> Vec<f64>;
}

/// Host policy for calling the deep path on every turn.
#[derive(Default)]
pub struct HostConfig {
    pub always_active: bool,
}

pub struct ProbeInput<'a> {
    pub query: &'a str,
    pub candidates: &'a [&'a str],
    pub recent_turns: &'a [&'a str],
    pub host_flag: bool,
    pub cognitive_mod: Option<&'a dyn CognitiveMod>,
}

#[derive(Debug, PartialEq)]
pub struct ProbeFeatures {
    pub candidate_overlap: usize,
    pub recent_overlap: usize,
    pub host_flag: bool,
    pub always_active: bool,
    pub vitals: Option<Vec<f64>>,
}

/// Compute lexical features; the host decides how to interpret them.
pub fn probe(input: &ProbeInput<'_>, config: &HostConfig) -> ProbeFeatures {
    let query: HashSet<_> = input.query.split_whitespace().collect();
    let overlap = |texts: &[&str]| {
        texts
            .iter()
            .flat_map(|text| text.split_whitespace())
            .filter(|word| query.contains(word))
            .collect::<HashSet<_>>()
            .len()
    };
    ProbeFeatures {
        candidate_overlap: overlap(input.candidates),
        recent_overlap: overlap(input.recent_turns),
        host_flag: input.host_flag,
        always_active: config.always_active,
        vitals: input.cognitive_mod.map(CognitiveMod::project_vitals),
    }
}
