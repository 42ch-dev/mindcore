# mindcore-embed-nshm

`mindcore-embed-nshm` provides the typed Native Shell module registered as `"mindcore-embed"`. It runs inside Native Shell and TypeScript hosts and calls `mindcore-embed` in process, with no daemon, socket, or extra transport. It defines no Cargo features.

## Integration

Add the module to a Native Shell host with this command:

```sh
nsh add mindcore-embed-nshm
```

## Example

TSX imports the functions from `"mindcore-embed"` and the client from `"mindcore"`. Probe the endpoint before calling `attach` so `attach` has a cached canonical identity to install.

```tsx
import { MindcoreClient } from "mindcore";
import { attach, discoverLocal, embed, probe } from "mindcore-embed";

const config = {
  enabled: true,
  endpoint: "http://127.0.0.1:11434/v1/embeddings",
  model: "nomic-embed-text",
  preset: "ollama",
};

const client = await MindcoreClient.open({
  authorityRoot: "/var/lib/my-host/authority",
  tenant: "tenant_one",
  principalId: "caller_one",
});

// probe learns and caches the canonical identity off the engine thread.
const ready = await probe(config);
// attach runs before openMind() and uses the cached identity; otherwise retrieval stays lexical.
attach(client, config);

const mind = await client.createMind({ displayName: "First" });
const handle = await client.openMind(mind.id);

// embed returns a FrameVectorQueryView { vector, identity } or null on failure or when disabled.
const query = await embed(config, "release policy");
if (ready && query) {
  // Pass the result straight to search's third argument.
  const hits = await handle.search("release policy", 10, query);
  console.log(query.identity.providerId, hits.length);
}
// attach installed the host embedder for handles opened after it, so reindexVectors can
// build vector caches and search without a vector uses that embedder.
const backfill = await handle.reindexVectors();
console.log(backfill.knowledgeEntries);

// discoverLocal probes loopback Ollama and LM Studio servers only.
const localServers = await discoverLocal();
console.log(localServers.map((server) => server.models));

await client.close();
```

## Exported API

The module exports four flat functions:

- `probe(config)` embeds a fixed probe text and returns `true` for a valid vector, caching the canonical serving identity for later `attach` calls; any failure returns `false`. It probes even while `enabled` is `false`.
- `attach(client, config)` installs the optional embedder on a `MindcoreClient` before `openMind()` runs and is synchronous. It performs no network I/O on the engine thread. It installs an embedder only when `enabled` is `true`, the config is valid, and a canonical serving identity is already cached; otherwise it clears the embedder so retrieval stays lexical. Handles opened after `attach` use that embedder for `search(query, limit)` without an explicit `vector` and for `reindexVectors()` on `"mindcore"` `MindHandle` instances (`reindexVectors()` requires a writable SQLite access mode).
- `embed(config, text)` embeds `text` and returns a `FrameVectorQueryView`, or `null` when semantic retrieval is disabled or the call fails. It caches a newly learned canonical serving identity. The returned view has the same `{ vector, identity }` shape as `search`'s `FrameVectorQuery` parameter on `MindHandle` from `"mindcore"`, so you can pass it directly as `handle.search(query, limit, view)`. That explicit vector ranks through the kernel's vector search under its exact identity without calling the host embedder.
- `discoverLocal()` returns `DiscoveredLocalView[]` from explicit loopback-only discovery of Ollama and LM Studio. It probes up to a bounded number of listed models per server within an overall deadline and returns only the models a probe validated. It never probes a non-loopback host.

`probe`, `embed`, and `discoverLocal` run their network calls off the engine thread. Every network, HTTP, parse, timeout, and vector-shape failure degrades to `null`, `false`, or a cleared embedder.

### `EmbedderConfig`

`EmbedderConfig` requires `enabled`, `endpoint`, and `model`, and accepts three optional fields:

- `preset` selects a provider preset id (`openai`, `ollama`, `lm-studio`, `siliconflow`, `voyage`, or `openai-compat`) and defaults to `openai-compat`.
- `providerId` overrides the provider id derived from `preset`.
- `apiKey` is an explicit Bearer token sent only when configured. It is never logged and is redacted from `Debug`.

### Views

- `FrameEmbeddingIdentityView` carries `providerId`, `modelId`, `modelVersion`, and `dim`.
- `FrameVectorQueryView` carries `vector` and `identity` (a `FrameEmbeddingIdentityView`).
- `DiscoveredLocalView` carries `preset`, `providerId`, `endpoint`, and `models` (the listed models the embeddings probe validated).

The crate bundles its checked API compatibility manifest under `nsh-api/`, maintained with `nsh compat record` and verified by `nsh compat check`.

## Source alignment

Use matching crates.io releases of the Mindcore family and SPOKE cohort for stable builds, or pin one Git revision when building unreleased changes. Do not mix registry and Git sources, or a host can load two copies of the same types.

## Documentation

- [The Native Shell form](https://github.com/42ch-dev/mindcore/blob/main/docs/quickstart.md#the-native-shell-form)
- [Native Shell module specification](https://github.com/42ch-dev/mindcore/blob/main/.agents/specs/architecture/native-shell-module.md)
- [SemVer and compatibility policy](https://github.com/42ch-dev/mindcore/blob/main/docs/semver.md)
- [Apache-2.0 license](https://github.com/42ch-dev/mindcore/blob/main/LICENSE)
