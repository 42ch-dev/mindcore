# mindcore-embed

`mindcore-embed` is the shared embedding adapter for Mindcore hosts. It builds a canonical [`EmbeddingIdentity`](https://docs.rs/mindcore-spi/latest/mindcore_spi/struct.EmbeddingIdentity.html) from provider, model, model version, and dimension, with no host application name. Two consumers configured with those same four values share one SQLite vector partition for a Mind.

## Cargo features

- `http` (default) provides `HttpEmbedder`, a blocking OpenAI-compatible client over `ureq` with rustls TLS. It validates endpoints and rejects non-HTTP schemes or embedded credentials, reads no ambient environment variables or proxies, and sends a Bearer token only when configured. The token is never logged and is redacted from `Debug`. Requests have connect and total timeouts and a response size bound. Batches split in order with their count preserved, and vectors must be finite, non-all-zero, and one consistent dimension.
- `local-discover` (default, implies `http`) provides `discover_local()`. Call it explicitly to probe Ollama and LM Studio on loopback (`127.0.0.1` and `localhost`) only. It never runs on its own or contacts a non-loopback host, prioritizes embedding-like model names, and caps model probes per server within one overall discovery deadline.
- `local-embedded` (off by default) provides the `LocalEmbedder` extension trait for in-process local embedders and adds no ML dependency to the default build.

## Canonical identity presets

`ProviderPreset` maps to the canonical provider ids `openai`, `ollama`, `lm-studio`, `siliconflow`, `voyage`, and `openai-compat` (the default). Use `identity_for` with a `ProviderPreset` or `identity_for_provider` with an explicit provider id override. Both trim inputs and reject empty values, control characters, and a zero dimension.

## Example

Add the crate to your host with `cargo add mindcore-embed`. To compose a CLI binary as below, also add `mindcore-cli` and `mindcore-runtime` to your host crate.

```rust
use std::sync::Arc;

use mindcore_cli::MindcoreCliBuilder;
use mindcore_embed::{
    DEFAULT_BATCH_SIZE, DEFAULT_LIMITS, HttpEmbedder, HttpEmbedderConfig, ProviderPreset,
    discover_local,
};
use mindcore_runtime::MindProviders;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Explicit opt-in loopback scan of Ollama and LM Studio.
    for server in discover_local() {
        println!("{}: {:?}", server.endpoint, server.models);
    }

    let mut config = HttpEmbedderConfig {
        endpoint: "http://127.0.0.1:11434/v1/embeddings".to_owned(),
        model: "nomic-embed-text".to_owned(),
        provider: ProviderPreset::Ollama,
        provider_id_override: None,
        model_version: String::new(), // Empty selects the default model version.
        dim: None, // No assumed dimension before the probe.
        api_key: None,
        limits: DEFAULT_LIMITS,
        batch_size: DEFAULT_BATCH_SIZE,
    };

    // Sends the fixed probe text and returns the canonical identity it learns.
    let probe_client = HttpEmbedder::new(config.clone())?;
    let learned = probe_client.probe()?;
    println!("provider={} dim={}", learned.provider_id, learned.dim);

    // Pin the learned dimension so the injected client carries that identity.
    config.dim = Some(learned.dim);
    let embedder = HttpEmbedder::new(config)?;

    let app = MindcoreCliBuilder::new()
        .providers(MindProviders {
            embedder: Some(Arc::new(embedder)),
            ..MindProviders::default()
        })
        .build();
    std::process::exit(app.run());
}
```

`MindcoreCliBuilder::embedder` is the shorthand when you inject only an `Embedder`. `HttpEmbedder` implements `mindcore_spi::Embedder`, and `Embedder::identity()` returns an `Option<&EmbeddingIdentity>` that is `Some` only when `HttpEmbedderConfig` sets `dim` and `None` otherwise. `probe()` returns the learned identity without storing it on the client, so the example passes `learned.dim` into the injected client's config. Set `dim` to the serving model's dimension for hybrid retrieval. Use `batch_size: 0` to select `DEFAULT_BATCH_SIZE`.

## Source alignment

Once this crate is published to crates.io, use matching published crates.io versions of the Mindcore family and SPOKE cohort. Until then, or when building unpublished changes, build the Mindcore family and SPOKE cohort from Git pinned to one Git revision. Do not mix registry and Git sources, or a host can load two copies of the same types.

## Documentation

- [Compose your own CLI and MCP binary](https://github.com/42ch-dev/mindcore/blob/main/docs/cli-mcp.md#compose-your-own-cli-and-mcp-binary)
- [The Native Shell form](https://github.com/42ch-dev/mindcore/blob/main/docs/quickstart.md#the-native-shell-form)
- [mindcore-embed-nshm README](https://github.com/42ch-dev/mindcore/blob/main/crates/mindcore-embed-nshm/README.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
