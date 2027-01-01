use std::num::{NonZeroU64, NonZeroUsize};
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use mindcore_runtime::{ConsolidateTarget, OpenMode};

use crate::meta::{
    ENV_AUTHORITY_ROOT, ENV_JOURNAL_DIR, ENV_MIND_ID, ENV_MODE, ENV_PRINCIPAL_ID, ENV_TENANT,
};
#[cfg(feature = "embed")]
use crate::meta::{ENV_EMBED_ENDPOINT, ENV_EMBED_MODEL};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum ModeArg {
    #[default]
    Auto,
    #[value(name = "read_only", alias = "read-only")]
    ReadOnly,
    #[value(name = "read_write", alias = "read-write")]
    ReadWrite,
}

impl ModeArg {
    pub fn as_str(self) -> &'static str {
        match self {
            ModeArg::Auto => "auto",
            ModeArg::ReadOnly => "read_only",
            ModeArg::ReadWrite => "read_write",
        }
    }
}

impl From<ModeArg> for OpenMode {
    fn from(value: ModeArg) -> Self {
        match value {
            ModeArg::Auto => OpenMode::Auto,
            ModeArg::ReadOnly => OpenMode::ReadOnly,
            ModeArg::ReadWrite => OpenMode::ReadWrite,
        }
    }
}

/// Global connection and output flags shared across CLI subcommands and `mindcore mcp`.
#[derive(Clone, Debug, Args)]
pub struct ConnectionArgs {
    /// Authority root directory containing `tenants/<tenant>/authority.sqlite3`.
    #[arg(long, global = true, env = ENV_AUTHORITY_ROOT)]
    pub authority_root: Option<PathBuf>,

    /// Optional durable journal directory for staged write settlement (e.g., `review`).
    #[arg(long, global = true, env = ENV_JOURNAL_DIR)]
    pub journal_dir: Option<PathBuf>,

    /// Tenant identifier token (`^[a-z0-9][a-z0-9_-]{0,62}$`).
    #[arg(long, global = true, env = ENV_TENANT)]
    pub tenant: Option<String>,

    /// Target Mind identifier.
    #[arg(long, global = true, env = ENV_MIND_ID)]
    pub mind_id: Option<String>,

    /// Authenticated principal identifier (no ambient credentials).
    #[arg(long, global = true, env = ENV_PRINCIPAL_ID)]
    pub principal_id: Option<String>,

    /// SQLite open mode: `auto` (default), `read_only`, or `read_write`.
    #[arg(long, global = true, env = ENV_MODE, value_enum, default_value_t = ModeArg::Auto)]
    pub mode: ModeArg,

    /// Emit structured JSON on stdout (and structured JSON errors on stderr).
    #[arg(long, global = true)]
    pub json: bool,

    /// Explicitly enable administrative write subcommands and MCP admin tools.
    /// Flag-only by design: never controlled by environment variables.
    #[arg(long, global = true)]
    pub allow_admin_writes: bool,

    /// OpenAI-compatible embeddings endpoint (non-credential; requires `--features embed`).
    #[cfg(feature = "embed")]
    #[arg(long, global = true, env = ENV_EMBED_ENDPOINT)]
    pub embed_endpoint: Option<String>,

    /// Embedding model name (non-credential; requires `--features embed`).
    #[cfg(feature = "embed")]
    #[arg(long, global = true, env = ENV_EMBED_MODEL)]
    pub embed_model: Option<String>,
}

/// Single-binary Mindcore CLI, stdio MCP server, and embedded agent skill.
#[derive(Clone, Debug, Parser)]
#[command(name = "mindcore", version, about)]
pub struct Cli {
    /// Print the embedded agent skill specification (`SKILL.md`) to stdout and exit 0.
    #[arg(long)]
    pub skill: bool,

    #[command(flatten)]
    pub conn: ConnectionArgs,

    #[command(subcommand)]
    pub command: Option<Command>,
}

fn parse_max_candidates(raw: &str) -> Result<usize, String> {
    let value: usize = raw
        .parse()
        .map_err(|_| "max-candidates must be an integer in 1..=256".to_owned())?;
    if (1..=256).contains(&value) {
        Ok(value)
    } else {
        Err("max-candidates must be between 1 and 256".to_owned())
    }
}

fn parse_max_records(raw: &str) -> Result<usize, String> {
    let value: usize = raw
        .parse()
        .map_err(|_| "max-records must be an integer in 1..=256".to_owned())?;
    if (1..=256).contains(&value) {
        Ok(value)
    } else {
        Err("max-records must be between 1 and 256".to_owned())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum ConsolidateTargetArg {
    Knowledge,
    Cognition,
    #[default]
    Both,
}

impl From<ConsolidateTargetArg> for ConsolidateTarget {
    fn from(value: ConsolidateTargetArg) -> Self {
        match value {
            ConsolidateTargetArg::Knowledge => ConsolidateTarget::Knowledge,
            ConsolidateTargetArg::Cognition => ConsolidateTarget::Cognition,
            ConsolidateTargetArg::Both => ConsolidateTarget::Both,
        }
    }
}

#[derive(Clone, Debug, Subcommand)]
pub enum Command {
    /// Idempotently create the authority root, tenant, Mind, and default subject, and emit a
    /// copy-ready credential-free MCP client configuration.
    Init {
        /// Optional human-readable display name for a newly created Mind.
        #[arg(long)]
        display_name: Option<String>,

        /// Default subject to ensure idempotently (default: `default`).
        #[arg(long, default_value = "default")]
        subject: String,
    },

    /// Manage Minds in the tenant authority (create, list, get).
    Mind {
        #[command(subcommand)]
        command: MindCommand,
    },

    /// Manage subjects within the target Mind.
    Subject {
        #[command(subcommand)]
        command: SubjectCommand,
    },

    /// Manage live SQLite grants within the target Mind.
    Grant {
        #[command(subcommand)]
        command: GrantCommand,
    },

    /// Inspect memory candidates awaiting review within the target Mind.
    Candidates {
        #[command(subcommand)]
        command: CandidatesCommand,
    },

    /// Read or mutate live memory records within the target Mind.
    Memory {
        #[command(subcommand)]
        command: MemoryCommand,
    },

    /// Assemble a deterministic MindFrame via the authenticated frame composition.
    Frame {
        /// Complete `FrameArguments` JSON string (pass-through replay mode).
        #[arg(long, conflicts_with_all = ["file", "subject", "counterparty_id", "scene_ctx", "query", "selection", "max_items", "k", "per_document_cap", "budget", "min_reserve", "now", "host_ext_json", "watermark_json"])]
        request_json: Option<String>,

        /// Path to a JSON file containing complete `FrameArguments` (pass-through replay mode).
        #[arg(long, conflicts_with_all = ["request_json", "subject", "counterparty_id", "scene_ctx", "query", "selection", "max_items", "k", "per_document_cap", "budget", "min_reserve", "now", "host_ext_json", "watermark_json"])]
        file: Option<PathBuf>,

        /// Subject identifier for memory recall (ergonomic mode).
        #[arg(long)]
        subject: Option<String>,

        /// Counterparty identifier for frame assembly (default: empty string).
        #[arg(long)]
        counterparty_id: Option<String>,

        /// Scene context text metered into `m_delta` (default: empty string).
        #[arg(long)]
        scene_ctx: Option<String>,

        /// Retrieval query text (default: empty string).
        #[arg(long)]
        query: Option<String>,

        /// Memory selection JSON object (default: `{"mode":"subject_all"}`).
        #[arg(long)]
        selection: Option<String>,

        /// Maximum recalled memory items (default: 20).
        #[arg(long)]
        max_items: Option<u64>,

        /// Maximum retrieval results `k` (default: 10).
        #[arg(long)]
        k: Option<usize>,

        /// Maximum retrieved sections per document (default: 5).
        #[arg(long)]
        per_document_cap: Option<usize>,

        /// Total frame token/byte budget (default: 2048).
        #[arg(long)]
        budget: Option<usize>,

        /// Minimum reserve budget (default: 0).
        #[arg(long)]
        min_reserve: Option<usize>,

        /// Explicit RFC 3339 assembly timestamp (defaults to current UTC time).
        #[arg(long)]
        now: Option<String>,

        /// Optional `host_ext` JSON object (admits only `correlation_id` and `timestamp`).
        #[arg(long)]
        host_ext_json: Option<String>,

        /// Optional watermark JSON object for re-presented frame checks.
        #[arg(long)]
        watermark_json: Option<String>,
    },

    /// Check authority connectivity, effective access mode, Mind status, and carrier id.
    Status,

    /// Pack a budgeted context pack of memory records and knowledge entries.
    #[command(name = "recall-context")]
    RecallContext {
        /// Subject identifier to recall records for.
        #[arg(long)]
        subject: String,

        /// Selection JSON object (default: `{"mode":"subject_all"}`).
        #[arg(long, default_value = r#"{"mode":"subject_all"}"#)]
        selection: String,

        /// Maximum number of recalled items.
        #[arg(long, default_value_t = 20)]
        max_items: u64,

        /// Optional SPOKE wire-byte budget cap.
        #[arg(long)]
        max_bytes: Option<u64>,

        /// Optional lexical/semantic query string.
        #[arg(long)]
        query: Option<String>,

        /// Optional pagination cursor.
        #[arg(long)]
        cursor: Option<String>,

        /// Token packing budget (positive integer).
        #[arg(long, default_value_t = NonZeroUsize::new(2048).expect("nonzero"))]
        max_tokens: NonZeroUsize,

        /// Optional byte reserve for Knowledge entries (defaults to 50/50 water-filling split, clamped to max_tokens).
        #[arg(long)]
        knowledge_reserve: Option<usize>,
    },

    /// Recall live memory records for a subject.
    Recall {
        /// Subject identifier to recall records for.
        #[arg(long)]
        subject: String,

        /// Selection JSON object (default: `{"mode":"subject_all"}`).
        #[arg(long, default_value = r#"{"mode":"subject_all"}"#)]
        selection: String,

        /// Maximum number of recalled items.
        #[arg(long, default_value_t = 20)]
        max_items: u64,

        /// Optional SPOKE wire-byte budget cap.
        #[arg(long)]
        max_bytes: Option<u64>,

        /// Optional query string.
        #[arg(long)]
        query: Option<String>,

        /// Optional pagination cursor.
        #[arg(long)]
        cursor: Option<String>,
    },

    /// Rank admitted document sections matching a query.
    Search {
        /// Search query string.
        #[arg(long)]
        query: String,

        /// Maximum number of hits to return (positive integer).
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },

    /// Read or write knowledge entries.
    Knowledge {
        #[command(subcommand)]
        command: KnowledgeCommand,
    },

    /// Read the Mind's derived cognition records and `MindState`, or append one record.
    Cognition {
        #[command(subcommand)]
        command: Option<CognitionCommand>,
    },

    /// Read-only Write Lint precheck: judge one external write without writing anything.
    #[command(name = "lint-write")]
    LintWrite {
        /// Write target kind: `memory`, `knowledge`, `cognition`, or `document`.
        #[arg(long, value_enum)]
        kind: LintWriteArg,

        /// Memory capture content as a JSON object (e.g. `{"text":"..."}`).
        #[arg(long, conflicts_with = "file")]
        content_json: Option<String>,

        /// `KnowledgeEntry` JSON string.
        #[arg(long, conflicts_with = "file")]
        entry_json: Option<String>,

        /// Cognition record JSON string.
        #[arg(long, conflicts_with = "file")]
        record_json: Option<String>,

        /// Source document text.
        #[arg(long, conflicts_with = "file")]
        text: Option<String>,

        /// Path to a JSON or text file containing the payload (document text for `document`).
        #[arg(long)]
        file: Option<PathBuf>,

        /// Subject identifier (memory kind).
        #[arg(long)]
        subject: Option<String>,

        /// Context placement identifier (memory kind).
        #[arg(long)]
        context: Option<String>,

        /// Optional JSON object for `extensions` (memory kind).
        #[arg(long)]
        extensions_json: Option<String>,
    },

    /// Read pinned source documents and byte-range passages.
    Source {
        #[command(subcommand)]
        command: SourceCommand,
    },

    /// Capture one memory with mandatory idempotency key and source provenance.
    Capture {
        /// Subject identifier this capture belongs to.
        #[arg(long)]
        subject: String,

        /// Plain-text capture content (wrapped as `{"text": "..."}`).
        #[arg(long, conflicts_with = "content_json")]
        content: Option<String>,

        /// Raw JSON object capture content (must include `text` as required by SPOKE).
        #[arg(long, conflicts_with = "content")]
        content_json: Option<String>,

        /// Optional context placement identifier (defaults to shared).
        #[arg(long)]
        context: Option<String>,

        /// Optional kind hint passed through to SPOKE capture.
        #[arg(long)]
        kind_hint: Option<String>,

        /// Optional RFC 3339 occurrence timestamp.
        #[arg(long)]
        occurred_at: Option<String>,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,

        /// Source identifier stored at `extensions.mindcore.source_id`.
        #[arg(long)]
        source_id: Option<String>,

        /// Quote span JSON object stored at `extensions.mindcore.quote_span`.
        #[arg(long)]
        quote_span: Option<String>,

        /// Typed provenance kind stored at `extensions.mindcore.provenance_kind` (default: `document_span`).
        #[arg(long, value_enum, default_value_t = SourceKindArg::DocumentSpan)]
        source_kind: SourceKindArg,

        /// Provenance reference for `conversation_ref` (`conversation_id:turn_id:message_id` or JSON) or `manual_note` (`author_id:note` or JSON).
        #[arg(long)]
        source_ref: Option<String>,

        /// Optional JSON object merged into wire `extensions` (may supply `mindcore.source_id` / `mindcore.quote_span`).
        #[arg(long)]
        extensions_json: Option<String>,

        /// Opt-in: immediately promote captured candidate(s) (default: false; requires `--allow-admin-writes`, live `review` + `records_write` grants, and no `--journal-dir` in `shared_sqlite`).
        #[arg(long)]
        auto_promote: bool,

        /// Read-only Write Lint precheck: print the report and return without writing (no admin flag needed).
        #[arg(long)]
        dry_run: bool,
    },

    /// Settle one capture through a host-injected Reasoner (advertised only when one is installed).
    Absorb {
        /// Subject identifier this capture belongs to.
        #[arg(long)]
        subject: String,

        /// Plain-text capture content (wrapped as `{"text": "..."}`).
        #[arg(long, conflicts_with = "content_json")]
        content: Option<String>,

        /// Raw JSON object capture content (must include `text` as required by SPOKE).
        #[arg(long, conflicts_with = "content")]
        content_json: Option<String>,

        /// Optional context placement identifier (defaults to shared).
        #[arg(long)]
        context: Option<String>,

        /// Optional kind hint passed through to SPOKE capture.
        #[arg(long)]
        kind_hint: Option<String>,

        /// Optional RFC 3339 occurrence timestamp.
        #[arg(long)]
        occurred_at: Option<String>,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,

        /// Source identifier stored at `extensions.mindcore.source_id`.
        #[arg(long)]
        source_id: Option<String>,

        /// Quote span JSON object stored at `extensions.mindcore.quote_span`.
        #[arg(long)]
        quote_span: Option<String>,

        /// Typed provenance kind stored at `extensions.mindcore.provenance_kind` (default: `document_span`).
        #[arg(long, value_enum, default_value_t = SourceKindArg::DocumentSpan)]
        source_kind: SourceKindArg,

        /// Provenance reference for `conversation_ref` (`conversation_id:turn_id:message_id` or JSON) or `manual_note` (`author_id:note` or JSON).
        #[arg(long)]
        source_ref: Option<String>,

        /// Optional JSON object merged into wire `extensions`.
        #[arg(long)]
        extensions_json: Option<String>,
    },

    /// Sweep and settle already-pending candidates for one subject through a host-injected
    /// Reasoner (advertised only when one is installed).
    AbsorbPending {
        /// Subject whose pending candidates will be listed and evaluated.
        #[arg(long)]
        subject: String,

        /// Optional capture/source context filter.
        #[arg(long)]
        context: Option<String>,

        /// Maximum number of pending candidates to process (1..=256).
        #[arg(long, default_value_t = 32, value_parser = parse_max_candidates)]
        max_candidates: usize,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,

        /// Optional opaque pagination cursor from a previous page's `next_cursor`.
        #[arg(long)]
        cursor: Option<String>,

        /// Skip candidates that already carry a durable escalation marker.
        #[arg(long)]
        skip_escalated: bool,
    },

    /// Consolidate stable Memory records into Knowledge and Cognition through a host-injected
    /// Reasoner (advertised only when one is installed).
    Consolidate {
        /// Subject whose live Memory records are consolidated.
        #[arg(long)]
        subject: String,

        /// Optional capture/source context filter.
        #[arg(long)]
        context: Option<String>,

        /// Maximum number of live Memory records to read (1..=256).
        #[arg(long, default_value_t = 32, value_parser = parse_max_records)]
        max_records: usize,

        /// Which layers this call may write to.
        #[arg(long, value_enum, default_value_t = ConsolidateTargetArg::Both)]
        target: ConsolidateTargetArg,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,

        /// Optional opaque pagination cursor from a previous page's `next_cursor`.
        #[arg(long)]
        cursor: Option<String>,
    },

    /// Deliberate one cognition target over explicit evidence (requires a host-injected Reasoner
    /// and the `deliberation` feature).
    #[cfg(feature = "deliberation")]
    Deliberate {
        /// `CognitionTarget` JSON string.
        #[arg(long, conflicts_with = "file")]
        target_json: Option<String>,

        /// Path to a JSON file containing a `CognitionTarget`.
        #[arg(long, conflicts_with = "target_json")]
        file: Option<PathBuf>,

        /// Evidence JSON array of `{"id": string, "text": string}` objects (default: `[]`).
        #[arg(long)]
        evidence_json: Option<String>,

        /// Elapsed-time budget in milliseconds (default: 30000).
        #[arg(long)]
        timeout_ms: Option<u64>,

        /// Optional idempotency key for replaying the same deliberation.
        #[arg(long)]
        idempotency_key: Option<String>,
    },

    /// Inspect or dismiss durable escalation markers (dismissal requires `--allow-admin-writes`).
    Escalations {
        #[command(subcommand)]
        command: EscalationsCommand,
    },

    /// Inspect or compact retained receipts, journal rows, and pending candidates (requires
    /// `--allow-admin-writes`).
    Retention {
        #[command(subcommand)]
        command: RetentionCommand,
    },

    /// Admin write: review a pending memory candidate (requires `--allow-admin-writes`).
    Review {
        /// Pending candidate identifier.
        #[arg(long)]
        candidate_id: String,

        /// Decision JSON string (e.g. `{"action":"promote"}`).
        #[arg(long, conflicts_with = "file")]
        decision_json: Option<String>,

        /// Path to a JSON file containing the decision object.
        #[arg(long, conflicts_with = "decision_json")]
        file: Option<PathBuf>,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,
    },

    /// Admin write: adopt a shared knowledge entry (requires `--allow-admin-writes`).
    Adopt {
        /// `KnowledgeAdoptRequest` JSON string.
        #[arg(long, conflicts_with = "file")]
        request_json: Option<String>,

        /// Path to a JSON file containing the `KnowledgeAdoptRequest`.
        #[arg(long, conflicts_with = "request_json")]
        file: Option<PathBuf>,
    },

    /// Admin write / receipt resolution: inspect a write receipt (requires `--allow-admin-writes`).
    #[command(name = "write-receipt")]
    WriteReceipt {
        /// Receipt namespace: `memory`, `document`, or `knowledge`.
        #[arg(long, value_enum)]
        kind: ReceiptKind,

        /// Memory operation name (e.g. `memory.capture`, `knowledge.put`).
        #[arg(long)]
        operation: Option<String>,

        /// Idempotency key for `memory` (or `knowledge` receipt lookup).
        #[arg(long)]
        idempotency_key: Option<String>,

        /// Request id for `document` (or `knowledge` document-gate) receipt lookup.
        #[arg(long)]
        request_id: Option<String>,

        /// Optional caller request digest for `document`/`knowledge` receipt verification.
        #[arg(long)]
        digest: Option<String>,
    },

    /// Admin write: embed and store vectors for documents, knowledge, and memory (requires
    /// `--allow-admin-writes` and a configured embedder; only compiled with `--features embed`).
    #[cfg(feature = "embed")]
    Reindex,

    /// Run the stdio JSON-RPC 2.0 MCP server until stdin reaches EOF.
    Mcp,
}

#[derive(Clone, Debug, Subcommand)]
pub enum EscalationsCommand {
    /// List live escalation markers (requires a live `recall` grant).
    List,

    /// Admin write: dismiss one escalation marker (requires `--allow-admin-writes` and a live
    /// `review` or `admin` grant).
    Dismiss {
        /// Escalation marker identifier to dismiss.
        #[arg(long)]
        escalation_id: String,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum RetentionCommand {
    /// Admin read: report retained receipt, journal, escalation, and candidate counts (requires
    /// `--allow-admin-writes` and a live `admin` grant).
    Stats,

    /// Admin write: compact expired receipts, journal rows, and pending candidates (requires
    /// `--allow-admin-writes` and a live `admin` grant).
    Compact {
        /// Optional RFC 3339 compaction timestamp (defaults to current UTC time).
        #[arg(long)]
        now: Option<String>,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum CognitionCommand {
    /// Admin write: append one validated cognition record (requires `--allow-admin-writes`).
    Append {
        /// Cognition record JSON string.
        #[arg(long, conflicts_with = "file")]
        record_json: Option<String>,

        /// Path to a JSON file containing the cognition record.
        #[arg(long, conflicts_with = "record_json")]
        file: Option<PathBuf>,

        /// Carrier revision the caller observed before this append.
        #[arg(long)]
        expected_carrier_revision: u64,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,

        /// Read-only Write Lint precheck: print the report and return without writing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum LintWriteArg {
    Memory,
    Knowledge,
    Cognition,
    Document,
}

#[derive(Clone, Debug, Subcommand)]
pub enum KnowledgeCommand {
    /// List admitted knowledge entries (keyset-paginated when `--limit` or `--cursor` is supplied).
    List {
        /// Optional positive page size for keyset pagination.
        #[arg(long)]
        limit: Option<u32>,

        /// Optional `kp1.` keyset pagination cursor.
        #[arg(long)]
        cursor: Option<String>,
    },

    /// Get a single knowledge entry by id (optionally at a pinned revision).
    Get {
        /// Knowledge entry identifier.
        #[arg(long)]
        entry_id: String,

        /// Optional historical revision number.
        #[arg(long)]
        revision: Option<u64>,
    },

    /// Admin write: put a knowledge entry (requires `--allow-admin-writes`).
    Put {
        /// `KnowledgeEntry` JSON string.
        #[arg(long, conflicts_with = "file")]
        entry_json: Option<String>,

        /// Path to a JSON file containing a `KnowledgeEntry`.
        #[arg(long, conflicts_with = "entry_json")]
        file: Option<PathBuf>,

        /// Optional optimistic concurrency base revision.
        #[arg(long)]
        expected_base_revision: Option<u64>,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,

        /// Read-only Write Lint precheck: print the report and return without writing.
        #[arg(long)]
        dry_run: bool,
    },

    /// Admin write: supersede a knowledge entry with another live entry (requires `--allow-admin-writes`).
    Supersede {
        /// Knowledge entry identifier to supersede.
        #[arg(long)]
        entry_id: String,

        /// Optimistic concurrency base revision of the entry being superseded.
        #[arg(long)]
        expected_base_revision: u64,

        /// Identifier of the live replacement knowledge entry.
        #[arg(long)]
        superseding_entry_id: String,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,
    },

    /// Admin write: revoke a knowledge entry without a successor (requires `--allow-admin-writes`).
    Revoke {
        /// Knowledge entry identifier to revoke.
        #[arg(long)]
        entry_id: String,

        /// Optional optimistic concurrency base revision.
        #[arg(long)]
        expected_base_revision: Option<u64>,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,
    },

    /// List retired (superseded or revoked) knowledge entries.
    Retired {
        /// Positive page size (1..=512).
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=512))]
        limit: u32,

        /// Optional opaque `kr1.` keyset pagination cursor.
        #[arg(long)]
        cursor: Option<String>,
    },

    /// Walk one knowledge entry's persisted supersession history chain.
    History {
        /// Knowledge entry identifier.
        #[arg(long)]
        entry_id: String,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum MemoryCommand {
    /// Admin write: update one live memory record's content (requires `--allow-admin-writes`).
    Update {
        /// Record identifier.
        #[arg(long)]
        record_id: String,

        /// Optimistic concurrency expected revision (positive integer).
        #[arg(long)]
        expected_revision: NonZeroU64,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,

        /// Replacement content JSON object (e.g. `{"text":"..."}`).
        #[arg(long, conflicts_with = "file")]
        content_json: Option<String>,

        /// Path to a JSON file containing the replacement content object.
        #[arg(long, conflicts_with = "content_json")]
        file: Option<PathBuf>,

        /// Read-only Write Lint precheck: print the report and return without writing.
        #[arg(long)]
        dry_run: bool,
    },

    /// Admin write: tombstone one live memory record (requires `--allow-admin-writes`).
    Delete {
        /// Record identifier.
        #[arg(long)]
        record_id: String,

        /// Optimistic concurrency expected revision (positive integer).
        #[arg(long)]
        expected_revision: NonZeroU64,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,

        /// Optional human-readable reason recorded on the tombstone.
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum SourceCommand {
    /// Read a source document (current authorized head or pinned `--version`).
    Read {
        /// Source document entry identifier.
        #[arg(long)]
        entry_id: String,

        /// Optional pinned version number.
        #[arg(long)]
        version: Option<u64>,
    },

    /// Cut a UTF-8 byte-range passage from a pinned source document version.
    Passage {
        /// Source document entry identifier.
        #[arg(long)]
        entry_id: String,

        /// Pinned version number.
        #[arg(long)]
        version: u64,

        /// Inclusive start byte offset.
        #[arg(long)]
        byte_start: u64,

        /// Exclusive end byte offset.
        #[arg(long)]
        byte_end: u64,
    },

    /// Admin write: write one bare-Git source document (`spec.*`) (requires `--allow-admin-writes`).
    Write {
        /// Reserved source document entry identifier (must start with `spec.`).
        #[arg(long)]
        entry_id: String,

        /// Exact UTF-8 source text (wrapped as a source envelope).
        #[arg(long, conflicts_with = "file")]
        text: Option<String>,

        /// Path to a UTF-8 source file (wrapped as a source envelope).
        #[arg(long, conflicts_with = "text")]
        file: Option<PathBuf>,

        /// Optional optimistic concurrency base revision of an existing document.
        #[arg(long)]
        expected_base_revision: Option<u64>,

        /// Mandatory request id / idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        request_id: String,

        /// Read-only Write Lint precheck: print the report and return without writing.
        #[arg(long)]
        dry_run: bool,
    },

    /// Admin write: import UTF-8 source files as a create-only batch (requires `--allow-admin-writes`).
    Import {
        /// Mandatory batch id / idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        batch_id: String,

        /// One or more UTF-8 source files to import.
        #[arg(long = "file", required = true)]
        files: Vec<PathBuf>,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum MindCommand {
    /// Create a new Mind in the tenant authority (uses global `--mind-id` if provided).
    Create {
        /// Optional human-readable display name for the new Mind.
        #[arg(long)]
        display_name: Option<String>,
    },

    /// List Minds visible to `--principal-id` (does not require `--mind-id`).
    List,

    /// Read metadata for a single Mind (uses global `--mind-id`).
    Get,
}

#[derive(Clone, Debug, Subcommand)]
pub enum SubjectCommand {
    /// Idempotently get or create a subject (requires live `capture` or `admin` grant).
    Ensure {
        /// Subject identifier to ensure.
        #[arg(long)]
        subject: String,

        /// Optional kind namespace (must be paired with `--kind-id`).
        #[arg(long)]
        kind_ns: Option<String>,

        /// Optional kind identifier (must be paired with `--kind-ns`).
        #[arg(long)]
        kind_id: Option<String>,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum GrantCommand {
    /// Admin write: issue a grant in the target Mind (requires `--allow-admin-writes`).
    Issue {
        /// Grantee principal identifier receiving the grant.
        #[arg(long)]
        grantee: String,

        /// Capability name(s) to grant (repeatable or comma-separated).
        #[arg(long = "capability", value_delimiter = ',', required = true)]
        capabilities: Vec<String>,

        /// Optional subject scope (omitted = space-wide).
        #[arg(long)]
        subject: Option<String>,

        /// Optional placement context restriction(s) (repeatable or comma-separated).
        #[arg(long = "context-id", value_delimiter = ',')]
        context_ids: Vec<String>,

        /// Allow shared visibility when `--context-id` is set.
        #[arg(long)]
        shared_access: bool,

        /// Optional RFC 3339 expiry timestamp.
        #[arg(long)]
        expires_at: Option<String>,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,
    },

    /// Admin write: revoke an existing grant (requires `--allow-admin-writes`).
    Revoke {
        /// Grant identifier to revoke.
        #[arg(long)]
        grant_id: String,

        /// Optimistic concurrency expected revision (positive integer).
        #[arg(long)]
        expected_revision: NonZeroU64,

        /// Mandatory idempotency key (1..=128 bytes, no control characters).
        #[arg(long)]
        idempotency_key: String,
    },

    /// List grants visible to the authenticated principal (admin sees all; others see own).
    List {
        /// Optional admin-only filter selecting grants held by this grantee.
        #[arg(long)]
        grantee: Option<String>,

        /// Optional subject scope filter.
        #[arg(long)]
        subject: Option<String>,

        /// Optional positive page size.
        #[arg(long)]
        limit: Option<NonZeroU64>,

        /// Optional opaque pagination cursor.
        #[arg(long)]
        cursor: Option<String>,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum CandidatesCommand {
    /// List memory candidates for a subject (requires live `review` grant).
    List {
        /// Subject identifier to list candidates for.
        #[arg(long)]
        subject: String,

        /// Optional status filter: `pending` or `consumed`.
        #[arg(long, value_enum)]
        status: Option<CandidateStatusArg>,

        /// Optional positive page size.
        #[arg(long)]
        limit: Option<NonZeroU64>,

        /// Optional opaque pagination cursor.
        #[arg(long)]
        cursor: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CandidateStatusArg {
    Pending,
    Consumed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ReceiptKind {
    Memory,
    Document,
    Knowledge,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum SourceKindArg {
    #[default]
    #[value(name = "document_span", alias = "document-span")]
    DocumentSpan,
    #[value(name = "conversation_ref", alias = "conversation-ref")]
    ConversationRef,
    #[value(name = "manual_note", alias = "manual-note")]
    ManualNote,
}

impl SourceKindArg {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceKindArg::DocumentSpan => "document_span",
            SourceKindArg::ConversationRef => "conversation_ref",
            SourceKindArg::ManualNote => "manual_note",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "document_span" | "document-span" => Some(SourceKindArg::DocumentSpan),
            "conversation_ref" | "conversation-ref" => Some(SourceKindArg::ConversationRef),
            "manual_note" | "manual-note" => Some(SourceKindArg::ManualNote),
            _ => None,
        }
    }
}
