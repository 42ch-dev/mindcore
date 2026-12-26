# mindcore

[![CI](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml/badge.svg)](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust: stable](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![crates.io](https://img.shields.io/crates/v/mindcore-base.svg)](https://crates.io/crates/mindcore-base)

**Mindcore 把一个 Mind 的记忆、知识与认知保存在同一个嵌入式存储中，并通过普通调用读写。**

Mindcore 是一个供需要 Mind 的应用使用的 Rust 库。它将 agent **听到**的内容、**采纳**为自身知识的内容，以及当前**判定**为真的内容分别保存在各自独立的记录中。连接这些记录的 provenance 在每次修订后仍然保留。

[English](README.md) | **简体中文**

## 什么是 Mind

一个 Mind 就是一个记忆空间，其 ID 就是空间 ID。`mindcore-sqlite` 只维护一份 registry，Mind 没有第二个身份，因此 registry 行、空间和 cognition carrier 不会互相矛盾。`mindcore_runtime::minds` 提供进程内入口。`create` 在一个事务里写入空间、cognition carrier、registry 行和 owner 的默认授权，被拒绝时不留下任何行。`list` 和 `get` 按调用方当前有效的授权读取 registry。

| 记录 | 形态 | 回答的问题 |
| --- | --- | --- |
| Memory | 经 review 后成为 retained record 的 candidate | agent 听到了或观察到了什么？ |
| Knowledge | 带修订号的 scoped `KnowledgeEntry` | agent 为自己采纳了什么，来自哪里？ |
| Cognition | 追加式 carrier 记录推导出的 `MindState` | agent 当前判定什么为真，依据是什么？ |

`mindcore-base` 定义这些记录类型及其不变量，本身不做任何 I/O。`mindcore-sqlite` 是持久化这些记录的唯一实现。读取一条 memory 不会让它变成个人信念。共享源发生变化不会悄悄改变已采纳的条目。只有显式的 carrier 更新才会改变当前判断。

`mindcore_runtime::Mind` 是单个 Mind 之上的句柄。`open` 只做一次 registry 读取，之后每个操作都在各自的事务中重新读取实时状态。句柄不缓存授权，也不授予授权。`capture`、`recall` 和 `review` 调用 memory adapter，生命周期操作各自向该 adapter 发送一个请求。`knowledge_get`、`knowledge_put` 和 `knowledge_list` 调用 scoped store。`cognition_read` 和 `deliberate` 读取当前判断并调用背后的 workflows。记录模型见[概念说明](docs/concepts.md)，具体调用步骤见[单个 Mind 进程内快速开始](docs/quickstart.md)。

## 四种接入方式

四种形态通向同一个内核，因此每一种都遵守同一条授权规则。读取任何目标前，Mindcore 会先按实时授权准入 `(principal, Mind)` 这一对身份。跨进程契约是 SPOKE Connect，不包含 HTTP API。

| 形态 | 适用对象 | 由谁承载 | 当前状态 |
| --- | --- | --- | --- |
| 进程内 Rust | 把库链接进自身进程的 Rust 宿主 | `mindcore-runtime`（`minds::{create, list, get}` 与 `Mind` 句柄） | 已发布到 crates.io 的公开 crate（[SemVer 策略](docs/semver.md)）。由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析，已发布身份记录在 [release tag](https://github.com/42ch-dev/mindcore/tags) 中。 |
| SPOKE 对端 | 任意 SPOKE Connect peer | 通过 Unix socket 监听的 `mindcore-daemon`，或自行组装 `MindcoreServe` 的宿主 | 已在本仓库构建，设 `publish = false`。 |
| 进程内 TSX | 引擎链接 nshm 的 Native Shell 或 TypeScript 宿主。这是唯一的进程内 TypeScript 宿主形态。 | `crates/mindcore-nshm`，唯一的带类型 `"mindcore"` 模块（`MindcoreClient`、`MindHandle`、`MindcoreRefusal`） | 公开 crate（[SemVer 策略](docs/semver.md)）。提供带类型的生命周期调用（创建、列出、读取、打开，以及面向 cell principal 的 `openMindAs`）、带类型的读取（单条与分页 Knowledge、cognition、Memory recall 与 record，以及 context pack）、携带 key 并返回带 provenance 的 receipt 与结构化拒绝的写入，以及 opt-in `deliberation` feature 下的 `deliberate`。 |
| CLI 与 stdio MCP | macOS、Linux、Windows 上的编码 agent、shell 与 MCP 客户端 | `crates/mindcore-cli`（`mindcore` 可执行文件），无常驻 daemon、Unix socket、TCP 端口或 Node 运行时 | 公开 crate（[SemVer 策略](docs/semver.md)）。提供 CLI 子命令、`mindcore mcp` stdio JSON-RPC 2.0 服务，以及内嵌的 `mindcore --skill` 文本（[使用 CLI 与 stdio MCP 服务](docs/cli-mcp.md)）。 |

Native Shell nshm 在自身进程内调用 facade，不连接另一个进程。TSX 只导入 `"mindcore"`。连接 daemon 的 TypeScript 宿主使用的是 SPOKE 对端形态，不是 Native Shell 形态。四种形态都通过 `mindcore-sqlite` 读写同一个 SQLite 存储。

## crate 一览

本仓库包含一个内核。6 个公开 crate 按依赖顺序发布到 crates.io，适用 [SemVer 策略](docs/semver.md)。其中 **3 个是面向用户的入口 crate**（`mindcore-runtime`、`mindcore-nshm` 和 `mindcore-cli`），另外 **3 个是内部基础 crate**（`mindcore-base`、`mindcore-spi` 和 `mindcore-sqlite`）。这 3 个基础 crate 一并发布，是因为 crates.io 要求公开依赖图中的传递依赖随入口 crate 一起发布，大多数宿主无需直接依赖它们。3 个私有 crate 设 `publish = false`，`cargo publish` 会拒绝它们。私有 crate 只从 checkout 构建，作为本仓库的交付工具与内部测试 crate，不是受支持的公开 API。版本权威归属机器配置。[`Cargo.toml`](Cargo.toml) 声明依赖范围，[`Cargo.lock`](Cargo.lock) 记录解析出的版本，[release tag](https://github.com/42ch-dev/mindcore/tags) 承载已发布身份，[`tooling/semver/check.mjs`](tooling/semver/check.mjs) 校验该策略。本页不重复其中任何一个。

宿主必须从同一个来源引入整个 mindcore family：要么选用 crates.io 上匹配的已发布版本，要么在开发未发布改动时使用同一个 git revision，即 `{ git = "https://github.com/42ch-dev/mindcore" }`。不要逐个 crate 混用 registry 与 Git，否则宿主可能加载同一套类型的两份副本。

| crate | 可见性 | 定位 | 稳定性承诺 | 版本来源 |
| --- | --- | --- | --- | --- |
| [`mindcore-runtime`](crates/mindcore-runtime/README.md) | 公开 | 入口（Rust） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-nshm`](crates/mindcore-nshm/README.md) | 公开 | 入口（Native Shell 或 TypeScript） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-cli`](crates/mindcore-cli/README.md) | 公开 | 入口（CLI 与 stdio MCP） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析。构建 `mindcore` 可执行文件。 |
| [`mindcore-base`](crates/mindcore-base/README.md) | 公开 | 内部基础（传递依赖） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-spi`](crates/mindcore-spi/README.md) | 公开 | 内部基础（传递依赖） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-sqlite`](crates/mindcore-sqlite/README.md) | 公开 | 内部基础（传递依赖） | [SemVer 策略](docs/semver.md)。已发布的 migration 集合不可变。 | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| `mindcore-daemon` | 私有 | workspace 可执行文件 | 本 workspace 之外无承诺 | git，`publish = false`。构建 `mindcore-daemon` 可执行文件。 |
| `mindcore-reference` | 私有 | workspace 工具 | 本 workspace 之外无承诺 | git，`publish = false`。可选的宿主侧渲染与 probe。 |
| `mindcore-consumer-tests` | 私有 | workspace 测试 | 本 workspace 之外无承诺 | git，`publish = false`。面向 `mindcore-runtime` 的外部消费者测试。 |

全部 6 个公开 crate 通过 GitHub OIDC 的 Trusted Publishing 按依赖顺序发布到 crates.io。宿主应从同一个来源引入整个 family（要么选用 crates.io 上匹配的 registry 发布，要么使用同一个 git revision），不要逐个 crate 混用 registry 与 Git，否则宿主可能加载同一套类型的两份副本。

### 增量 feature

knowledge、SPOKE 与 deliberation 三层作为 `mindcore-runtime` 的 Cargo feature 发布，不是独立的 crate。默认 feature 集合是 `default = ["spoke", "deliberation"]`，包含 `Mind` facade、SPOKE 协议适配器与由 reasoner 驱动的 settlement 路径，不链接任何 transport。宿主可通过 `default-features = false` 只选择需要的部分。

| 选择 | 编译内容 |
| --- | --- |
| `features = ["knowledge"]` | 只含文档语法、编译器与 bare-Git store。不含 SQLite，也不含 SPOKE 协议适配器。 |
| `features = ["spoke"]` | 在 `knowledge` 之上增加 `Mind` facade、SPOKE 协议适配器与进程内入口。不链接 transport。 |
| `features = ["deliberation"]` | 由 reasoner 驱动的 settlement 路径（`Mind::deliberate`）。蕴含 `spoke`，并转发 `mindcore-spi/deliberation`。 |
| `features = ["serving"]` | Connect 服务 API。蕴含 `deliberation` 与 `spoke`，启用 `mindcore-sqlite/serving`，并加入带 remote adapter 的 `spoke-connect` 与 `tokio-completion`。 |

`tokio-completion` 是由宿主选择的 async executor 适配器，默认关闭。`test-gates` 是仅供 dev-dependency 启用的测试辅助项，不会进入宿主构建。`mindcore-sqlite` 同样提供 `serving`（加入 `spoke-connect`）与 `test-gates`。`mindcore-spi` 默认开启 `deliberation`，可通过 `default-features = false` 关闭。

```toml
[dependencies]
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore", default-features = false, features = ["serving"] }
```

`mindcore-nshm` 没有默认 feature。它以 `default-features = false, features = ["spoke"]` 依赖 `mindcore-runtime`，因此默认闭包只做持久化，不链接任何 transport。它的 `deliberation` feature 转发 `mindcore-runtime/deliberation`，并导出 `handle.deliberate`。

## 快速开始

```toml
[dependencies]
# 只依赖单个入口 crate `mindcore-runtime`；它重导出了 Rust 宿主需要的类型。整个 mindcore
# family 必须取自同一个来源（crates.io 上匹配的发布版本或同一个 Git revision）：把 registry
# crate 与同一个 family 的 Git crate 混用会加载同一套类型的第二份副本，facade 不会接受它。
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore" }
```

该片段启用 `mindcore-runtime` 的默认 feature，并重导出 Rust 宿主所需的存储、边界与 SPI 类型（与 [`crates/mindcore-consumer-tests/Cargo.toml`](crates/mindcore-consumer-tests/Cargo.toml) 一致）。需要更窄或 serving 构建的宿主，按[增量 feature](#增量-feature) 设置 `default-features = false`。通过 `append_cognition_record` 直接编辑原始 carrier（见[单个 Mind 进程内快速开始](docs/quickstart.md#6-write-the-carrier-and-read-the-judgment)第 6 步）还需要从同一修订引入 `mindcore-base`。

checkout 中的 [`Cargo.toml`](Cargo.toml) 与 [`Cargo.lock`](Cargo.lock) 决定完整可运行的示例及其解析后的依赖集合。SPOKE crate、驱动示例 future 所用的 async runtime 以及 `serde_json` 都取自这两个文件。[单个 Mind 进程内快速开始](docs/quickstart.md)走的是同一条路径。宿主可以依赖已发布到 crates.io 的 family（使用 [`Cargo.toml`](Cargo.toml) 声明并由 [`Cargo.lock`](Cargo.lock) 解析的匹配发布版本），或在开发未发布改动时使用同一个 git revision。`MindStore::open` 使用单线程 host services，facade 从不查找 async runtime。自带 executor 的宿主通过 `open_with_services` 提供 `HostServices`。`crates/mindcore-consumer-tests/tests/host_runtime.rs` 在裸 poll 循环上驱动默认 feature 的 store。

[单个 Mind 进程内快速开始](docs/quickstart.md)逐步演示创建 Mind、capture、review、recall、写入 carrier、读取推导出的 judgment，以及在宿主提供 reasoner 时执行 deliberate。对应的可运行程序是 `mind_facade`。`iteration_01` 示例断言完整的记录生命周期，包括采纳、怀疑、证据、共享变更、重新打开以及各种拒绝。

```sh
cargo run --locked -p mindcore-runtime --example mind_facade
cargo run --locked -p mindcore-sqlite --example iteration_01
```

记录模型、修订规则与 provenance 见[概念说明](docs/concepts.md)。

## 源文档导入与生产运行

同一个 handle 接纳一批源文档，并在其上记录生产运行。`import_documents` 让每个源文档通过 document gate，并返回提交所对应的固定 `(entry_id, version, commit, digest)`。`read_document` 返回该版本的精确字节。导入采用**只创建**语义。`correction_round` 改变请求身份，不改变版本栅栏。重放源文档必须重发原始的 `batch_id`、`correction_round` 与字节。改动其中任意一项，就必须使用尚未占用的 ID。

一次导入会返回四种状态之一，分别是**已提交**、**终态不完整**、**进行中或不确定**，以及**已提交但不可读**。只有最后一种状态需要修复，修复方式是用完全相同的原始身份与字节重放。该修复是尽力而为的。无论缺失的行是否写成功，重放都会返回同一份未变的已提交 receipt，因此继续之前必须先确认固定版本能够读回。`start_ingest` 从一份完全提交的 receipt 及其完整有序的结果列表播种一次运行。内置的 `mindcore-source-memory-v1` methodology 在任何存储事务之外提取并审查每个 chunk。重新打开后，`resume_ingest` 继续同一次运行，且不会重复产生 Memory。终态不完整的导入无法播种运行。

每种状态、运行 journal、持久化 report 与消费者测试细节见[单个 Mind 进程内快速开始](docs/quickstart.md)。

## 服务对端

`mindcore-daemon` 是 SPOKE 对端形态的参考宿主。它运行一个进程、一个 store 文件和一个 Unix socket，由每张表都拒绝未知键的 TOML 文件配置。它在打开 store 前先获取单实例锁，因此一个进程服务一个数据库文件。收到 `SIGTERM` 或 `SIGINT` 时，它会排空活跃 responder，不会直接丢弃。同一 store 上的第二个实例以退出码 2 结束。

```sh
cargo run --locked -p mindcore-daemon -- --config daemon.toml
```

`mindcore-daemon` 提供的能力来自 `mindcore-runtime`。`MindcoreServe` 把 workflow engine、路由后的 knowledge API、宿主的 memory service，以及可选的 history 与 adoption API 组装成 `MindcoreSurface`。对外声明的 `capabilities` 与 `tools` 由实际提供的能力推导，从不使用宿主传入的字符串。Connect 是 opt-in 能力。`mindcore-runtime` 的 `serving` feature 蕴含 `deliberation` 与 `spoke`，启用 `mindcore-sqlite/serving`，并加入带 remote adapter 的 `spoke-connect` 与 `tokio-completion`。默认构建不链接任何 transport。自行提供 transport、身份、准入与 journal publisher 的嵌入式宿主会直接组装相同的 `MindcoreSurface`，无需 daemon。

宿主承担的义务、`ServeFaces` 的字段与对外提供的操作清单见[服务对端](docs/serving.md)。

## CLI、stdio MCP 与 agent skill

`mindcore-cli` 为 macOS、Linux 与 Windows 构建独立的 `mindcore` 可执行文件。它不需要常驻 daemon、Unix socket、TCP 端口或 Node 运行时。连接参数通过 flags 或 `MINDCORE_*` 环境变量传入，不含任何凭据。默认情况下，`mindcore mcp` 只暴露最小权限工具与要求来源证明的 `mind_capture`。管理员写操作需要显式传入 `--allow-admin-writes` 并通过实时 SQLite 授权校验。`mindcore --skill` 原样打印内嵌规范。

```sh
cargo build --locked --release -p mindcore-cli
mindcore --skill
mindcore status --json
mindcore mcp
```

完整 flags、退出码、子命令与 MCP 配置见[使用 CLI 与 stdio MCP 服务](docs/cli-mcp.md)。内嵌源文件见 [`crates/mindcore-cli/SKILL.md`](crates/mindcore-cli/SKILL.md)，薄仓库 skill 入口见 [`.agents/skills/mindcore/SKILL.md`](.agents/skills/mindcore/SKILL.md)。

## 存储与保证

- **多进程独占写者、无限读者与并发 SQLite 写入（Route B + Route A-lite）。** `mindcore-sqlite` 通过 `MindStore::open` 与 `OpenMode::{ReadWrite, ReadOnly, Auto}` 在一条连接和一套只追加的内嵌 migration 集合上打开 SQLite 文件，并启用 WAL、外键与 busy timeout。单个进程内，统一的 `OwnerRegistry` 同时覆盖 `MindStore` 与 `TenantDb`，`MindStore::from_tenant` 复用既有 tenant 连接。冲突的独立 `ReadWrite` 打开会返回 `StoreError::AlreadyOpen` 且不触碰该文件。worker 托管的收尾流程会在 SQLite 连接关闭后才释放 OS 锁与 owner 声明。跨进程时，Route B 保持单个独占 `ReadWrite` 写者（持有非阻塞伴随 OS 锁 `<store-dir>/.<db-file-name>.writer.lock`，绝不对 `.sqlite3` 文件本身执行 `flock`），并允许无限个以 `PRAGMA query_only = ON` 与 `ReadOnlyStore::open_read_only` 打开的 `ReadOnly` 读者以零写入方式读取 bare-Git 知识库。Route A-lite 将 `OpenMode::Auto`（Native Shell `mode: "auto"`）扩展为在另一进程持有写锁时回退到 `AccessMode::SharedSqlite`：纯单事务 SQLite 原子写入（`capture`、`ensure_subject`、`fence_subject`、`issue_grant` 与 `revoke_grant`）通过 `BEGIN IMMEDIATE`、WAL 与 `busy_timeout` 在跨进程间安全串行化，而非 SQLite、bare-Git、多步以及两阶段 `journal_dir` projection 写入仍保持 `ReadWrite` 独占并快速失败返回可重试的 `READ_ONLY_SECONDARY`。次级句柄（`ReadOnly` 或 `SharedSqlite`）在写者退出后可通过 `try_promote_writer()` 和 `tryPromoteWriter()` 原地升级为写者。`.mindcore-open.lock` 继续串行化初始化与 migration 窗口。符号链接与硬链接（`nlink() > 1`）文件会被拒绝，不会跟随或以两个名字打开。详见[存储兼容性](docs/storage-compatibility.md)、[多进程单写者 ADR](.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md)与[并发 SQLite Route A-lite ADR](.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md)。
- **带回执的幂等写入。** 带 key 的写操作（`capture`、`review`、`absorb`、`adopt`、`knowledge_put`、`knowledge_put_carrier` 与 `write_document`）要求调用方传入 `1..=128` 字节且不含控制字符的 key，并返回结算后的 receipt。同一 key 携带同一请求时，会重放已记录的结果与 receipt（`replayed: true`），不重复执行。同一 key 携带另一请求时，返回 `IDEMPOTENCY_CONFLICT`。receipt 只在句柄自身的 principal 与 Mind 下解析，并先重新读取实时授权。结果不确定时保持 `OUTCOME_UNCERTAIN`，并由同一 key 解决。`ensure_subject`、`freeze` 与 `unfreeze` 不属于 keyed 集合。它们是天然幂等或不带 key 的状态迁移，不返回 receipt。
- **条件修订。** `expected_base_revision` 使每次 knowledge 更新都成为 compare-and-swap 操作。被拒绝的更新不会改动该行。
- **可解析的 provenance。** 被采纳的副本锚定到来源的 scope、entry 与 revision。它沿来源的 retirement chain 解析，因此指向存活的目标条目，而不是已退休的中间条目。
- **不可变的 migration。** 已发布的 migration 文件永不修改，lock 文件记录其 sha256。新 schema 以追加文件形式提供。已应用集合是内嵌集合前缀的数据库可以重新打开并应用追加文件。对于更新、分叉、无法识别或未完成的 schema，Mindcore 会按类型拒绝，主数据库与仍待检查点的 `-wal` 字节保持不变，绝不重建或转换数据库。降级不是恢复手段。

`open` 接受与拒绝的数据库状态见[存储兼容性](docs/storage-compatibility.md)，版本策略见 [SemVer 与存储兼容性策略](docs/semver.md)。

## 状态与边界

- **只到 Mind 层。** facade 与 `MindcoreSurface` 只暴露 Mind 层操作。其下的 space 层能力属于未暴露的高级 API，尚未按 Mind 提供的操作也不会被组合。
- **没有 HTTP API。** 本仓库不含任何 HTTP listener、route 或 request type。跨进程契约是 SPOKE Connect。
- **尚无数据搬迁。** Mindcore 尚未实现将既有 store 或 provider 迁入自身存储，也没有升级工具。
- **独占写者、无限读者与并发 SQLite 写入（Route B + Route A-lite）。** 同一时间只有一个进程持有数据库文件的独占 `ReadWrite` 所有权，由伴随写锁 `.<db-file-name>.writer.lock` 保护（Route B）。其他进程可以直接以 `ReadOnly` 打开，或通过 `OpenMode::Auto`（`mode: "auto"`）回退到 `AccessMode::SharedSqlite`（Route A-lite）。在 `SharedSqlite` 模式下，纯单事务 SQLite 原子写入通过 `BEGIN IMMEDIATE`、WAL 与 `busy_timeout` 在跨进程间串行化，而非 SQLite、bare-Git、多步以及两阶段 `journal_dir` projection 写入仍保持 `ReadWrite` 独占并快速失败返回 `READ_ONLY_SECONDARY`。次级句柄可以零 Git 写入方式读取实时 WAL 状态与 bare-Git 知识库，并在写者退出后通过 `try_promote_writer()` 和 `tryPromoteWriter()` 重试升级为写者。详见[多进程单写者 ADR](.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md)与[并发 SQLite Route A-lite ADR](.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md)。
- **列表有界，读取分页。** `knowledge_list` 保留 512 行存活行上限，超过时返回 `COLLECTION_OVER_CAPACITY`。`knowledge_list_page` 与 `recall_context` 的 knowledge 槽都按 `1..=512` 行的 keyset 分页读取同一批已准入的行，因此更大的集合可以分页遍历或打包而不被截断。Memory 读取沿用 adapter 自己的页上限。`recall.maxItems` 与 record list 的 `limit` 均为 `1..=100`。畸形、外来或已移动的 cursor 返回 `CURSOR_INVALID`。pack 固定一份 snapshot digest 并在 release 时重新校验。如果行或覆盖授权在 provider 执行期间发生变化，Mindcore 返回 `REVISION_CONFLICT`，而不是部分 pack。
- **带类型的 Native Shell 模块，默认只做持久化。** `crates/mindcore-nshm` 注册一个 `"mindcore"` nshm。它导出 `MindcoreClient`，包含宿主持有的 authority root、tenant、已认证 principal 与可选的 `mode: "read_write" | "read_only" | "auto"`，以及 `accessMode()` 和 `tryPromoteWriter()`。它还导出由 `MindcoreClient` 打开的 `MindHandle`，其中包含 cell principal 通过 `openMindAs` 打开的带授权句柄。带 key 的写操作（`capture`、`review`、`absorb`、`adopt`、`knowledgePut`、`knowledgePutCarrier` 与 `writeDocument`）要求 `idempotencyKey` 并返回带 provenance 的 receipt。`issueGrant` 与 `revokeGrant` 同样需要 key，但不返回 `WriteReceipt`。`ensureSubject` 不带 key。`writeReceipt` 只在句柄自身的 principal 与 Mind 下解析 key，`listGrants` 与上述操作一并导出。`adopt` 只从宿主打开时绑定的 `adoptionRoute`（`{ scopeId, sourceCollection }`）拷贝，未绑定时返回 `NOT_AUTHORIZED`，请求本身从不选择来源。`MindcoreClient.parseRefusal` 原样保留拒绝的 `code` 与 `details`。默认闭包既不链接 `deliberation`，也不链接 serving 传输层。开启 `deliberation` Cargo feature 并通过 Rust 专属的 `MindcoreClient::set_providers` 辅助接口注入 provider 后，会导出 `handle.deliberate`。`fixtures/native-shell-consumer/` 中的无头 fixture 会针对 Native Shell 生成的声明编译该模块。该 fixture 驱动带 key 的写入及其 receipt、cell 授权句柄、超过 512 行的分页遍历与 context pack。

## 贡献与变更日志

贡献约定与本地检查见 [CONTRIBUTING.md](CONTRIBUTING.md)。发布历史见 [CHANGELOG.md](CHANGELOG.md)。在本仓库中工作而不是嵌入该库的 agent 请阅读[致 agent](docs/for-agents.md)。发布步骤见[发布到 crates.io](docs/releasing.md)。
