# mindcore-embed-nshm

`mindcore-embed-nshm` is an entry-point crate providing the typed Native Shell module registered under the `"mindcore-embed"` specifier. It targets in-process Native Shell and TypeScript hosts and calls `mindcore-embed` in-process with no daemon, socket, or extra network transport.

## Integration

Add the module to a Native Shell host with this command:

```sh
nsh add mindcore-embed-nshm
```

## Exported API

The module exports four flat functions: `attach`, `embed`, `probe`, and `discoverLocal`.

- `attach(client, config)` installs the optional embedder on a `MindcoreClient` before `openMind()` runs. It is synchronous and never performs network I/O on the engine thread. It installs an embedder only when `enabled` is true, the configuration is valid, and a cached canonical serving identity is available; otherwise it clears the embedder so retrieval stays lexical.
- `embed(config, text)` embeds `text` and answers `FrameVectorQueryView` with `vector` and `identity` (`providerId`, `modelId`, `modelVersion`, `dim`), or `null` on any failure or when semantic retrieval is disabled. It runs off the engine thread and caches the learned canonical serving identity.
- `probe(config)` sends the fixed probe text, answers `true` on a valid vector, and caches the learned canonical serving identity; any failure answers `false`. It runs off the engine thread and still probes while semantic retrieval is disabled.
- `discoverLocal()` returns `DiscoveredLocalView[]` from explicit loopback-only Ollama and LM Studio discovery. Up to a bounded number of listed models are probed within an overall deadline, and only the models the embeddings probe validates are returned. It runs off the engine thread and never probes a non-loopback host.

Every network, HTTP, parse, timeout, and shape failure degrades to `null`, `false`, or a cleared embedder.

### `EmbedderConfig`

`EmbedderConfig` keeps the `{ enabled, endpoint, model }` shape and adds optional fields:

- `preset` selects a canonical provider preset id (`openai`, `ollama`, `lm-studio`, `siliconflow`, `voyage`, `openai-compat`); absent defaults to `openai-compat`.
- `providerId` is an explicit provider id override that takes precedence over the preset.
- `apiKey` is an explicit Bearer token sent only when configured, never logged, and redacted from `Debug`.

### Views

- `FrameEmbeddingIdentityView` carries `providerId`, `modelId`, `modelVersion`, and `dim`.
- `FrameVectorQueryView` carries `vector` and `identity`.
- `DiscoveredLocalView` carries `preset`, `providerId`, `endpoint`, and `models` (the listed models the embeddings probe validated).

The crate bundles its checked API compatibility manifest under `nsh-api/` (maintained with `nsh compat record` and verified by `nsh compat check`).

## Documentation

- [The Native Shell form](https://github.com/42ch-dev/mindcore/blob/main/docs/quickstart.md#the-native-shell-form)
- [Native Shell module specification](https://github.com/42ch-dev/mindcore/blob/main/.agents/specs/architecture/native-shell-module.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
