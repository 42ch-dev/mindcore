/// Embedded self-description returned verbatim by `mindcore --skill`.
pub const SKILL_MD: &str = include_str!("../SKILL.md");

/// Capability addendum appended by `--skill` when a composed binary installs a `Reasoner` or
/// System One `Judge`.
pub const SKILL_REASONER_MD: &str = include_str!("../SKILL_REASONER.md");

/// Capability addendum appended by `--skill` when a composed binary installs a `Reasoner` with the
/// `deliberation` feature.
pub const SKILL_DELIBERATION_MD: &str = include_str!("../SKILL_DELIBERATION.md");

/// CLI subcommands advertised only when the matching provider is installed (`absorb`,
/// `absorb-pending`, `consolidate`, `deliberate`) or, for `reindex`, when the `embed` feature is
/// compiled and an embedder is configured.
pub const CAPABILITY_GATED_SUBCOMMANDS: &[&str] = &[
    "absorb",
    "absorb-pending",
    "consolidate",
    "deliberate",
    "reindex",
];

/// Environment variable names supported by the CLI and MCP server.
pub const ENV_AUTHORITY_ROOT: &str = "MINDCORE_AUTHORITY_ROOT";
pub const ENV_JOURNAL_DIR: &str = "MINDCORE_JOURNAL_DIR";
pub const ENV_TENANT: &str = "MINDCORE_TENANT";
pub const ENV_MIND_ID: &str = "MINDCORE_MIND_ID";
pub const ENV_PRINCIPAL_ID: &str = "MINDCORE_PRINCIPAL_ID";
pub const ENV_MODE: &str = "MINDCORE_MODE";
/// Non-credential OpenAI-compatible embeddings endpoint (only compiled with `embed`).
pub const ENV_EMBED_ENDPOINT: &str = "MINDCORE_EMBED_ENDPOINT";
/// Non-credential embedding model name (only compiled with `embed`).
pub const ENV_EMBED_MODEL: &str = "MINDCORE_EMBED_MODEL";

/// All `MINDCORE_*` environment variables declared by the CLI (zero credentials).
#[cfg(feature = "embed")]
pub const ALL_ENV_VARS: &[&str] = &[
    ENV_AUTHORITY_ROOT,
    ENV_JOURNAL_DIR,
    ENV_TENANT,
    ENV_MIND_ID,
    ENV_PRINCIPAL_ID,
    ENV_MODE,
    ENV_EMBED_ENDPOINT,
    ENV_EMBED_MODEL,
];

/// All `MINDCORE_*` environment variables declared by the default (network-free) CLI build.
#[cfg(not(feature = "embed"))]
pub const ALL_ENV_VARS: &[&str] = &[
    ENV_AUTHORITY_ROOT,
    ENV_JOURNAL_DIR,
    ENV_TENANT,
    ENV_MIND_ID,
    ENV_PRINCIPAL_ID,
    ENV_MODE,
];

/// Default least-privilege MCP tool names (always exposed by `mindcore mcp`).
pub const TOOL_STATUS: &str = "mind_status";
pub const TOOL_RECALL_CONTEXT: &str = "mind_recall_context";
pub const TOOL_RECALL: &str = "mind_recall";
pub const TOOL_SEARCH: &str = "mind_search";
pub const TOOL_KNOWLEDGE_LIST: &str = "mind_knowledge_list";
pub const TOOL_KNOWLEDGE_GET: &str = "mind_knowledge_get";
pub const TOOL_KNOWLEDGE_RETIRED: &str = "mind_knowledge_retired";
pub const TOOL_KNOWLEDGE_HISTORY: &str = "mind_knowledge_history";
pub const TOOL_COGNITION_READ: &str = "mind_cognition_read";
pub const TOOL_FRAME: &str = "mind_frame";
pub const TOOL_READ_SOURCE: &str = "mind_read_source";
pub const TOOL_SOURCE_PASSAGE: &str = "mind_source_passage";
pub const TOOL_CAPTURE: &str = "mind_capture";
pub const TOOL_CANDIDATES_LIST: &str = "mind_candidates_list";
pub const TOOL_LINT_WRITE: &str = "mind_lint_write";
pub const TOOL_ESCALATIONS_LIST: &str = "mind_escalations_list";

/// Admin write MCP tool names (hidden and refused unless `--allow-admin-writes` is passed).
pub const TOOL_REVIEW: &str = "mind_review";
pub const TOOL_KNOWLEDGE_PUT: &str = "mind_knowledge_put";
pub const TOOL_KNOWLEDGE_SUPERSEDE: &str = "mind_knowledge_supersede";
pub const TOOL_KNOWLEDGE_REVOKE: &str = "mind_knowledge_revoke";
pub const TOOL_ADOPT: &str = "mind_adopt";
pub const TOOL_WRITE_RECEIPT: &str = "mind_write_receipt";
pub const TOOL_SOURCE_WRITE: &str = "mind_source_write";
pub const TOOL_MEMORY_UPDATE: &str = "mind_memory_update";
pub const TOOL_MEMORY_DELETE: &str = "mind_memory_delete";
pub const TOOL_COGNITION_APPEND: &str = "mind_cognition_append";
pub const TOOL_ESCALATION_DISMISS: &str = "mind_escalation_dismiss";
pub const TOOL_RETENTION_STATS: &str = "mind_retention_stats";
pub const TOOL_RETENTION_COMPACT: &str = "mind_retention_compact";

/// Capability-gated MCP tool names: advertised when the composed binary installs the matching
/// provider (`Reasoner` or System One `Judge` for absorb/consolidate; `mind_deliberate` requires a
/// `Reasoner` plus the `deliberation` feature).
pub const TOOL_ABSORB: &str = "mind_absorb";
pub const TOOL_ABSORB_PENDING: &str = "mind_absorb_pending";
pub const TOOL_CONSOLIDATE: &str = "mind_consolidate";
pub const TOOL_DELIBERATE: &str = "mind_deliberate";
/// Admin tool advertised only when the `embed` feature is compiled and an embedder is configured.
pub const TOOL_REINDEX_VECTORS: &str = "mind_reindex_vectors";

/// Capability addendum appended by `--skill` when a composed binary installs a `Judge`.
pub const SKILL_JUDGE_MD: &str = "## Installed Capability: System One Judge\n\nThis composed binary installs a `Judge`. Non-generative judgment legs in `absorb`, `absorb-pending`, and `consolidate` route through the `Judge` first and escalate uncertain, redline, or generative legs to an installed `Reasoner` (or hold `Pending` / return `ReasonerUnavailable` when no `Reasoner` is installed). `Judge` failures return typed errors and never coerce to `\"no\"` or `drop`. Read paths remain strictly zero-`Judge`.\n";

/// Capability addendum appended by `--skill` when a configured embedder enables vector reindex.
pub const SKILL_EMBED_MD: &str = "## Vector Reindex (configured embedder)\n\n- `reindex` (admin-gated, requires `--allow-admin-writes`): embed and store vectors for document sections, knowledge entries, and memory records under the configured embedding identity. Returns `{document_sections, knowledge_entries, memory_records, batches}`.\n- `mind_reindex_vectors` (admin-only MCP tool): same reindex operation over MCP.\n";

/// All default least-privilege MCP tools.
pub const DEFAULT_MCP_TOOLS: &[&str] = &[
    TOOL_STATUS,
    TOOL_RECALL_CONTEXT,
    TOOL_RECALL,
    TOOL_SEARCH,
    TOOL_KNOWLEDGE_LIST,
    TOOL_KNOWLEDGE_GET,
    TOOL_KNOWLEDGE_RETIRED,
    TOOL_KNOWLEDGE_HISTORY,
    TOOL_COGNITION_READ,
    TOOL_FRAME,
    TOOL_READ_SOURCE,
    TOOL_SOURCE_PASSAGE,
    TOOL_CAPTURE,
    TOOL_CANDIDATES_LIST,
    TOOL_LINT_WRITE,
    TOOL_ESCALATIONS_LIST,
];

/// All admin MCP tools gated behind `--allow-admin-writes`.
pub const ADMIN_MCP_TOOLS: &[&str] = &[
    TOOL_REVIEW,
    TOOL_KNOWLEDGE_PUT,
    TOOL_COGNITION_APPEND,
    TOOL_KNOWLEDGE_SUPERSEDE,
    TOOL_KNOWLEDGE_REVOKE,
    TOOL_ADOPT,
    TOOL_WRITE_RECEIPT,
    TOOL_SOURCE_WRITE,
    TOOL_MEMORY_UPDATE,
    TOOL_MEMORY_DELETE,
    TOOL_ESCALATION_DISMISS,
    TOOL_RETENTION_STATS,
    TOOL_RETENTION_COMPACT,
];
