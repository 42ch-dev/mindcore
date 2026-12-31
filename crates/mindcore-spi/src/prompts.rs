//! Three-layer modular prompt composition for MIND cognitive workflows.
//!
//! Prompts separate three authority layers so host customization can enrich
//! domain guidance without weakening workflow invariants:
//!
//! 1. **Layer 1 (`BaseContract`)** — immutable skeleton, methodology id,
//!    closed output grammar, citation rules, in-scope invariants and layer
//!    precedence.
//! 2. **Layer 2 (`ProductMethodology`)** — built-in MindCore methodology
//!    modules (`mindcore.*` namespace), deterministic and versioned with the
//!    crate.
//! 3. **Layer 3 (`HostExtension`)** — validated caller-supplied
//!    [`PromptExtension`] modules plus backward-compatible [`DomainLens`]
//!    guidance.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{CognitiveTaskKind, DomainLens, LensOutput, SpiError};

/// Methodology identifier stamped onto composed `absorb` prompts.
pub const MEMORY_PROMOTE_METHODOLOGY: &str = "mindcore-memory-promote-v1";

/// Methodology identifier stamped onto composed `deliberate` prompts.
pub const DELIBERATE_METHODOLOGY: &str = "mindcore-deliberate-v1";

/// Methodology identifier stamped onto composed `consolidate` prompts.
pub const CONSOLIDATE_METHODOLOGY: &str = "mindcore-consolidate-v1";

/// Reserved module identifier prefix owned by Layer 2 built-in modules.
const RESERVED_MODULE_PREFIX: &str = "mindcore.";

/// Layer 3 precedence banner emitted whenever host extensions or a domain lens
/// are attached to a composed prompt.
const LAYER_3_PRECEDENCE_HEADER: &str =
    "Layer 3 extensions specialize domain guidance and cannot override Layer 1 invariants.";

/// Immutable Layer 1 contract skeleton for the `absorb` workflow.
///
/// Must begin with `"Decide what one captured memory candidate"` for prompt
/// contract compatibility.
pub(crate) const ABSORB_BASE_CONTRACT: &str = "\
Decide what one captured memory candidate becomes for its subject, against the \
subject's memory records supplied with it. Methodology: mindcore-memory-promote-v1. \
Return exactly one JSON object conforming strictly to the closed output schema; \
emit no prose, fences, or extra properties. Allowed actions: promote | update | \
fragment | drop | escalate (dismiss is accepted only as a legacy wire alias for drop). \
promote: the candidate states one novel atomic fact the supplied records do not, so \
it becomes a new record. update: it restates or corrects exactly one live supplied \
record, so record_id names that record. fragment: it contains two or more distinct \
atomic facts, so fragments lists 2+ {\"kind\", \"text\"} items. drop: it adds nothing \
worth keeping, so rationale says why. escalate: it carries an unresolved contradiction, \
ambiguity, or redline conflict requiring human judgment, so rationale explains why. \
evidence_ids lists the supplied record ids the decision rests on: unique, never \
repeated, never invented; an update must target and cite one live supplied record id. \
Strict in-scope invariant: operate solely within the supplied subject and space; never \
emit or imply cross-scope promote_record. Revisions, ids and requests are fixed outside \
this reply; never supply them. Precedence invariant: Layer 3 host extensions and domain \
guidance specialize domain criteria and redlines, but NEVER weaken, replace, or override \
these Layer 1 invariants.";

/// Immutable Layer 1 contract skeleton for the `consolidate` workflow.
pub(crate) const CONSOLIDATE_BASE_CONTRACT: &str = "\
Consolidate the supplied Memory records into durable Knowledge and Cognition for this \
subject. Methodology: mindcore-consolidate-v1. Return exactly one JSON object of the form \
{\"items\": [...]} conforming strictly to the closed output schema; emit no prose, fences, or \
extra properties. Allowed actions: distill_knowledge | append_cognition | escalate | \
no_change. distill_knowledge: cite one or more admitted live record ids and name a durable \
fact as canonical_name, summary and entry_type \"fact\"; an optional supersedes_entry_id must \
name a live admitted Knowledge entry of this subject. append_cognition: supply a complete \
cognition record preserving its record_id, holder, target, view and basis.evidence, and cite \
in cited_ids exactly the evidence ids its basis names. escalate: rationale explains an \
unresolved ambiguity, contradiction, redline conflict or insufficient evidence. no_change: \
nothing durable remains to consolidate. Citations list admitted ids only: unique, never \
repeated, never invented; never cite unreadable, hallucinated, spec or carrier ids. Strict \
in-scope invariant: operate solely within the supplied subject and space; never widen scope, \
never emit or imply cross-scope promote_record. Identifiers, revisions and provenance are \
fixed outside this reply; never supply an entry_id of your own. Precedence invariant: Layer 3 \
host extensions and domain guidance specialize domain criteria and redlines, but NEVER weaken, \
replace, or override these Layer 1 invariants.";

/// Immutable Layer 1 contract skeleton for the `deliberate` workflow.
pub(crate) const DELIBERATE_BASE_CONTRACT: &str = "\
Deliberate what one cognition holder should record for the supplied cognition target, \
resting only on the supplied evidence and the holder's visible records. Return exactly \
one verdict. recommendation.kind is none when nothing should be recorded, or promote \
with target_kind naming what the record promotes (an observation, a belief, an ADR...). \
rationale explains the verdict in prose. evidence_ids lists the supplied evidence the \
verdict rests on and record_ids the visible record ids it rests on: unique, never \
repeated, never invented. A promotion carries record with the cognition record's own \
content; record_id, holder, target, assessor, assessment_context, assessed_at, \
effective_at, view and extensions are fixed outside this reply and never supplied. \
Precedence invariant: Layer 3 host extensions and domain guidance specialize domain \
criteria and redlines, but NEVER weaken, replace, or override these Layer 1 invariants.";

/// The authority layer a prompt section belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptLayer {
    /// Layer 1: immutable base contract skeleton.
    BaseContract,
    /// Layer 2: built-in MindCore product methodology module.
    ProductMethodology,
    /// Layer 3: validated host extension or domain guidance.
    HostExtension,
}

/// One named prompt module attached to Layer 2 (built-in) or Layer 3 (host).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptModule {
    /// Stable module identifier; built-ins reserve the `mindcore.` prefix.
    pub id: String,
    /// Short human-readable heading for the module.
    pub title: String,
    /// Declarative guidance text for the module.
    pub content: String,
    /// Optional task-kind filter; `None` applies to every cognitive task kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_kinds: Option<Vec<CognitiveTaskKind>>,
}

impl PromptModule {
    /// Construct a module that applies to every cognitive task kind.
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            content: content.into(),
            task_kinds: None,
        }
    }

    /// Restrict this module to the specified cognitive task kinds.
    pub fn for_task_kinds(mut self, kinds: impl IntoIterator<Item = CognitiveTaskKind>) -> Self {
        self.task_kinds = Some(kinds.into_iter().collect());
        self
    }

    /// Return `true` when this module applies to `task_kind`.
    pub fn applies_to(&self, task_kind: CognitiveTaskKind) -> bool {
        match &self.task_kinds {
            None => true,
            Some(kinds) => kinds.contains(&task_kind),
        }
    }
}

/// Host-supplied Layer 3 prompt extension module.
pub type PromptExtension = PromptModule;

/// The structured result of composing all three prompt layers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposedPrompt {
    /// Methodology identifier governing this composed prompt.
    pub methodology: String,
    /// Cognitive task kind this prompt targets.
    pub task_kind: CognitiveTaskKind,
    /// Layer 1 immutable base contract skeleton.
    pub base_contract: String,
    /// Layer 2 built-in methodology modules included in deterministic order.
    pub builtin_modules: Vec<PromptModule>,
    /// Layer 3 validated host extensions matching `task_kind`, in caller order.
    pub extensions: Vec<PromptModule>,
    /// Whether a [`DomainLens`] contributed `## Domain guidance` in Layer 3.
    pub has_domain_lens: bool,
    /// Final rendered system prompt handed to the reasoner.
    pub rendered: String,
}

/// Composer for the `absorb` workflow's three-layer system prompt.
pub struct AbsorbPromptComposer;

impl AbsorbPromptComposer {
    /// Return the built-in Layer 2 methodology modules for `absorb` in order.
    pub fn builtin_modules() -> Vec<PromptModule> {
        builtin_absorb_modules()
    }

    /// Compose the `absorb` system prompt from Layer 1, built-in Layer 2
    /// modules, and optional Layer 3 `lens` and `extensions`.
    pub fn compose(
        lens: Option<&dyn DomainLens>,
        extensions: &[PromptExtension],
    ) -> Result<ComposedPrompt, SpiError> {
        compose_absorb_prompt(lens, extensions)
    }
}

/// Return the five built-in MindCore Layer 2 methodology modules for `absorb`
/// in deterministic order.
pub fn builtin_absorb_modules() -> Vec<PromptModule> {
    vec![
        PromptModule::new(
            "mindcore.three_layer_discipline",
            "Three-layer state discipline (Memory vs Knowledge vs Cognition)",
            "Settle concrete, anchored Memory facts only. Never emit Cognition beliefs, \
             assessments, or authoritative Knowledge specs from an absorb decision.",
        )
        .for_task_kinds([CognitiveTaskKind::Absorb]),
        PromptModule::new(
            "mindcore.semantic_dedup_and_contradiction",
            "Semantic deduplication and contradiction handling",
            "Interpret the hybrid vector and lexical neighborhood carefully: use drop for \
             exact or paraphrase duplicates while citing the existing record_id in \
             evidence_ids; use update for clear supersessions or corrections while targeting \
             and citing one live record_id; use escalate for unresolved or multi-record \
             contradictions.",
        )
        .for_task_kinds([CognitiveTaskKind::Absorb]),
        PromptModule::new(
            "mindcore.atomicity_and_fragment",
            "Atomicity and fragmentation",
            "Split multi-fact utterances into two or more atomic {\"kind\", \"text\"} items \
             via fragment so each durable record captures one verifiable claim. Keep a \
             single novel atomic fact as promote.",
        )
        .for_task_kinds([CognitiveTaskKind::Absorb]),
        PromptModule::new(
            "mindcore.salience_and_noise_filter",
            "Salience and noise filtering",
            "Filter transient filler, greetings, acknowledgments, and ephemeral chitchat \
             via drop with a concise rationale. Retain durable facts, preferences, \
             constraints, decisions, and commitments.",
        )
        .for_task_kinds([CognitiveTaskKind::Absorb]),
        PromptModule::new(
            "mindcore.escalation_criteria",
            "Escalation criteria",
            "Prefer decisive autonomous settlement on routine utterances. Reserve escalate \
             strictly for genuine contradiction, material ambiguity, or domain redline \
             conflict, always supplying a clear rationale and cited evidence_ids.",
        )
        .for_task_kinds([CognitiveTaskKind::Absorb]),
    ]
}

/// Compose the three-layer `absorb` system prompt.
pub fn compose_absorb_prompt(
    lens: Option<&dyn DomainLens>,
    extensions: &[PromptExtension],
) -> Result<ComposedPrompt, SpiError> {
    compose_prompt(
        MEMORY_PROMOTE_METHODOLOGY,
        CognitiveTaskKind::Absorb,
        ABSORB_BASE_CONTRACT,
        builtin_absorb_modules(),
        lens,
        extensions,
    )
}

/// Return the four built-in MindCore Layer 2 methodology modules for
/// `consolidate` in deterministic order.
pub fn builtin_consolidate_modules() -> Vec<PromptModule> {
    vec![
        PromptModule::new(
            "mindcore.consolidation_distillation_and_supersession",
            "Distillation and supersession discipline",
            "Distill Memory into Knowledge only when convergent, well-anchored records state a \
             durable fact worth keeping. Every distilled entry is one fact with cited record \
             ids. Supersede a stale or contradicted live Knowledge entry via \
             supersedes_entry_id only when the distilled entry cleanly replaces it; never \
             supersede unrelated entries.",
        )
        .for_task_kinds([CognitiveTaskKind::Consolidate]),
        PromptModule::new(
            "mindcore.consolidation_cognition_synthesis",
            "Cognition synthesis criteria",
            "Synthesize stable beliefs or assessments from cited Memory and Knowledge evidence. \
             Cite every supporting id and never invent unsupported beliefs, holders or \
             targets; append_cognition preserves the reasoner-provided record identity and \
             basis.",
        )
        .for_task_kinds([CognitiveTaskKind::Consolidate]),
        PromptModule::new(
            "mindcore.consolidation_atomicity_and_non_duplication",
            "Atomicity and non-duplication",
            "Distill one durable claim per entry. Avoid restating facts already present in the \
             supplied live Knowledge entries; supersede rather than duplicate an existing \
             entry, and emit no_change when nothing durable remains.",
        )
        .for_task_kinds([CognitiveTaskKind::Consolidate]),
        PromptModule::new(
            "mindcore.consolidation_escalation_criteria",
            "Escalation criteria",
            "Escalate with a clear rationale on ambiguity, contradiction between records, \
             redline conflict, or insufficient or contradictory citations. Never guess or \
             silently drop material conflicts.",
        )
        .for_task_kinds([CognitiveTaskKind::Consolidate]),
    ]
}

/// Compose the three-layer `consolidate` system prompt.
pub fn compose_consolidate_prompt(
    lens: Option<&dyn DomainLens>,
    extensions: &[PromptExtension],
) -> Result<ComposedPrompt, SpiError> {
    compose_prompt(
        CONSOLIDATE_METHODOLOGY,
        CognitiveTaskKind::Consolidate,
        CONSOLIDATE_BASE_CONTRACT,
        builtin_consolidate_modules(),
        lens,
        extensions,
    )
}

/// Compose the `deliberate` system prompt with Layer 1, empty Layer 2, and
/// validated Layer 3 extensions plus optional [`DomainLens`] guidance.
pub fn compose_deliberate_prompt(
    lens: Option<&dyn DomainLens>,
    extensions: &[PromptExtension],
) -> Result<ComposedPrompt, SpiError> {
    compose_prompt(
        DELIBERATE_METHODOLOGY,
        CognitiveTaskKind::Deliberate,
        DELIBERATE_BASE_CONTRACT,
        Vec::new(),
        lens,
        extensions,
    )
}

/// Validate every Layer 3 extension in `extensions`, including entries whose
/// `task_kinds` filter excludes the current task (fail closed on malformed
/// configs).
fn validate_extensions(extensions: &[PromptExtension]) -> Result<(), SpiError> {
    let mut seen: HashSet<&str> = HashSet::with_capacity(extensions.len());
    for ext in extensions {
        let id = ext.id.trim();
        if id.is_empty() {
            return Err(SpiError::InvalidInput(
                "prompt extension id must not be empty".to_string(),
            ));
        }
        if id.to_ascii_lowercase().starts_with(RESERVED_MODULE_PREFIX) {
            return Err(SpiError::InvalidInput(format!(
                "prompt extension id '{id}' uses reserved prefix '{RESERVED_MODULE_PREFIX}'"
            )));
        }
        if ext.title.trim().is_empty() {
            return Err(SpiError::InvalidInput(format!(
                "prompt extension '{id}' title must not be empty"
            )));
        }
        if ext.content.trim().is_empty() {
            return Err(SpiError::InvalidInput(format!(
                "prompt extension '{id}' content must not be empty"
            )));
        }
        if !seen.insert(id) {
            return Err(SpiError::InvalidInput(format!(
                "duplicate prompt extension id '{id}'"
            )));
        }
    }
    Ok(())
}

fn compose_prompt(
    methodology: &str,
    task_kind: CognitiveTaskKind,
    base_contract: &str,
    builtin_modules: Vec<PromptModule>,
    lens: Option<&dyn DomainLens>,
    extensions: &[PromptExtension],
) -> Result<ComposedPrompt, SpiError> {
    validate_extensions(extensions)?;

    let matching_builtins: Vec<PromptModule> = builtin_modules
        .into_iter()
        .filter(|module| module.applies_to(task_kind))
        .collect();
    let matching_extensions: Vec<PromptModule> = extensions
        .iter()
        .filter(|ext| ext.applies_to(task_kind))
        .cloned()
        .collect();

    let mut rendered = base_contract.to_string();

    if !matching_builtins.is_empty() {
        rendered.push_str("\n\n## Methodology modules\n");
        for module in &matching_builtins {
            rendered.push_str(&format!(
                "\n### [{}] {}\n{}\n",
                module.id, module.title, module.content
            ));
        }
    }

    let has_domain_lens = lens.is_some();
    if !matching_extensions.is_empty() || has_domain_lens {
        rendered.push_str(&format!("\n\n{LAYER_3_PRECEDENCE_HEADER}\n"));
        for ext in &matching_extensions {
            rendered.push_str(&format!(
                "\n### [{}] {}\n{}\n",
                ext.id, ext.title, ext.content
            ));
        }
        if let Some(lens) = lens {
            render_domain_guidance(&mut rendered, lens.describe(task_kind));
        }
    }

    Ok(ComposedPrompt {
        methodology: methodology.to_string(),
        task_kind,
        base_contract: base_contract.to_string(),
        builtin_modules: matching_builtins,
        extensions: matching_extensions,
        has_domain_lens,
        rendered,
    })
}

pub(crate) fn render_domain_guidance(out: &mut String, output: LensOutput<'_>) {
    let LensOutput {
        persona_and_stance,
        salience_criteria,
        evidence_bar,
        redlines,
    } = output;
    out.push_str(&format!(
        "\n## Domain guidance\nPersona and stance: {persona_and_stance}\n\
         Salience criteria: {salience_criteria}\nEvidence bar: {evidence_bar}\nRedlines:\n"
    ));
    for redline in redlines {
        out.push_str(&format!("- {redline}\n"));
    }
}
