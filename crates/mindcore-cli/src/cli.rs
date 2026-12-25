use std::num::NonZeroUsize;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use mindcore_runtime::OpenMode;

use crate::meta::{
    ENV_AUTHORITY_ROOT, ENV_JOURNAL_DIR, ENV_MIND_ID, ENV_MODE, ENV_PRINCIPAL_ID, ENV_TENANT,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum ModeArg {
    #[default]
    Auto,
    #[value(name = "read_only", alias = "read-only")]
    ReadOnly,
    #[value(name = "read_write", alias = "read-write")]
    ReadWrite,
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

#[derive(Clone, Debug, Subcommand)]
pub enum Command {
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

    /// Read the Mind's derived cognition records and `MindState`.
    Cognition,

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

        /// Optional JSON object merged into wire `extensions` (may supply `mindcore.source_id` / `mindcore.quote_span`).
        #[arg(long)]
        extensions_json: Option<String>,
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

    /// Run the stdio JSON-RPC 2.0 MCP server until stdin reaches EOF.
    Mcp,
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ReceiptKind {
    Memory,
    Document,
    Knowledge,
}
