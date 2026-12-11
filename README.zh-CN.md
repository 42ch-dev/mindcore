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

## 三种接入方式

三种形态通向同一个内核，因此每一个都遵守同一条授权规则：读取任何目标之前，先对 (principal, Mind)
这一对做实时准入。跨进程的契约是 SPOKE Connect，HTTP API 不属于其中任何一种形态。

| 形态 | 适合谁 | 由谁承载 | 当前状态 |
| --- | --- | --- | --- |
| 进程内 Rust | 把库链接进自己进程的 Rust 宿主 | `mindcore-runtime`：`minds::{create, list, get}` 与 `Mind` 句柄 | 公开 crate；仅有 `0.0.0` 占位包，尚无受支持的实现版本；已在本仓库构建 |
| 进程内 TypeScript | 把 addon 链接进自己进程的 Node 宿主 | `crates/mindcore-binding`（napi `cdylib`），由 `bindings/node` 包加载（`MindcoreClient`、`MindView`、`MindcoreError`） | 从本仓库构建；该 package 为 `private`，不在 npm 上 |
| SPOKE 对端 | 任何 SPOKE Connect peer | `mindcore-daemon` 通过 Unix socket 提供一个；自行组装 `MindcoreServe` 的宿主无需 daemon 也能服务对端 | 已在本仓库构建，`publish = false` |

binding 在自己的进程内调用 facade，而不是去连另一个进程；而一个连接 daemon 的 TypeScript 宿主用的
是 SPOKE 对端形态，不是 TypeScript 形态。三种形态都通过 `mindcore-sqlite` 读写同一个 SQLite 存储。

## crate 一览

十个 crate，一个仓库。六个是公开 crate：它们是受支持的 API，按依赖顺序发布到 crates.io，适用下文的
SemVer 策略。四个是私有 crate：`publish = false`，`cargo publish` 会拒绝它们，只能从 checkout 构建——
它们是本仓库的交付表面与自用测试 crate，不是受支持的公开 API。`crates.io` 那一行可以直接写 `"0.1"` 要求；`git`
那一行指 `{ git = "https://github.com/42ch-dev/mindcore" }`——整个 family 取自同一个 revision，因此
没有宿主会持有同一套类型的两份副本。

| crate | 可见性 | 稳定性承诺 | 消费方式 |
| --- | --- | --- | --- |
| `mindcore-base` | 公开 | SemVer 2.0；1.0 之前 minor 位就是破坏性发布位（[策略](docs/semver.md)） | crates.io `0.1.0`：`mindcore-base = "0.1"` |
| `mindcore-spi` | 公开 | SemVer 2.0，同一条 1.0 前规则 | crates.io `0.1.0`：`mindcore-spi = "0.1"` |
| `mindcore-sqlite` | 公开 | SemVer 2.0，同一条 1.0 前规则；已发布的 migration 集合不可变 | crates.io `0.1.0`：`mindcore-sqlite = "0.1"` |
| `mindcore-knowledge` | 公开 | 自首个受支持上传（`0.2.0`）起适用 SemVer 2.0 | 仅有 `0.0.0` 占位包；`0.2.0` 之前用 git |
| `mindcore-spoke` | 公开 | 自首个受支持上传（`0.2.0`）起适用 SemVer 2.0 | 仅有 `0.0.0` 占位包；`0.2.0` 之前用 git |
| `mindcore-runtime` | 公开 | 自首个受支持上传（`0.2.0`）起适用 SemVer 2.0 | 仅有 `0.0.0` 占位包；`0.2.0` 之前用 git |
| `mindcore-daemon` | 私有 | 本 workspace 之外无承诺 | git，`publish = false`；产出 `mindcore-daemon` 可执行文件 |
| `mindcore-binding` | 私有 | 本 workspace 之外无承诺 | git，`publish = false`；`bindings/node` 加载的 addon |
| `mindcore-reference` | 私有 | 本 workspace 之外无承诺 | git，`publish = false`；可选的宿主侧渲染与 probe |
| `mindcore-consumer-tests` | 私有 | 本 workspace 之外无承诺 | git，`publish = false`；面向 `mindcore-runtime` 的外部消费者旅程 |

`mindcore-knowledge`、`mindcore-spoke` 与 `mindcore-runtime` 在 crates.io 上的名称由最小的 `0.0.0`
占位包占用。占位包只保留名称，不是受支持的实现，因此不应依赖它。首个受支持的公开集合是 `0.2.0`，由
release workflow 按依赖顺序发布。在 `0.2.0` 进入 registry 之前，整个 family 推荐取自 git——把
registry 的 `mindcore-spi`（其 `0.1.0` 早于 knowledge 模块）与 git 的 `mindcore-knowledge` 混用会
加载同一套类型的两份副本。

## 快速开始

```toml
[dependencies]
# facade 尚无受支持的实现版本（仅有 `0.0.0` 占位包），因此整个 mindcore family 取自本仓库的同一个 revision：
# 把 registry 的 `mindcore-base` 与 git 的 `mindcore-runtime` 混用会得到同一套类型的第二份副本，
# facade 不会接受它。
mindcore-base = { git = "https://github.com/42ch-dev/mindcore" }
mindcore-sqlite = { git = "https://github.com/42ch-dev/mindcore" }
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore" }
spoke-operations = "0.20.0"
spoke-schemas = "0.20.0"
# 本示例用 Tokio 驱动 future；库本身不要求任何 runtime。
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
serde_json = "1"
```

`mindcore-base`、`mindcore-spi` 与 `mindcore-sqlite` 在 crates.io 上是 `0.1.0`，匹配 `"0.1"` 要求，
因此只需要记录模型与 store 的宿主可以直接从 registry 引入。其余的公开 crate 仍是 `0.0.0` 占位包，
首个受支持的公开集合是 `0.2.0`；当前 workspace 是仅在 Git 提供的预发布版 `0.2.0-alpha.1`。
因此这个示例把整个 family 从 git 的同一个 revision 引入。`MindStore::open` 默认使用单线程的
host services，facade 从不查找 async runtime；自带 executor 的宿主通过 `open_with_services`
提供 `HostServices`，`crates/mindcore-consumer-tests/tests/host_runtime.rs` 就在裸 poll 循环上
驱动一个默认 feature 的 store。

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
的：`mindcore-runtime`、`mindcore-spoke` 与 `mindcore-sqlite` 只在各自的 `serving` feature 下编译它，
默认构建不链接任何 transport，而自行提供 transport、身份、准入与 journal publisher 的嵌入式
宿主会组装同样的表面，无需 daemon。

宿主承担的义务、`ServeFaces` 的字段与实际提供的操作清单见 [docs/serving.md](docs/serving.md)。

## 存储与保证

- **单一嵌入式存储，单一 owner。** `mindcore-sqlite` 通过 `MindStore::open` 在一条连接与一套只追加的
  内嵌 migration 集合上打开该 SQLite 文件，启用 WAL、外键与 busy timeout。一个进程内，同一个
  canonical 文件只有一个 owner：第二次独立打开会回答 `StoreError::AlreadyOpen` 且不触碰该文件，
  store 连接句柄的 clone 共享这一条连接与这个 owner，`close` 释放它之后下一次 `open` 可以重开该
  文件。open lock 是 advisory 的，只覆盖初始化窗口；`MindStore` 不提供跨进程的生命周期互斥，
  因此让两个进程同时使用同一个文件不受支持。store 路径上的符号链接会拒绝而不会被跟随——载体是
  `StoreError::Sqlx` 内的 `InvalidInput` I/O 错误，不是 `StoreError::InvalidInput` 变体——因此它
  的目标与链接不会被当成两个数据库。
- **幂等写入。** 重复的 idempotency key 会重新返回已记录的结果，而不是再次执行；重放读取的是
  receipt，而不是重跑操作。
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
- **每个数据库文件一个进程。** 单 owner 规则是进程内的：库不会检测同一 canonical 文件上的第二个
  进程，这样运行不受支持；daemon 的单实例锁是对端形态保持单进程的方式。
- **workflow 中的知识读取有界。** `recall_context` 的知识读取走有界的 512 行列表：被准入读取
  Knowledge 的调用方在存活 knowledge 行超过 512 行时得到 `InternalError`，而只有 recall 准入的
  调用方仍会收到 knowledge 槽为空的 pack；分页目前不能组合进该 workflow（记录为 `I-000314`）。
- **addon 需要构建，不在发布物里。** `bindings/node` 从 `target/{debug,release}` 或
  `MINDCORE_BINDING_PATH` 指定的路径加载 `libmindcore_binding`；构建命令为
  `cargo build -p mindcore-binding`。
- **nshm 属于未来工作。** `mindcore-nshm` 是提议中的 native module 形态，在当前 HEAD 尚未实现，
  也没有对应 crate；上面的 Node addon 仍然保留，任何 proposed ADR 都尚未生效。

## 贡献与变更日志

贡献约定与本地检查见 [CONTRIBUTING.md](CONTRIBUTING.md)，发布历史见 [CHANGELOG.md](CHANGELOG.md)。
在这个仓库里工作（而不是嵌入这个库）见 [docs/for-agents.md](docs/for-agents.md)，发布步骤见
[docs/releasing.md](docs/releasing.md)。
