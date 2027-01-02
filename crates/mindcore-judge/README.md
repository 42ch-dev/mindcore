# mindcore-judge

`mindcore-judge` is the optional outer HTTP adapter crate implementing [`mindcore_spi::Judge`](https://docs.rs/mindcore-spi/latest/mindcore_spi/trait.Judge.html) for System One (`POST /v1/systemone`) compatible decision endpoints.

It sits outside the zero-network core crates: `mindcore-base`, `mindcore-spi`, `mindcore-sqlite`, `mindcore-runtime`, `mindcore-nshm`, and default `mindcore-cli` never depend on it.

## Cargo features

- `http` (default): enables `SystemOneHttpJudge`, a blocking client over `ureq` with rustls TLS that runs off the async executor thread.
- `--no-default-features`: keeps `SystemOneHttpConfig`, `Limits`, `RetryPolicy`, `HttpJudgeError`, and basic validation available with zero HTTP/TLS dependencies.

## Safety and wire contract

- Redacts `api_key` in `Debug` output on both `SystemOneHttpConfig` and `SystemOneHttpJudge`.
- Reads no ambient environment variables or proxies, follows no redirects, and sends `Authorization: Bearer` only when `api_key` is explicitly configured.
- Defaults to `DEFAULT_ENDPOINT` (`https://api.typesafe.ai/v1/systemone`) and enforces bounded connect/total timeouts and request/response byte caps.
- Rejects conflicting model selections across endpoint `?model=`, `default_model`, and `request.model`.
- Performs bounded retries on `429`, `529`, and transient network failures (honoring integer `Retry-After` headers clamped to `max_backoff`); never retries `400`, `401`, `403`, `422`, malformed responses, or invalid outputs.
- Sends `TypeSafe-Danger-Zone-Images: true` and `TypeSafe-Danger-Zone-Long-Context: true` only when explicitly enabled.
- Strictly validates every 2xx response via `mindcore_spi::validate_judge_response` and never coerces errors to `"no"` or `drop`.

## Example

```rust,no_run
use std::sync::Arc;

use mindcore_judge::{SystemOneHttpConfig, SystemOneHttpJudge};
use mindcore_runtime::MindProviders;

let judge = Arc::new(SystemOneHttpJudge::new(SystemOneHttpConfig {
    default_model: Some("jev-1.16.0".to_owned()),
    api_key: std::env::var("TYPESAFE_API_KEY").ok(),
    ..SystemOneHttpConfig::default()
})?);

let providers = MindProviders::default().with_judge(judge);
```

## Documentation

- [Judge capability specification](https://github.com/42ch-dev/mindcore/blob/main/.agents/specs/architecture/judge-capability.md)
- [Core concepts](https://github.com/42ch-dev/mindcore/blob/main/docs/concepts.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
