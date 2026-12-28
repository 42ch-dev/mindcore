# mindcore

[![CI](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml/badge.svg)](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust: stable](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![crates.io](https://img.shields.io/crates/v/mindcore-base.svg)](https://crates.io/crates/mindcore-base)

**Mindcore 把一个 Mind 的记忆、知识与认知保存在同一个嵌入式存储中，并通过普通调用读写。**

Mindcore 是一个供需要 Mind 的应用使用的 Rust 库。它将 agent **听到**的内容、**采纳**为自身知识的内容，以及当前**判定**为真的内容分别保存在各自独立的记录中。连接这些记录的 provenance 在每次修订后仍然保留。

[English](README.md) | **简体中文**

## 什么是 Mind

一个 Mind 就是一个记忆空间，它的 ID 就是空间 ID。`mindcore-sqlite` 只维护一份 registry，Mind 没有第二个身份，因此 registry 行、空间和 cognition carrier 不会互相矛盾。`mindcore_runtime::minds` 提供进程内入口。`create` 在一个事务里写入空间、cognition carrier、registry 行和 owner 的默认授权，被拒绝时不留下任何行。`list` 和 `get` 按调用方当前有效的授权读取 registry。

| 记录 | 形态 | 回答的问题 |
| --- | --- | --- |
| Memory | 经 review 后成为 retained record 的 candidate | agent 听到或观察到了什么？ |
| Knowledge | 带修订号的 scoped `KnowledgeEntry` | agent 为自己采纳了什么，来自哪里？ |
| Cognition | 追加式 carrier 记录推导出的 `MindState` | agent 当前判定什么为真，依据是什么？ |

`mindcore-base` 定义这些记录类型及其不变量，不做 I/O。`mindcore-sqlite` 是唯一持久化这些记录的实现。读取一条 memory 不会让它变成个人信念。共享源发生变化不会悄悄改变已采纳的条目。只有显式更新 carrier 才会改变当前判断。

`mindcore_runtime::Mind` 是单个 Mind 的句柄。`open` 只做一次 registry 读取，之后每个操作都在各自的事务中重新读取实时状态。句柄不缓存授权，也不授予授权。`capture`、`recall` 和 `review` 调用 memory adapter，生命周期操作各自向 memory adapter 发送一个请求。`knowledge_get`、`knowledge_put` 和 `knowledge_list` 调用 scoped store。`cognition_read` 和 `deliberate` 读取当前判断并执行工作流。记录模型见[概念说明](docs/concepts.md)，具体调用步骤见[单个 Mind 进程内快速开始](docs/quickstart.md)。

经过认证的 `assemble_mind_frame` 在单个 `MindFrame` 上返回统一的三层视图：`m1`/`m1_proc` 硬规则、`cognition`（已注册 carrier 推导出的 `MindState`，没有当前判断时缺省）、`fact_knowledge`（已准入的非 carrier、非 spec 的 `fact` 条目，在 `m2` 之后共享请求剩余预算），以及报告词法检索与混合检索通道状态的 `completeness_flags.retrieval_readiness`。放不下的软层条目会列入 `completeness_flags.truncated` 而不会被截断，空的可选字段在线上格式中省略，因此旧的序列化帧保持字节级一致。这些层都在实时 `knowledge_read` 授权下读取。另一方面，`recall_context` 在所有路径上都把已注册的 cognition carrier（`minds.carrier_entry_id`）排除在 Knowledge 槽之外，因此 carrier 的字节绝不进入 `KnowledgeSlot.entries` 或 `tokens_used`。快照摘要仍然折叠全部已准入的存活非 document 行（包括 carrier），因此 cursor 与 `REVISION_CONFLICT` 校验保持精确；carrier 仍可通过 `knowledge_get(carrier_entry_id)` 与 `cognition_read` 读取（见 [facade 规范](.agents/specs/architecture/facade.md)）。

内核原生的历史 API `knowledge_list_retired` 与 `knowledge_history_chain` 在单个回滚的只读事务中按实时 `knowledge_read` 授权读取，因此可在 `ReadOnly` 与 `SharedSqlite` 模式下使用。`knowledge_list_retired(limit, cursor)` 按 `entry_id` 顺序分页返回已退役（被取代或已撤回）的非 document 行（每页 `1..=512` 行，不透明 `kr1.` cursor）；`knowledge_history_chain(entry_id)` 沿前驱与后继谱系遍历，返回保留的修订检查点以及 `cycle`/`truncated` 标志。这些进程内读取并不扩展 SPOKE 线上的 `HistoryPort`：后者仍然拒绝已取代或已撤回的条目，也不提供已退役列表。capture 的 provenance 通过 `extensions.mindcore.provenance_kind` 带上类型：`document_span`（默认）锚定文件字节区间，而 `conversation_ref`（`conversation_id`/`turn_id`/`message_id`）与 `manual_note`（`author_id`/`note`）只记录归属信息，不带字节区间。frame 校验只把 `document_span` 当作文件锚点验证；非 document 锚点属于归属证明（见 [mind model 规范](.agents/specs/architecture/mind-model.md)）。

当安装了 `MindProviders.embedder` 且其 `identity()` 返回可用身份时，`Mind::search(query, limit)` 对准入的文档执行词法加向量的混合检索：它在任何事务之外嵌入查询文本，并校验向量形状与维度。未安装 embedder、`identity()` 为空，或 embedder 返回 `EmbeddingsUnavailable` 时，则原样回退为词法检索。`Mind::search_with_vector(query, vector, limit)` 直接对调用方提供的 `mindcore_spi::VectorQuery` 与词法一起做混合排序，不调用宿主 embedder。两条路径都先准入候选集，并在实时授权下重新校验每个命中项。

## 四种接入方式

四种接入方式都通向同一个内核，因此遵守同一条授权规则。读取任何目标前，Mindcore 会先按实时授权准入 `(principal, Mind)`。跨进程契约是 SPOKE Connect，不包含 HTTP API。

| 形态 | 适用对象 | 由谁承载 | 当前状态 |
| --- | --- | --- | --- |
| 进程内 Rust | 把库链接进自身进程的 Rust 宿主 | `mindcore-runtime`（`minds::{create, list, get}` 与 `Mind` 句柄） | 已发布到 crates.io 的公开 crate（[SemVer 策略](docs/semver.md)）。由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析，已发布身份记录在 [release tag](https://github.com/42ch-dev/mindcore/tags) 中。 |
| SPOKE 对端 | 任意 SPOKE Connect peer | 通过 Unix socket 监听的 `mindcore-daemon`，或自行组装 `MindcoreServe` 的宿主 | 已在本仓库构建，设 `publish = false`。 |
| 进程内 TSX | 引擎链接 nshm 的 Native Shell 或 TypeScript 宿主。这是唯一的进程内 TypeScript 宿主形态。 | `crates/mindcore-nshm`，唯一的带类型 `"mindcore"` 模块（`MindcoreClient`、`MindHandle`、`MindcoreRefusal`） | 公开 crate（[SemVer 策略](docs/semver.md)）。提供带类型的生命周期调用（`createMind`、`listMinds`、`getMind`、`openMind`、`openMindAs`）、带类型的读取（单条与分页 Knowledge、通过 `listRetiredKnowledge` 读取已退役 Knowledge、通过 `knowledgeHistory` 读取取代链、cognition、Memory recall 与 record、candidate、带 `cognition`、`facts` 与 `completenessFlags.retrievalReadiness` 的 `assembleMindFrame`，以及 context pack）、带 key 并返回 receipt 与结构化拒绝的写入（包括 `updateRecord` 与 `deleteRecord`），以及 opt-in `deliberation` feature 下的 `deliberate`。Rust 宿主还可以通过 `MindcoreClient::set_embedder` 安装 `Embedder`。 |
| CLI 与 stdio MCP | macOS、Linux、Windows 上的编码 agent、shell 与 MCP 客户端 | `crates/mindcore-cli`（`mindcore` 可执行文件），无常驻 daemon、Unix socket、TCP 端口或 Node 运行时 | 公开 crate（[SemVer 策略](docs/semver.md)）。以库优先的 crate（`MindcoreCliBuilder` / `MindcoreApp`）加 `mindcore` 可执行文件形态提供：CLI 子命令、`mindcore mcp` stdio JSON-RPC 2.0 服务，以及如实声明能力（truthful capability advertisement）的内嵌 `mindcore --skill` 文本（[使用 CLI 与 stdio MCP 服务](docs/cli-mcp.md)）。 |

Native Shell nshm 在自身进程内调用 facade，不连接另一个进程。TSX 只导入 `"mindcore"`。连接 daemon 的 TypeScript 宿主走的是 SPOKE 对端形态，不是 Native Shell 形态。四种接入方式都通过 `mindcore-sqlite` 读写同一个 SQLite 存储。

## crate 一览

本仓库只包含一个内核。6 个公开 crate 通过 GitHub OIDC 的 Trusted Publishing 按依赖顺序发布到 crates.io，适用 [SemVer 策略](docs/semver.md)。其中 **3 个是面向用户的入口 crate**（`mindcore-runtime`、`mindcore-nshm` 和 `mindcore-cli`），另外 **3 个是内部基础 crate**（`mindcore-base`、`mindcore-spi` 和 `mindcore-sqlite`）。这 3 个基础 crate 一并发布，是因为 crates.io 要求公开依赖图中的传递依赖随入口 crate 一起发布；大多数宿主不需要直接依赖它们。`crates/` 下的 3 个私有 crate（以及 `apps/mind-viewer/ext/` 下归属应用的 Native Shell 模块 crate，同样设 `publish = false`）会被 `cargo publish` 拒绝。私有 crate 只从 checkout 构建，作为本仓库的交付工具、Viewer 扩展和内部测试 crate，不作为受支持的公开 API。版本权威归属机器配置：[`Cargo.toml`](Cargo.toml) 声明依赖范围，[`Cargo.lock`](Cargo.lock) 记录解析出的版本，[release tag](https://github.com/42ch-dev/mindcore/tags) 承载已发布身份，[`tooling/semver/check.mjs`](tooling/semver/check.mjs) 校验该策略。本页不重复这些信息。

宿主必须从同一个来源引入整组 mindcore crate：要么选用 crates.io 上匹配的已发布版本，要么在开发未发布或预发布改动时使用同一个 Git revision（`{ git = "https://github.com/42ch-dev/mindcore" }`）。不要逐个 crate 混用 registry 与 Git，否则宿主可能加载同一套类型的两份副本。

| crate | 可见性 | 定位 | 稳定性承诺 | 版本来源 |
| --- | --- | --- | --- | --- |
| [`mindcore-runtime`](crates/mindcore-runtime/README.md) | 公开 | 入口（Rust） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-nshm`](crates/mindcore-nshm/README.md) | 公开 | 入口（Native Shell 或 TypeScript） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-cli`](crates/mindcore-cli/README.md) | 公开 | 入口（CLI 与 stdio MCP） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析。构建 `mindcore` 可执行文件。 |
| [`mindcore-base`](crates/mindcore-base/README.md) | 公开 | 内部基础（传递依赖） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-spi`](crates/mindcore-spi/README.md) | 公开 | 内部基础（传递依赖） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-sqlite`](crates/mindcore-sqlite/README.md) | 公开 | 内部基础（传递依赖） | [SemVer 策略](docs/semver.md)。已发布的 migration 集合不可变。 | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| `mindcore-daemon` | 私有 | workspace 可执行文件 | 本 workspace 之外无承诺 | Git，`publish = false`。构建 `mindcore-daemon` 可执行文件。 |
| `mindcore-reference` | 私有 | workspace 工具 | 本 workspace 之外无承诺 | Git，`publish = false`。可选的宿主侧渲染与 probe。 |
| `mindcore-consumer-tests` | 私有 | workspace 测试 | 本 workspace 之外无承诺 | Git，`publish = false`。面向 `mindcore-runtime` 的外部消费者测试。 |

本仓库同时提供 `apps/mind-viewer`，这是一个基于 Native Shell 与 `mindcore-nshm` 构建的参考 living workbench：读取、搜索与预览三层 context，审查待审 Memory candidate，在内核提供的既往版本与已退役列表支持下纠正、取代或撤回 Knowledge，以及编辑、撤回或手动补充 Memory record 并披露 tombstone。可选的语义检索默认关闭，由私有 `viewer-embedder` 模块（`apps/mind-viewer/ext/viewer-embedder`，crate 包名 `mind-viewer-embedder`，`publish = false`）提供。`viewer-embedder` 是唯一允许声明 MindCore 依赖的应用 crate（仅限仓库内 `mindcore-spi` 与 `mindcore-nshm` 的 path 依赖），只向 TypeScript 导出 `attach`、`embed` 与 `probe`，且仅由 `src/state/embedder.ts` 导入。`attach` 不阻塞线程，只在学到可用的 serving identity 后才在 client 上安装 embedder；端点不可达或未配置时会如实回退到关键词/词法排序，而 6 个公开 crate 始终保持 100% 无网络。应用只请求 `{picker: true, clipboard: true}` 两项 capability：剪贴板仅在显式点击时只写使用，Native Shell manifest 不授予 network 能力。架构、consent 层级、UI 契约与边界见 [Mind Viewer 规范](.agents/specs/applications/mind-viewer.md)，此处不作复述。

### 增量 feature

knowledge、SPOKE 与 deliberation 三层作为 `mindcore-runtime` 的 Cargo feature 发布，不是独立的 crate。默认 feature 集合是 `default = ["spoke", "deliberation"]`，包含 `Mind` facade、SPOKE 协议适配器与由 reasoner 驱动的 settlement 路径，不链接任何 transport。宿主可通过 `default-features = false` 只选择需要的部分。

| 选择 | 编译内容 |
| --- | --- |
| `features = ["knowledge"]` | 只含文档语法、编译器与 bare-Git store。不含 SQLite，也不含 SPOKE 协议适配器。 |
| `features = ["spoke"]` | 在 `knowledge` 之上增加 `Mind` facade、SPOKE 协议适配器与进程内入口。不链接 transport。 |
| `features = ["deliberation"]` | 由 reasoner 驱动的 settlement 路径（`Mind::deliberate`）。会自动启用 `spoke`，并转发 `mindcore-spi/deliberation`。 |
| `features = ["serving"]` | Connect 服务 API。会自动启用 `deliberation`、`spoke` 与 `mindcore-sqlite/serving`，并加入带 remote adapter 的 `spoke-connect` 与 `tokio-completion`。 |

`tokio-completion` 是由宿主选择的 async executor 适配器，默认关闭。`test-gates` 是仅供 dev-dependency 启用的测试辅助项，不会进入宿主构建。`mindcore-sqlite` 同样提供 `serving`（加入 `spoke-connect`）与 `test-gates`。`mindcore-spi` 默认开启 `deliberation`，可通过 `default-features = false` 关闭。

```toml
[dependencies]
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore", default-features = false, features = ["serving"] }
```

`mindcore-nshm` 没有默认 feature。它以 `default-features = false, features = ["spoke"]` 依赖 `mindcore-runtime`，因此默认闭包只做持久化，不链接任何 transport。它的 `deliberation` feature 转发 `mindcore-runtime/deliberation`，并导出 `handle.deliberate`。

## 快速开始

```toml
[dependencies]
# 只依赖入口 crate `mindcore-runtime`；整组 mindcore crate 保持同一来源。
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore" }
```

这段配置启用 `mindcore-runtime` 的默认 feature，并重导出 Rust 宿主所需的存储、边界与 SPI 类型（与 [`crates/mindcore-consumer-tests/Cargo.toml`](crates/mindcore-consumer-tests/Cargo.toml) 一致）。需要更窄或 serving 构建的宿主，按[增量 feature](#增量-feature) 设置 `default-features = false`。通过 `append_cognition_record` 直接编辑原始 carrier（见[单个 Mind 进程内快速开始](docs/quickstart.md#6-write-the-carrier-and-read-the-judgment)第 6 步）还需要从同一来源引入 `mindcore-base`。

checkout 中的 [`Cargo.toml`](Cargo.toml) 与 [`Cargo.lock`](Cargo.lock) 决定完整可运行的示例及其解析后的依赖集合。`MindStore::open` 使用单线程 host services，facade 从不查找 async runtime。自带 executor 的宿主通过 `open_with_services` 提供 `HostServices`。`crates/mindcore-consumer-tests/tests/host_runtime.rs` 在裸 poll 循环上驱动默认 feature 的 store。

[单个 Mind 进程内快速开始](docs/quickstart.md)逐步演示创建 Mind、capture、review、recall、写入 carrier、读取推导出的 judgment，以及在宿主提供 reasoner 时执行 deliberate。对应的可运行程序是 `mind_facade`。`iteration_01` 示例断言完整的记录生命周期，包括采纳、怀疑、证据、共享变更、重新打开以及各种拒绝。

```sh
cargo run --locked -p mindcore-runtime --example mind_facade
cargo run --locked -p mindcore-sqlite --example iteration_01
```

记录模型、修订规则与 provenance 见[概念说明](docs/concepts.md)。

## 源文档导入与生产运行

同一个 handle 接纳一批源文档，并在其上记录生产运行。`import_documents` 让每个源文档通过 document gate，并返回提交所对应的固定 `(entry_id, version, commit, digest)`。`read_document` 返回该版本的精确字节。导入采用**只创建**语义。`correction_round` 改变请求身份，不改变版本栅栏。重放源文档必须重发原始的 `batch_id`、`correction_round` 与字节。改动其中任意一项，就必须使用尚未占用的 ID。

一次导入会返回四种状态之一：分别是**已提交**、**终态不完整**、**进行中或不确定**，以及**已提交但不可读**。只有最后一种状态需要修复，方式是用完全相同的原始身份与字节重放。该修复是尽力而为的。无论缺失的行是否写成功，重放都会返回同一份未变的已提交 receipt，因此继续之前必须先确认固定版本能够读回。`start_ingest` 从一份完全提交的 receipt 及其完整有序的结果列表初始化一次运行。内置的 `mindcore-source-memory-v1` methodology 在任何存储事务之外提取并审查每个 chunk。重新打开后，`resume_ingest` 继续同一次运行，且不会重复产生 Memory。终态不完整的导入无法初始化运行。

每种状态、运行 journal、持久化 report 与消费者测试细节见[单个 Mind 进程内快速开始](docs/quickstart.md)。

## 服务对端

`mindcore-daemon` 是 SPOKE 对端形态的参考宿主。它运行一个进程、一个 store 文件和一个 Unix socket，由每张表都拒绝未知键的 TOML 文件配置。它在打开 store 前先获取单实例锁，因此一个进程服务一个数据库文件。收到 `SIGTERM` 或 `SIGINT` 时，它会排空活跃 responder，不会直接丢弃。同一 store 上的第二个实例以退出码 2 结束。

```sh
cargo run --locked -p mindcore-daemon -- --config daemon.toml
```

`mindcore-daemon` 提供的能力来自 `mindcore-runtime`。`MindcoreServe` 把 workflow engine、路由后的 knowledge API、宿主的 memory service，以及可选的 history 与 adoption API 组装成 `MindcoreSurface`。对外声明的 `capabilities` 与 `tools` 由实际提供的能力推导，从不使用宿主传入的字符串。Connect 是通过[增量 feature](#增量-feature) 中的 `serving` 启用的 opt-in 能力，默认构建不链接任何 transport。自行提供 transport、身份、准入与 journal publisher 的嵌入式宿主会直接组装相同的 `MindcoreSurface`，无需 daemon。

宿主承担的义务、`ServeFaces` 的字段与对外提供的操作清单见[服务对端](docs/serving.md)。

## CLI、stdio MCP 与 agent skill

`mindcore-cli` 既是一个可组合的 Rust 库，也是为 macOS、Linux 与 Windows 构建独立 `mindcore` 可执行文件的 crate。它不需要常驻 daemon、Unix socket、TCP 端口或 Node 运行时。连接参数通过命令行参数或 `MINDCORE_*` 环境变量传入，不含任何凭据。默认情况下，`mindcore mcp` 只暴露最小权限工具与要求来源证明（provenance）的 `mind_capture`。管理员写操作需要显式传入 `--allow-admin-writes` 并通过实时 SQLite 授权校验。`mindcore --skill` 原样打印内嵌规范。

下游宿主通过 `MindcoreCliBuilder` 与 `MindcoreApp` 组装自己的可执行文件，可注入 `MindProviders`（`embedder`、`reasoner`、`policy_hook`、`lens`）、可选的 `IngestProviders`、`AdoptionRoute` 与 `HostServices`、自定义 server 标识、skill 附录以及 `CustomTool` 处理器。能力声明遵循 `advertise-only-what-is-installed`：默认二进制不注入任何 provider，绝不在 `--help`、`--skill` 或 MCP `tools/list` 中声明 `absorb` 或 `deliberate`。注入 `Reasoner` 会解锁 `absorb`/`mind_absorb`；在启用 opt-in `deliberation` Cargo feature（`default = []`）的构建中注入 `Reasoner` 还会解锁 `deliberate`/`mind_deliberate`，并且 `--skill` 只追加已安装能力对应的章节。未安装 `Reasoner` 时，`absorb` 返回 `CAPABILITY_UNAVAILABLE`；`deliberate` 在编译启用该 feature 时返回 `CAPABILITY_UNAVAILABLE`，未编译该 feature 时则是无法识别的子命令。所有 `mindcore-cli` 构建都保持无网络——不含 HTTP client，也不含 Tokio，即使启用 `deliberation` 也是如此。由 reasoner 驱动的 settlement 通过 `--journal-dir` / `MINDCORE_JOURNAL_DIR` 发布。注入 `Embedder` 会让 `recall-context` 对 memory 做混合排序，把 `frame` 的检索文本嵌入查询向量通道，并让 `search` 走混合检索（无 embedder 时为词法检索）。

CLI 与 MCP 服务还提供已退役/历史读取（`knowledge retired` / `knowledge history`，`mind_knowledge_retired` / `mind_knowledge_history`）、管理员 record 变更（`memory update` / `memory delete` 与 `mind_memory_update` / `mind_memory_delete`，在未配置 `--journal-dir` 时可在 `shared_sqlite` 下以纯 SQLite 方式执行）、带类型的 capture provenance（`--source-kind document_span|conversation_ref|manual_note`），以及管理员源文档写入（`source write` / `mind_source_write`）。

```sh
cargo build --locked --release -p mindcore-cli
mindcore --skill
mindcore status --json
mindcore mcp
```

完整命令行参数、退出码、子命令、库组合方式与 MCP 配置见[使用 CLI 与 stdio MCP 服务](docs/cli-mcp.md)与 [Mindcore CLI 规范](.agents/specs/applications/mindcore-cli.md)。内嵌源文件见 [`crates/mindcore-cli/SKILL.md`](crates/mindcore-cli/SKILL.md)，仓库内的轻量 skill 入口见 [`.agents/skills/mindcore/SKILL.md`](.agents/skills/mindcore/SKILL.md)。

## 存储与保证

- **多进程独占写者、无限读者与并发 SQLite 写入（Route B + Route A-lite）。** `mindcore-sqlite` 通过 `MindStore::open` 与 `OpenMode::{ReadWrite, ReadOnly, Auto}` 在一条连接和一套只追加的内嵌 migration 集合上打开 SQLite 文件，并启用 WAL、外键与 busy timeout。单个进程内，统一的 `OwnerRegistry` 同时覆盖 `MindStore` 与 `TenantDb`，`MindStore::from_tenant` 复用既有 tenant 连接。`ReadWrite` 只与另一个存活的 `ReadWrite` 声明冲突：第二个独立的 `ReadWrite` 打开会返回 `StoreError::AlreadyOpen` 且不触碰文件，而 `ReadOnly` 可以与存活的 `ReadWrite` 持有者（以及其他读者）安全共存。worker 托管的收尾流程会在 SQLite 连接关闭后才释放 OS 锁与 owner 声明。跨进程时，Route B 保持单个独占 `ReadWrite` 写者（持有非阻塞伴随 OS 锁 `<store-dir>/.<db-file-name>.writer.lock`，绝不对 `.sqlite3` 文件本身执行 `flock`），并允许无限个以 `PRAGMA query_only = ON` 打开的 `ReadOnly` 读者（bare-Git 知识库通过 `ReadOnlyStore::open_read_only` 以零 Git 写入方式读取）。`ReadOnly` 打开不获取写者锁，设置 `create_if_missing(false)`，不创建数据库文件，不运行任何 migration，也不改变 journal 模式；不过，为了在 macOS 上与存活的 WAL 读者协同，它刻意避免使用 `SQLITE_OPEN_READONLY`，因此在存活的 WAL 数据库上，可重建的 `-shm` 协调 sidecar 可能会被创建或更新，而主数据库文件不会被读者写入。Route A-lite 将 `OpenMode::Auto`（Native Shell `mode: "auto"`）扩展为先尝试 `ReadWrite`，并在遇到进程内冲突的 `ReadWrite` 持有者（`StoreError::AlreadyOpen`）或跨进程持有伴随写者锁的写者（`StoreError::WriterLocked`）时回退到 `AccessMode::SharedSqlite`。单事务纯 SQLite 写入（`capture`、`ensure_subject`、`fence_subject`、`issue_grant` 与 `revoke_grant`）以及不挂 journal 的 `review`、`review_with_receipt` 与 `dismiss_candidate`（通过 `Mind::ensure_review_writable()`，仍受实时 `review` 授权约束）通过 `BEGIN IMMEDIATE`、WAL 与 `busy_timeout` 在跨进程间安全串行化。挂接 `journal_dir` 的两阶段 projection `review`、`knowledge_supersede`、`knowledge_revoke`、非 SQLite、bare-Git 与多步写入仍保持 `ReadWrite` 独占并快速失败返回可重试的 `READ_ONLY_SECONDARY`。次级句柄（`ReadOnly` 或 `SharedSqlite`）在写者退出后可通过 `try_promote_writer()` 和 `tryPromoteWriter()` 原地升级为写者。`.mindcore-open.lock` 继续串行化初始化与 migration 窗口。符号链接与硬链接（`nlink() > 1`）文件会被拒绝，不会跟随或以两个名字打开。详见[存储兼容性](docs/storage-compatibility.md)、[多进程单写者 ADR](.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md)、[并发 SQLite Route A-lite ADR](.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md)与[纯 SQLite review ADR](.agents/adr/implemented/architecture/2026-12-26-shared-sqlite-pure-review.md)。
- **不绑定 publisher 的纯 SQLite `update_record` 与 `delete_record`（Option 2a）。** 在未绑定 journal publisher（未设置 `journal_dir`）的 `Mind` 句柄上，`update_record` 与 `delete_record` 通过 `ensure_sqlite_writable()` 门控，在同一个 `BEGIN IMMEDIATE` 事务内原子地完成新变更的 settlement（`PublishMode::PureSqliteFresh`），在 `ReadWrite` 与 `SharedSqlite` 下均允许执行，在 `ReadOnly` 下返回可重试的 `READ_ONLY_SECONDARY` 拒绝。两者都强制校验实时 `records_write` 授权、`expected_revision` compare-and-swap 与幂等 key 的 receipt 重放；`delete_record` 保留 tombstone 语义（清空内容、保留 tombstone，并在同一事务中删除向量），不存在第二次 settlement 事务，也不产生 `OUTCOME_UNCERTAIN` 窗口。绑定 publisher 时，两者仍保持绑定 publisher、仅限 `ReadWrite` 的提交流程。`create_record`、`promote_record` 与多步 `ingest` 仍然要求绑定 publisher 与 `ReadWrite`。不要在同一批记录上混用无 publisher 与绑定 `journal_dir` 的变更：纯 SQLite 变更不会写出 `records/<id>.md` projection 文件。见 [Option 2a 记录变更 ADR](.agents/adr/implemented/feature/2026-12-27-option2a-record-mutation.md)。
- **带回执的幂等写入。** 带 key 的写操作（`capture`、`review`、`absorb`、`adopt`、`knowledge_put`、`knowledge_put_carrier`、`knowledge_supersede`、`knowledge_revoke` 与 `write_document`）要求调用方传入 `1..=128` 字节且不含控制字符的 key，并返回确认完成后的 receipt。同一 key 携带同一请求时，会重放已记录的结果与 receipt（`replayed: true`），不重复执行。同一 key 携带另一请求时，返回 `IDEMPOTENCY_CONFLICT`。receipt 只在句柄自身的 principal 与 Mind 下解析，并先重新读取实时授权。结果不确定时保持 `OUTCOME_UNCERTAIN`，并由同一 key 解决。`ensure_subject` 不带 key，本身幂等。`freeze` 与 `unfreeze` 是 SPOKE 空间状态 DTO，需要 `idempotency_key`，不在 facade 的 `WriteReceipt` 封装集合内。
- **条件修订。** `expected_base_revision` 使每次 knowledge 更新都成为 compare-and-swap 操作。被拒绝的更新不会改动该行。
- **可解析的 provenance。** 被采纳的副本锚定到来源的 scope、entry 与 revision。它沿来源的 retirement chain 解析，因此指向存活的目标条目，而不是已退役的中间条目。
- **不可变的 migration。** 已发布的 migration 文件永不修改，lock 文件记录其 sha256。新 schema 以追加文件形式提供。已应用集合是内嵌集合前缀的数据库可以重新打开并应用追加文件。对于更新、分叉、无法识别或未完成的 schema，Mindcore 会按类型拒绝，主数据库与仍待检查点的 `-wal` 字节保持不变，绝不重建或转换数据库。降级不是恢复手段。

`open` 接受与拒绝的数据库状态见[存储兼容性](docs/storage-compatibility.md)，版本策略见 [SemVer 与存储兼容性策略](docs/semver.md)。

## 状态与边界

- **只到 Mind 层。** facade 与 `MindcoreSurface` 只暴露 Mind 层操作。其下的 space 层能力属于未暴露的高级 API，尚未按 Mind 提供的操作也不会被组合。
- **没有 HTTP API。** 本仓库不含任何 HTTP listener、route 或 request type。跨进程契约是 SPOKE Connect。
- **尚无数据搬迁。** Mindcore 尚未实现将既有 store 或 provider 迁入自身存储，也没有升级工具。
- **多进程并发边界。** 完整的 `ReadWrite`、`SharedSqlite` 与 `ReadOnly` 操作矩阵及升级规则见[存储兼容性](docs/storage-compatibility.md)。
- **列表有界，读取分页。** `knowledge_list` 保留 512 行存活行上限，超过时返回 `COLLECTION_OVER_CAPACITY`。`knowledge_list_page` 与 `recall_context` 的 knowledge 槽都按 `1..=512` 行的 keyset 分页读取同一批已准入集合（`recall_context` 打包时会按上文排除 carrier），因此更大的集合可以分页遍历或打包而不被截断。Memory 读取沿用 adapter 自己的页上限。`recall.maxItems` 与 record list 的 `limit` 均为 `1..=100`。畸形、外来或已移动的 cursor 返回 `CURSOR_INVALID`。pack 固定一份 snapshot digest 并在 release 时重新校验。如果行或覆盖授权在 provider 执行期间发生变化，Mindcore 返回 `REVISION_CONFLICT`，而不是部分 pack。
- **带类型的 Native Shell 模块，默认只做持久化。** `crates/mindcore-nshm` 注册单个 `"mindcore"` 模块，默认不含传输层，也不启用 `deliberation` feature。开启 `deliberation` feature 会转发 `mindcore-runtime/deliberation` 并导出 `handle.deliberate`。provider 注入仅限 Rust 侧，绝不导出到 TypeScript：`MindcoreClient::set_embedder` 为之后打开的句柄安装 `Embedder`（传入 `None` 则清除），已打开的句柄保留原有的 provider 快照，从而让这些后续句柄支持 Memory 混合排序与向量感知的 frame 检索。未设置 `journalDir` 时，`updateRecord` 与 `deleteRecord` 也可在 `read_write` 与 `shared_sqlite` 下以纯 SQLite 模式执行（设置了 `journalDir` 则仅限 `read_write`）。完整的客户端与句柄 API、receipt 规则与消费者 fixture 见[Native Shell 形态](docs/quickstart.md#the-native-shell-form)。

## 贡献与变更日志

贡献约定与本地检查见 [CONTRIBUTING.md](CONTRIBUTING.md)。发布历史见 [CHANGELOG.md](CHANGELOG.md)。在本仓库中工作而不是嵌入该库的 agent 请阅读[致 agent](docs/for-agents.md)。发布步骤见[发布到 crates.io](docs/releasing.md)。
