# ADR: Falsified in-process local embeddings and retained the Layer 3 `local-embedded` extension seam

Status: implemented — the bounded Layer 3 falsification spike killed every in-process local embedding candidate, so Layer 3 ships as a dependency-free `LocalEmbedder` seam
Date: 2026-12-29

## Problem

Mindcore's layered embedding design reserves a non-default Layer 3 (`local-embedded`) for an in-process local embedder that needs no external service. Before committing the workspace to any native ML stack, the project needed measured evidence on four hard kill criteria: cross-platform builds (Linux, macOS, Windows), a single self-contained macOS Native Shell binary link, an artifact size delta within 50 MB, and retrieval quality on a mixed Chinese-English benchmark where the lexical BM25 baseline misses 35% at top-1 and top-3 (target under 15%).

Without this decision, a heavy native ML dependency could enter the workspace lockfile and default CI graph on unmeasured quality and size assumptions, and the Layer 3 contract would be left untested.

## Decision

Layer 3 stays a dependency-free extension seam. `crates/mindcore-embed` exposes the `LocalEmbedder` marker trait behind the non-default `local-embedded` feature, and no ML runtime, tokenizer, model hub or ONNX/CoreML/NaturalLanguage binding enters `Cargo.lock` or the default workspace build. Any future in-process embedder implements `LocalEmbedder` outside the default graph.

The spike's measured evidence is the basis:

- **macOS `NLContextualEmbedding` (NaturalLanguage):** macOS-only API with no Linux or Windows equivalent; best top-1 and top-3 miss was 35% on the mixed benchmark (all cross-lingual cases missed top-1; the Hans and Latn spaces are not cross-lingually aligned). Failed cross-platform readiness and retrieval quality.
- **`fastembed` on ONNX Runtime with `bge-small-zh-v1.5` q8:** 46.9 MB stripped and 56 MB unstripped including model files (unstripped and fp32 exceed 50 MB); 35% top-1 miss and 25% best top-3 miss with the BGE query instruction. Failed retrieval quality; borderline size pass only when stripped.
- **`candle` with `bge-small-zh-v1.5` fp32 safetensors:** 99.5 MB binary plus weights (over the 50 MB cap); 35% top-1 and top-3 miss. Failed size and retrieval quality.
- **`multilingual-e5-small` qint8 on ONNX Runtime (size/quality contrast):** 157.9 MB total (over 50 MB by roughly three times); top-3 miss 10% passed but top-1 miss stayed 35%. Shows the quality bar is only reachable well past the artifact budget.
- **Unmeasured gaps retained:** Linux builds were not measured because only macOS and Windows Rust targets were installed on the spike host, and full Native Shell app packaging was not measured; link compatibility was only inspected at the single Mach-O level. Any future reconsideration must measure both.

## Alternatives considered

- **Add `fastembed`/ONNX Runtime to the workspace with the Layer 3 feature default-off.** Rejected: best quality was still 25-35% miss, the artifact only fit when stripped, and build-time native binary download or a large committed runtime would complicate every build.
- **Use macOS `NLContextualEmbedding` behind `#[cfg(target_os = "macos")]`.** Rejected: it provides no cross-platform local-embedded capability, depends on OS-managed assets that may be OTA-downloaded, and missed retrieval quality at 35%.
- **Use `candle` pure Rust with safetensors weights.** Rejected: exceeds the artifact budget at 99.5 MB and misses retrieval quality at 35%.
- **Raise the artifact cap to accommodate a multilingual model such as `multilingual-e5-small`.** Rejected: roughly triples the size budget while top-1 miss stays at 35%; the criterion conflict is not resolved by size alone.
- **Ship a placeholder local embedder inside the default build.** Rejected: a stub would misrepresent capability and pull native dependencies into the default graph; a feature-gated trait seam keeps the contract honest.

## Consequences

- The workspace `Cargo.lock`, default CI and the six core crates stay free of ML runtimes, model weights and native inference binaries; the core crates remain network-free outside the shared embedder crate.
- Consumers can still plug an in-process embedder in by enabling `local-embedded` and implementing `LocalEmbedder`, without changing `mindcore-embed`'s default dependency closure.
- Re-evaluating Layer 3 later requires new measured evidence against the four kill criteria (including Linux builds and full Native Shell packaging), or an explicit owner decision to raise the artifact budget or ship models outside the app bundle.
- The falsification notes under `.mstar/notes/` remain the working record; this ADR is the tracked decision authority for the seam.
