# mindcore

[![CI](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml/badge.svg)](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust: stable](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![crates.io](https://img.shields.io/crates/v/mindcore-base.svg)](https://crates.io/crates/mindcore-base)
[![Status: alpha](https://img.shields.io/badge/status-alpha-yellow.svg)](#状态与边界)

**一个 Mind 的记忆、知识与认知，存进一个嵌入式存储，用普通调用读写。**

Mindcore 是一个 Rust 库，供需要 Mind 的应用使用：agent **听到**了什么、它**采纳**了什么作为
自己的知识、以及它当前**判定**什么是真的，三者分开保存，各有一条记录，连接它们的 provenance
在每次修订后仍然成立。

[English](README.md) | **简体中文**

## 什么是 Mind

一个 Mind 就是一个记忆空间。它的 id 就是这个空间的 id——`mindcore-sqlite` 只维护一份 registry，
Mind 没有第二个身份，因此 registry 行、空间与 cognition carrier 不会互相矛盾。
`mindcore_runtime::minds` 是进程内入口：`create` 在一个事务里写入空间、cognition carrier、
registry 行与 owner 的默认授权行，被拒绝时不留下任何行；`list` 与 `get` 按调用方当前有效的授权
把 registry 读回来。

| 记录 | 形态 | 回答的问题 |
| --- | --- | --- |
| Memory | candidate → retained record | 它听到了、观察到了什么？ |
| Knowledge | 带修订号的 scoped `KnowledgeEntry` | 它为自己采纳了什么，来自哪里？ |
| Cognition | 追加式 carrier records → `MindState` | 它当前判定什么为真，依据是什么？ |

`mindcore-base` 定义这些记录类型及其不变量，本身不做任何 I/O；`mindcore-sqlite` 是持久化它们的
唯一实现。一条 memory 不会因为被读取就变成个人信念，一条被采纳的 entry 不会因为共享源变化而悄悄
改变，只有显式的 carrier 更新才会改变当前判断。这种分离才是产品本身。

`mindcore_runtime::Mind` 是一个 Mind 之上的句柄：`open` 只做一次 registry 读取，之后每个操作都在
自己的事务上重新读取实时状态——句柄不缓存授权，也不授予授权。`capture`、`recall` 与
`review` 组合 memory adapter；生命周期操作各自向同一个 adapter 提交一个请求；
`knowledge_get`、`knowledge_put` 与 `knowledge_list` 组合 scoped store；
`cognition_read` 与 `deliberate` 抵达当前判断及其背后的 workflows。记录模型见
[docs/concepts.md](docs/concepts.md)，具体调用路径见 [docs/quickstart.md](docs/quickstart.md)。

## 四种接入方式

四种形态通向同一个内核，因此每一个都遵守同一条授权规则：读取任何目标之前，先对 (principal, Mind)
这一对做实时准入。跨进程的契约是 SPOKE Connect，HTTP API 不属于其中任何一种形态。

| 形态 | 适合谁 | 由谁承载 | 当前状态 |
| --- | --- | --- | --- |
| 进程内 Rust | 把库链接进自己进程的 Rust 宿主 | `mindcore-runtime`：`minds::{create, list, get}` 与 `Mind` 句柄 | 公开 crate；尚无受支持的 registry 发布，已在本仓库构建（[`Cargo.toml`](Cargo.toml)、[`Cargo.lock`](Cargo.lock)） |
| SPOKE 对端 | 任何 SPOKE Connect peer | `mindcore-daemon` 通过 Unix socket 提供一个；自行组装 `MindcoreServe` 的宿主无需 daemon 也能服务对端 | 已在本仓库构建，`publish = false` |
| 进程内 TSX | 引擎链接 nshm 的 Native Shell 或 TypeScript 宿主——唯一的进程内 TypeScript 宿主形态 | `crates/mindcore-nshm`，唯一的带类型 `"mindcore"` 模块（`MindcoreClient`、`MindHandle`、`MindcoreRefusal`） | 公开 crate（[SemVer 策略](docs/semver.md)）；带类型的生命周期（创建、列出、读取、打开，以及 cell principal 的 `openMindAs`）、带类型的读取（单条与分页 Knowledge、cognition、Memory recall 与 record，以及 context pack）、必须携带 `idempotencyKey` 并回答一份带 provenance 的 receipt 的写入与结构化拒绝，另有 opt-in `deliberation` feature 下的 `deliberate` |
| CLI / stdio MCP | macOS、Linux、Windows 上的编码 agent、shell 与 MCP 客户端 | `crates/mindcore-cli`（产出 `mindcore` 可执行文件）：零 daemon、零 Unix socket、零 TCP 端口、零 Node 运行时 | 公开 crate（[SemVer 策略](docs/semver.md)）；CLI 子命令、`mindcore mcp` stdio JSON-RPC 2.0 服务与内嵌 `mindcore --skill`（[docs/cli-mcp.md](docs/cli-mcp.md)） |

Native Shell nshm 在自己的进程内调用 facade，而不是去连另一个进程：TSX 只导入 `"mindcore"`。
一个连接 daemon 的 TypeScript 宿主用的是 SPOKE 对端形态，不是 Native Shell 形态。四种形态都通过
`mindcore-sqlite` 读写同一个 SQLite 存储。

## crate 一览

一个仓库，一个内核。6 个公开 crate 按依赖顺序发布到 crates.io，适用
[SemVer 策略](docs/semver.md)：其中 **3 个是面向用户的入口 crate**（`mindcore-runtime`、
`mindcore-nshm`、`mindcore-cli`），另外 **3 个是内部基础 crate**（`mindcore-base`、
`mindcore-spi`、`mindcore-sqlite`），因为 crates.io 要求公开依赖图中的传递依赖一并发布——大多数
宿主无需直接依赖它们。3 个私有 crate 设 `publish = false`，`cargo publish` 会拒绝它们，只能从
checkout 构建——它们是本仓库的交付表面与自用测试 crate，不是受支持的公开 API。版本的权威在机器配置里：
[`Cargo.toml`](Cargo.toml) 声明依赖范围，[`Cargo.lock`](Cargo.lock) 记录解析出的版本，
[release tag](https://github.com/42ch-dev/mindcore/tags) 承载已发布身份，
[`tooling/semver/check.mjs`](tooling/semver/check.mjs) 检查该策略。
本页不重复其中任何一个。

宿主必须从同一个来源引入整个 mindcore family：只有存在受支持的 family 发布时才使用 registry，
否则使用同一个 git revision，`{ git = "https://github.com/42ch-dev/mindcore" }`。不要逐个 crate
混用 registry 与 Git，否则宿主可能持有同一份类型的两份副本。

| crate | 可见性 | 定位 | 稳定性承诺 | 版本来源 |
| --- | --- | --- | --- | --- |
| [`mindcore-runtime`](crates/mindcore-runtime/README.md) | 公开 | 入口（Rust） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-nshm`](crates/mindcore-nshm/README.md) | 公开 | 入口（Native Shell / TypeScript） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-cli`](crates/mindcore-cli/README.md) | 公开 | 入口（CLI / stdio MCP） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析；产出 `mindcore` 可执行文件 |
| [`mindcore-base`](crates/mindcore-base/README.md) | 公开 | 内部基础（传递依赖） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-spi`](crates/mindcore-spi/README.md) | 公开 | 内部基础（传递依赖） | [SemVer 策略](docs/semver.md) | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| [`mindcore-sqlite`](crates/mindcore-sqlite/README.md) | 公开 | 内部基础（传递依赖） | [SemVer 策略](docs/semver.md)；已发布的 migration 集合不可变 | 由 [`Cargo.toml`](Cargo.toml) 声明，由 [`Cargo.lock`](Cargo.lock) 解析 |
| `mindcore-daemon` | 私有 | workspace 可执行文件 | 本 workspace 之外无承诺 | git，`publish = false`；产出 `mindcore-daemon` 可执行文件 |
| `mindcore-reference` | 私有 | workspace 工具 | 本 workspace 之外无承诺 | git，`publish = false`；可选的宿主侧渲染与 probe |
| `mindcore-consumer-tests` | 私有 | workspace 测试 | 本 workspace 之外无承诺 | git，`publish = false`；面向 `mindcore-runtime` 的外部消费者旅程 |

有些公开 crate 在 crates.io 上的名称由最小占位包占用。占位包只保留名称，不是受支持的实现，因此
不应依赖它；release workflow 会按依赖顺序发布受支持的版本。在受支持版本进入 registry 之前，整个
family 推荐取自 git——把上一代的 registry crate 与依赖更新模块的 git crate 混用，会加载同一套类型的
两份副本。

### 增量 feature

knowledge、SPOKE 与 deliberation 三层以 `mindcore-runtime` 的 Cargo feature 发布，而不是独立的
crate。它的默认 feature 集合是 `default = ["spoke", "deliberation"]`：`Mind` facade、SPOKE 协议
适配器与由 reasoner 驱动的 settlement 分支，不链接任何 transport。宿主用 `default-features = false`
只选择自己用到的部分：

| 选择 | 编译内容 |
| --- | --- |
| `features = ["knowledge"]` | 只含文档语法、编译器与 bare-Git store——不含 SQLite，也不含 SPOKE 协议适配器 |
| `features = ["spoke"]` | 上述内容加上 `Mind` facade、SPOKE 协议适配器与进程内入口；不链接 transport |
| `features = ["deliberation"]` | reasoner 驱动的 settlement 分支（`Mind::deliberate`）；蕴含 `spoke`，并转发 `mindcore-spi/deliberation` |
| `features = ["serving"]` | Connect 服务表面；蕴含 `deliberation` 与 `spoke`，启用 `mindcore-sqlite/serving`，并加入带 remote adapter 的 `spoke-connect` 与 `tokio-completion` |

`tokio-completion` 是由宿主选择的 async executor 适配器，默认关闭；`test-gates` 是仅供
dev-dependency 启用的测试 seam，永不进入宿主构建。`mindcore-sqlite` 同样有 `serving`（加入
`spoke-connect`）与 `test-gates`；`mindcore-spi` 默认开启 `deliberation`，可用
`default-features = false` 关闭。

```toml
[dependencies]
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore", default-features = false, features = ["serving"] }
```

`mindcore-nshm` 没有默认 feature：它以 `default-features = false, features = ["spoke"]` 依赖
`mindcore-runtime`，因此其默认闭包只做持久化、不链接任何 transport。它的 `deliberation` feature
转发 `mindcore-runtime/deliberation`，并导出 `handle.deliberate`。

## 快速开始

```toml
[dependencies]
# 只依赖单个入口 crate `mindcore-runtime`；它重导出了 Rust 宿主需要的类型。整个 mindcore
# family 必须取自同一个来源：把 registry crate 与同一个 family 的 git crate 混用会加载同一套
# 类型的第二份副本，facade 不会接受它。
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore" }
```

该片段使用 `mindcore-runtime` 的默认 feature，并重导出 Rust 宿主所需的存储、边界与 SPI 类型
（与 [`crates/mindcore-consumer-tests/Cargo.toml`](crates/mindcore-consumer-tests/Cargo.toml)
一致）；需要更窄或 serving 选择的宿主按 [增量 feature](#增量-feature) 设置
`default-features = false`。

完整可运行的示例及其解析后的依赖集合由 checkout 的 [`Cargo.toml`](Cargo.toml) 与
[`Cargo.lock`](Cargo.lock) 拥有：SPOKE crate、本示例驱动 future 所用的 async runtime 与
`serde_json` 都取自这两个文件解析出的结果，[docs/quickstart.md](docs/quickstart.md) 走同一条路径。
某个公开 crate 一旦有受支持的 registry 发布，只需要记录模型与 store 的宿主就可以直接从 registry
引入。`MindStore::open` 默认使用单线程的 host services，facade 从不查找 async runtime；自带
executor 的宿主通过 `open_with_services` 提供 `HostServices`，
`crates/mindcore-consumer-tests/tests/host_runtime.rs` 就在裸 poll 循环上驱动一个默认 feature 的
store。

facade 路径——创建 Mind、capture、review、recall、写入 carrier 并读取推导出的 judgment，以及在
宿主提供 reasoner 时 deliberate——见 [docs/quickstart.md](docs/quickstart.md)。它完整可运行的
程序是 `mind_facade`，而仓库里完整的记录故事——采纳、怀疑、证据、共享变更、重新打开以及各种
拒绝——由 `iteration_01` 断言：

```sh
cargo run --locked -p mindcore-runtime --example mind_facade
cargo run --locked -p mindcore-sqlite --example iteration_01
```

记录模型、修订规则与 provenance 见 [docs/concepts.md](docs/concepts.md)。

## 源文档导入与生产运行

同一个 handle 接纳一批源文档，并在其上记录一次生产运行。`import_documents` 让每个源文档走既有的
document gate，并回答它所提交的固定 `(entry_id, version, commit, digest)`；`read_document` 返回该
版本的精确字节。导入是**只创建**语义：`correction_round` 改变的是请求身份，不是版本栅栏，因此
重放某个源文档要重发*原始*的 `batch_id`、`correction_round` 与字节，要替换内容则选择一个尚无人
占用的 id。

一次导入的回答是四种状态之一——**已提交**、**终态不完整**、**进行中或不确定**、
**已提交但不可读**——只有最后一种需要修复：用完全相同的原始身份与字节重放。该修复是**尽力而为**的：无论缺失的行
是否写成功，重放都回答同一份已提交 receipt，因此继续之前必须先确认同一批固定版本确实能读回。
`start_ingest` 由一份完全提交的 receipt 及其完整有序的结果列表播种一次运行，内置的
`mindcore-source-memory-v1` methodology 在任何存储事务之外提取并审查每个 chunk，重新打开之后
`resume_ingest` 继续同一次运行且不会重复产生 Memory。终态不完整的导入无法播种运行。

每种状态、运行 journal、持久化 report 与消费者旅程的细节见 [docs/quickstart.md](docs/quickstart.md)。

## 服务对端

`mindcore-daemon` 是对端形态的参考宿主：一个进程、一个 store 文件、一个 Unix socket，由一个每张表
都拒绝未知键的 TOML 文件配置。它在打开 store 之前先取单实例锁，因此一个数据库文件只由一个进程
服务；收到 `SIGTERM` 或 `SIGINT` 时它做 drain，而不是丢掉存活中的 responder；同一 store 上的
第二个实例以退出码 2 结束。

```sh
cargo run --locked -p mindcore-daemon -- --config daemon.toml
```

它实际提供的是 `mindcore-runtime` 的表面。`MindcoreServe` 把 workflow engine、路由后的 knowledge
face、宿主的 memory service 以及可选的 history 与 adoption face 组装成 `MindcoreSurface`，对外声明的
`capabilities` 与 `tools` 由实际提供的能力推导，而不是来自宿主传入的字符串。Connect 是 opt-in
的：`mindcore-runtime` 的 `serving` feature 蕴含 `deliberation` 与 `spoke`，启用
`mindcore-sqlite/serving`，并加入带 remote adapter 的 `spoke-connect` 与 `tokio-completion`；
默认构建不链接任何 transport，而自行提供 transport、身份、准入与 journal publisher 的嵌入式
宿主会组装同样的表面，无需 daemon。

宿主承担的义务、`ServeFaces` 的字段与实际提供的操作清单见 [docs/serving.md](docs/serving.md)。

## CLI、stdio MCP 与 agent skill

`mindcore-cli` 为 macOS、Linux 与 Windows 构建独立的 `mindcore` 可执行文件——无常驻 daemon、无
Unix socket、无 TCP 端口、无 Node 运行时。连接参数通过 flags 或 `MINDCORE_*` 环境变量传入且不含
任何凭据；`mindcore mcp` 默认只暴露最小权限工具与要求来源证明的 `mind_capture`（管理员写操作须显式
传入 `--allow-admin-writes` 并受实时 SQLite 授权校验）；`mindcore --skill` 原样打印内嵌规范。

```sh
cargo build --locked --release -p mindcore-cli
mindcore --skill
mindcore status --json
mindcore mcp
```

完整 flags、退出码、子命令与 MCP 配置见 [docs/cli-mcp.md](docs/cli-mcp.md)，内嵌源文件见
[`crates/mindcore-cli/SKILL.md`](crates/mindcore-cli/SKILL.md)，薄仓库 skill 入口见
[`.agents/skills/mindcore/SKILL.md`](.agents/skills/mindcore/SKILL.md)。

## 存储与保证

- **多进程单写者、无限读者。** `mindcore-sqlite` 通过 `MindStore::open`（及
  `OpenMode::{ReadWrite, ReadOnly, Auto}`）在一条连接与一套只追加的内嵌 migration 集合上打开该
  SQLite 文件，启用 WAL、外键与 busy timeout——无需任何新的 SQLite migration。单个进程内，统一
  的 `OwnerRegistry` 同时覆盖 `MindStore` 与 `TenantDb`（`MindStore::from_tenant` 复用既有
  tenant 连接）：第二次冲突打开会回答 `StoreError::AlreadyOpen` 且不触碰该文件，worker 托管的
  收尾流程会在 SQLite 连接关闭之后才释放 OS 锁与 owner 声明。跨进程时，写者持有非阻塞的伴随
  OS 锁 `<store-dir>/.<db-file-name>.writer.lock`（绝不对 `.sqlite3` 文件本身执行 `flock`），
  读者以 `PRAGMA query_only = ON` 打开，并搭配 `ReadOnlyStore::open_read_only` 以零写入方式读取
  bare-Git 知识库。在 `OpenMode::Auto`（Native Shell `mode: "auto"`）下，另一个进程持有写锁时
  次级进程自动以只读模式打开，并在写者退出后通过 `try_promote_writer()` / `tryPromoteWriter()`
  原地升级为写者。`.mindcore-open.lock` 继续串行化初始化与 migration 窗口。符号链接与硬链接
  （`nlink() > 1`）文件会被拒绝，不会跟随或以两个名字打开。详见
  [存储兼容性](docs/storage-compatibility.md)与
  [多进程单写者 ADR](.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md)。
- **带回执的幂等写入。** 需要 key 的写操作——`capture`、`review`、`absorb`、`adopt`、
  `knowledge_put`、`knowledge_put_carrier` 与 `write_document`——要求调用方 key（`1..=128`
  字节、不含控制字符），并回答它结算的 receipt：同一 key 携带同一请求时重新返回已记录的结果与
  receipt（`replayed: true`），而不重复执行；同一 key 携带另一请求时回答
  `IDEMPOTENCY_CONFLICT`；receipt 只在句柄自身的 principal 与 Mind 下解析，且先重新读取实时
  授权。结果不确定时仍为 `OUTCOME_UNCERTAIN`，并由同一 key 解决。`ensure_subject`、`freeze` 与
  `unfreeze` 不属于这一 keyed 集合：它们是天然幂等或不带 key 的状态迁移，不回答 receipt。
- **条件修订。** `expected_base_revision` 让每次 knowledge 更新成为 compare-and-swap，拒绝不会改动
  该行。
- **可解析的 provenance。** 被采纳的副本锚定到来源的 scope、entry 与 revision，并沿来源的
  retirement chain 解析，因此它命名的是存活终端，而不是已退休的中间跳。
- **不可变的 migration。** 已发布的 migration 文件永不改变——lock 记录其 sha256——新 schema 以新增
  文件追加。已应用集合是内嵌集合前缀的数据库可以重开并应用追加文件；更新、分叉、无法识别或未完成
  的 schema 会按类型拒绝，主数据库与仍待检查点的 `-wal` 字节保持不变，绝不重建或转换。降级不是恢复
  手段。

`open` 接受与拒绝哪些数据库见[存储兼容性](docs/storage-compatibility.md)；其背后的版本策略见
[SemVer](docs/semver.md)。

## 状态与边界

- **只到 Mind 层。** facade 与 served surface 只暴露 Mind 层操作。其下的 space 层能力属于尚未暴露
  的高级表面，尚未按 Mind 提供的操作也不会被组合。
- **没有 HTTP 表面。** 本仓库不含任何 HTTP listener、route 或 request type；跨进程契约是
  SPOKE Connect。
- **尚无数据搬迁。** 把既有 store 或 provider 迁入 Mindcore 尚未实现，也没有升级工具。
- **跨进程单写者、无限读者。** 同一时间只有一个进程可以写入数据库文件，由伴随写锁
  `.<db-file-name>.writer.lock` 保护。其他进程可以直接以只读模式或通过 `OpenMode::Auto`
  （`mode: "auto"`）打开，以零写入方式浏览实时 WAL 状态与 bare-Git 知识库，并在写者退出后通过
  `try_promote_writer()` / `tryPromoteWriter()` 重试获取写入权限。跨进程多写尚未实现；详见
  [多进程单写者 ADR](.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md)。
- **列表有界，读取分页。** `knowledge_list` 保留 512 行存活行上限，超过时回答
  `COLLECTION_OVER_CAPACITY`；`knowledge_list_page` 与 `recall_context` 的 knowledge 槽都按
  `1..=512` 行的 keyset 分页读取同一批被准入的行，因此更大的集合可以被走完或打包而不被截断。
  Memory 读取沿用 adapter 自己的页上限：`recall.maxItems` 与 record list 的 `limit` 为
  `1..=100`。
  畸形、外来或已移动的 cursor 回答 `CURSOR_INVALID`；pack 固定一份 snapshot digest 并在 release
  时重新校验，因此 provider 工作期间发生移动的行或覆盖授权是 `REVISION_CONFLICT`，而不是部分
  pack。
- **Native Shell 形态是带类型的，默认只做持久化。** `crates/mindcore-nshm` 注册一个 `"mindcore"`
  nshm：`MindcoreClient`（由宿主持有 authority root、tenant、已认证 principal 与可选的
  `mode: "read_write" | "read_only" | "auto"`，并提供 `accessMode()` 与 `tryPromoteWriter()`）以及它打开的
  `MindHandle`，其中包含 cell principal 通过 `openMindAs` 打开的、带授权的独立句柄。需要 key 的
  写操作——`capture`、`review`、`absorb`、`adopt`、`knowledgePut`、`knowledgePutCarrier` 与
  `writeDocument`——要求 `idempotencyKey` 并回答一份带 provenance 的 receipt；`issueGrant` 与
  `revokeGrant` 同样需要 key，但不回答 `WriteReceipt`；`ensureSubject` 不带 key。`writeReceipt`
  只在句柄自身的 principal 与 Mind 下解析 key；`listGrants` 与上述操作一并导出。
  `adopt` 只从宿主在打开时配置的 `adoptionRoute`（`{ scopeId, sourceCollection }`）拷贝，未配置时
  回答 `NOT_AUTHORIZED`，请求本身永远不选择来源。
  `MindcoreClient.parseRefusal` 原样保留拒绝的 `code` 与 `details`，默认闭包既不链接
  `deliberation`，也不链接 serving 传输层。开启 `deliberation` Cargo feature 并通过 Rust 专属的
  `MindcoreClient::set_providers` 注入 provider 后，会导出 `handle.deliberate`。
  `fixtures/native-shell-consumer/` 的无头 fixture 会针对 Native Shell 生成的声明编译它，并驱动
  完整旅程——带 key 的写入及其 receipt、cell 授权句柄、超过 512 行的分页遍历与 context pack。

## 贡献与变更日志

贡献约定与本地检查见 [CONTRIBUTING.md](CONTRIBUTING.md)，发布历史见 [CHANGELOG.md](CHANGELOG.md)。
在这个仓库里工作（而不是嵌入这个库）见 [docs/for-agents.md](docs/for-agents.md)，发布步骤见
[docs/releasing.md](docs/releasing.md)。
