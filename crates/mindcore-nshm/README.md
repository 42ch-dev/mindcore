# mindcore-nshm

`mindcore-nshm` is the typed Native Shell module registered under the `"mindcore"` specifier for in-process Native Shell and TypeScript hosts. It calls `mindcore-runtime` in-process — no daemon, socket, or network transport — and exposes one authenticated client and its Mind handles.

## Integration

Add the module to a Native Shell host with:

```sh
nsh add mindcore-nshm
```

## Exported surface

- **`MindcoreClient`** — opened via `MindcoreClient.open(options: OpenClientOptions)` with `authorityRoot`, `tenant`, `principalId`, optional `journalDir`, optional `adoptionRoute`, and optional `mode` (`OpenModeKind`: `"read_write" | "read_only" | "auto"`).
  - Effective access inspection and promotion: `accessMode()` returning `AccessModeKind` (`"read_write" | "shared_sqlite" | "read_only"`), and `tryPromoteWriter()`.
  - Lifecycle: `createMind`, `listMinds`, `getMind`, `openMind`, and `openMindAs(mindId, principalId)` for a cell principal's granted handle.
  - Typed error parsing: `MindcoreClient.parseRefusal(error)` returning `MindcoreRefusal | null` preserving `code` and `details`.
- **`MindHandle`** — typed reads (including single and paged Knowledge, `cognitionRead`, `recall`, `recordsList`, and `recallContext` with optional `knowledgeReserve`), keyed writes returning provenance-backed receipts, grant helpers, and `deliberate` when the `deliberation` feature is enabled.

## Cargo features

- `default = []` — persistence-only closure: depends on `mindcore-runtime` with `default-features = false, features = ["spoke"]`, linking neither `deliberation` nor serving transport.
- `deliberation` — forwards `mindcore-runtime/deliberation`, exports `handle.deliberate` and its DTOs, and enables the Rust-only `MindcoreClient::set_providers` seam.

## Documentation

- [The Native Shell form](https://github.com/42ch-dev/mindcore/blob/main/docs/serving.md#the-native-shell-form)
- [Native Shell module specification](https://github.com/42ch-dev/mindcore/blob/main/.agents/specs/architecture/native-shell-module.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [License (Apache-2.0)](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
