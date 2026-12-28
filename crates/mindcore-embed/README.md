# mindcore-embed

`mindcore-embed` is the shared embedding adapter crate for Mindcore runtime consumers. It provides a canonical [`EmbeddingIdentity`](https://docs.rs/mindcore-spi/latest/mindcore_spi/struct.EmbeddingIdentity.html) and layered embedding clients behind Cargo features, with no host application name in any identity.

Two consumers that configure the same provider, model, model version and dimension derive the same canonical identity and therefore share one SQLite vector partition for a Mind.

## Layers and Cargo features

- `http` (default, Layer 1) exposes `HttpEmbedder`: a blocking OpenAI-compatible embeddings client over `ureq` + rustls that validates endpoints strictly, reads no ambient environment variable or proxy, sends an explicit Bearer API key only when one is configured and never logs it, bounds connect/total timeouts and response size, splits batches while preserving order and count, and validates finite, non-all-zero vectors of one dimension.
- `local-discover` (default, Layer 2) exposes `discover_local()`: an explicit opt-in probe of loopback `127.0.0.1` and `localhost` Ollama and LM Studio servers only. It never runs implicitly and never probes a non-loopback host, and prioritizes embedding-like model names before capping model probes per server within an overall discovery deadline.
- `local-embedded` (non-default, Layer 3) exposes the `LocalEmbedder` extension seam for in-process local embedders without adding a heavy dependency to the default build.

## Canonical identity presets

`ProviderPreset` maps to the canonical provider ids `openai`, `ollama`, `lm-studio`, `siliconflow`, `voyage` and `openai-compat`. Use `identity_for` with a preset or `identity_for_provider` with an explicit trimmed provider id override.

## Documentation

- [The Native Shell form](https://github.com/42ch-dev/mindcore/blob/main/docs/quickstart.md#the-native-shell-form)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
