<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-en-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-en-light.svg" />
    <img src="docs/assets/hero-en-light.svg" alt="mindcore: Embedded Living Mind for AI Agents" width="1280" />
  </picture>
</h1>

[![CI](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml/badge.svg)](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust: stable](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![crates.io](https://img.shields.io/crates/v/mindcore-runtime.svg)](https://crates.io/crates/mindcore-runtime)

**Embedded Living Mind for AI Agents.** Mindcore keeps a Mind's memory, knowledge, and cognition in separate records inside one embedded store and exposes them through plain calls.

A zero-network Rust core for applications that need a Mind, with host-supplied AI callbacks and provenance across every revision.

**English** | [简体中文](README.zh-CN.md)

## What a Mind is

A Mind is one memory space, and its id is the space id. `mindcore-runtime` provides the `Mind` handle and the `minds::{create, list, get}` entry points. Every operation re-reads live grants and caches no authority.

`mindcore-base` defines the record types with no I/O, and `mindcore-sqlite` is the only implementation that persists them.

| Record | Stored as | Question it answers |
| --- | --- | --- |
| Memory | candidate reviewed into a retained record | What did the agent hear or observe? |
| Knowledge | scoped `KnowledgeEntry` with revisions | What did the agent adopt for itself, and from where? |
| Cognition | append-only carrier records derived into `MindState` | What does the agent currently judge true, and on what basis? |

<p align="center">
  <img src="docs/assets/mind-concept.png" alt="Without Mindcore one mutable heap; with Mindcore explicit writes with provenance keep Memory, Knowledge, and Cognition separate and feed a budgeted MindFrame." width="760" />
</p>

Reads never turn a memory into a belief. A shared source change never rewrites an adopted entry silently. Only an explicit carrier update changes the current judgment.

## Quickstart

```sh
# Rust host library
cargo add mindcore-runtime

# Standalone CLI and stdio MCP server
cargo install mindcore-cli

# Optional semantic embeddings for Rust hosts
cargo add mindcore-embed

# Native Shell / TypeScript module
nsh add mindcore-nshm

# Optional semantic embeddings Native Shell module
nsh add mindcore-embed-nshm
```

The whole Mindcore crate family comes from one source. Use matching crates.io releases for stable builds, or one Git revision when building unreleased changes. Do not mix registry and Git crates per crate, or a host can load two copies of the same types.

Start with [Quick start with one Mind in process](docs/quickstart.md), then read [Concepts](docs/concepts.md) for the record model and provenance.

## Four ways to reach one Mind

All four forms reach one kernel and apply the same live-grant admission rule. Before reading any target, Mindcore admits the `(principal, Mind)` pair against live grants. The cross-process contract is SPOKE Connect. There is no HTTP API.

| Form | Carried by | Use it for |
| --- | --- | --- |
| In-process Rust | `mindcore-runtime` (`Mind` handle and `minds::{create, list, get}`) | Rust hosts that link the library |
| SPOKE peer | `mindcore-daemon` over a Unix socket, or a host that assembles `MindcoreServe` | Any SPOKE Connect peer |
| In-process TSX | `mindcore-nshm` (the typed `"mindcore"` module) | Native Shell or TypeScript hosts that link the nshm |
| CLI and stdio MCP | `mindcore-cli` (the `mindcore` binary) | Coding agents, shells, and MCP clients on macOS, Linux, and Windows |

The Native Shell module calls the facade in process; TSX imports only `"mindcore"`. A TypeScript host that connects to a daemon uses the SPOKE peer form. Every form reads and writes the same SQLite store through `mindcore-sqlite`. See [Serve a peer](docs/serving.md) and [CLI and stdio MCP](docs/cli-mcp.md).

Optional semantic embeddings are shared across consumers through `mindcore-embed`, which builds the canonical `EmbeddingIdentity` (no host application name) and exposes layered Cargo features: `http` (default, blocking OpenAI-compatible HTTP over `ureq` + rustls), `local-discover` (default, explicit opt-in loopback discovery of Ollama and LM Studio), and the non-default `local-embedded` extension seam. Core crates never depend on it and stay zero-network. Native Shell hosts reach it through `mindcore-embed-nshm` (the `"mindcore-embed"` module); Mind Viewer uses that shared module instead of its former private `viewer-embedder`.

## Storage and guarantees

- One `ReadWrite` owner per database, unlimited `ReadOnly` readers, and concurrent SQLite writes under `SharedSqlite`.
- Keyed writes are idempotent and return receipts. Knowledge updates use `expected_base_revision` compare-and-swap.
- Provenance anchors resolve through retirement chains, and an adopted copy names its live source entry and revision.
- Migrations are append-only and immutable. `open` refuses newer, divergent, unrecognized, or unfinished schemas without touching the database.
- The knowledge, SPOKE, and deliberation layers ship as additive Cargo features of `mindcore-runtime`; the default build links no transport.
- Embedding HTTP/TLS transports live only in the outer `mindcore-embed` adapter, never in a core crate closure.

Read [Storage compatibility](docs/storage-compatibility.md) for the full open matrix and [SemVer and storage compatibility policy](docs/semver.md) for versioning.

Mindcore exposes Mind-level operations only. It has no HTTP listener, moves no data between stores, and ships no upgrade tool.

## For AI Agents

- [llms.txt](llms.txt) is the routing index for consumer agents (quickstart, concepts, CLI and MCP, storage compatibility, crate READMEs) and repository agents (for-agents, specs, ADRs).
- `mindcore --skill` prints the embedded CLI and MCP specification from the installed binary.
- [docs/for-agents.md](docs/for-agents.md) covers repository layout, checks, and public API invariants. Normative contracts live in [.agents/specs/](.agents/specs/README.md), and decisions live in [.agents/adr/](.agents/adr/README.md).

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) for local checks and conventions, [CHANGELOG.md](CHANGELOG.md) for release history, and [Release to crates.io](docs/releasing.md) for publishing steps.
