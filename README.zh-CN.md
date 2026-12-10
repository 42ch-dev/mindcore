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
`review` 组合 memory adapter；生命周期操作——`ensure_subject`、`get_subject`、`fence_subject`、
candidate 的发现与 `dismiss_candidate`、record 的 create/get/list/update/promote/delete、
`issue_grant`、`list_grants`、`revoke_grant`，以及 `freeze` 与 `unfreeze`——各自向同一个 adapter
提交一个请求。`knowledge_get`、`knowledge_put` 与 `knowledge_list` 组合 scoped
store；`adopt` 经宿主绑定的 route 复制一条共享源，`write_document` 经 document gate 写入一条
源文档，`search` 只对调用者当前获准的文档排序，`knowledge_list_page` 以 keyset cursor 走过超出
列表 512 行上限的 collection；`cognition_read` 与 `deliberate` 抵达当前判断及其背后的
workflows。没有任何方法替你选择 collection、owner 或视角，也没有任何方法替你选择 subject。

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

`mindcore-base`、`mindcore-spi` 与 `mindcore-sqlite` 在 crates.io 上是 `0.1.0`；这个 workspace 声明的是
尚未发布的 `0.2.0`，因此 `"0.1"` 要求匹配的是已发布的版本；只需要记录模型与 store 的宿主可以直接从
registry 引入。`mindcore-knowledge`、`mindcore-spoke` 与 `mindcore-runtime` 是公开 crate，但名称仅由 `0.0.0` 占位包
占用——那是名称保留，不是受支持的实现——首个受支持的公开集合是 `0.2.0`。在那之前推荐从 git 引入，因此
这个示例把整个 family 从本仓库的同一个 revision 引入——把 registry 的 `mindcore-base` 与 git 的
`mindcore-runtime` 混用会得到同一套类型的两份副本。

```rust
use mindcore_base::boundary::CallerId;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{Capture, MemorySubjectsEnsureRequest, Mind};
use mindcore_sqlite::MindStore;
use serde_json::json;
use spoke_operations::SpokeResult;

/// facade 用拒绝值而不是 panic 回答；宿主把它映射出来并保留 code。
fn ok<T>(result: SpokeResult<T>) -> Result<T, Box<dyn std::error::Error>> {
    match result {
        SpokeResult::Ok(value) => Ok(value),
        SpokeResult::Reject(reject) => Err(format!("{}: {}", reject.code, reject.message).into()),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = MindStore::open(std::path::Path::new("mind.db")).await?;
    let caller = CallerId::new("caller_wren");

    let row = ok(minds::create(&store, &CreateMind {
        mind_id: None,
        display_name: Some("Wren".to_string()),
        owner: caller.clone(),
    }).await)?;
    let mind = ok(Mind::open(&store, &caller, &row.id).await)?;

    // memory 写操作所需的 subject 由调用方自己指定：`ensure_subject` 注册它（已存在时回答
    // `created: false`）。`capture` 对没人注册过的 subject 回答 NOT_FOUND。
    let subject: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": row.id.as_str(),
        "subject_id": "wren",
    }))?;
    ok(mind.ensure_subject(&subject).await)?;

    // capture 必须声明来源锚点：生产边界会拒绝没有锚点的 capture。
    let text = "the north gate was closed at dusk";
    let content = json!({ "text": text });
    let extensions = json!({
        "mindcore": { "source_id": "docs/north-gate", "quote_span": { "start": 0, "end": text.len() } },
    });
    ok(mind.capture(&Capture {
        subject: "wren",
        context: None,
        content: &content,
        occurred_at: None,
        kind_hint: None,
        idempotency_key: "capture-north-gate",
        extensions: Some(&extensions),
    }).await)?;

    Ok(())
}
```

`MindStore::open` 默认使用单线程的 host services，facade 从不查找 runtime：上面的 `tokio` 只是
本示例在宿主侧选用的 driver，用 `#[tokio::main]` 来方便地轮询 future。自带 executor 的宿主通过
`open_with_services` 提供 `HostServices`；纯同步宿主可以自行驱动同一批 future，
`crates/mindcore-consumer-tests/tests/host_runtime.rs` 证明了这一点——它在裸 poll 循环上打开、写入、
读取、关闭并重开一个默认 feature 的 store，并在完全没有 runtime 的情况下跑通一次 workflow deadline：

```sh
cargo test --locked -p mindcore-consumer-tests --test host_runtime
```

facade 路径——创建 Mind、capture、review、recall、写入 carrier 并读取推导出的 judgment，以及在
宿主提供 reasoner 时 deliberate——见 [docs/quickstart.md](docs/quickstart.md)。完整的记录故事——
采纳、怀疑、证据、共享变更、重新打开以及各种拒绝——由仓库 example 断言：

```sh
cargo run --locked -p mindcore-sqlite --example iteration_01
```

记录模型、修订规则与 provenance 见 [docs/concepts.md](docs/concepts.md)。

## 源文档导入与生产运行

同一个 handle 接纳一批源文档，并在其上记录一次生产运行。

`import_documents` 让每个源文档走既有的 document gate：整批在 gate 的唯一决策点之前完成校验与声明，因此
非法批次不会发布任何文档；同一身份与同一字节的重放从同一份 receipt 解析。每个被接纳的文档回答它所提交的
固定 `(entry_id, version, commit, digest)`，`read_document` 返回该版本的精确 UTF-8 字节——存储形式是规范化
的 source envelope，因此纯文本、CRLF、fence 文本与非 ASCII 内容都原样返回。

导入是**只创建**语义。`correction_round` 改变的是请求身份，不是版本栅栏：facade 始终以 `base: None`
写入，因此新的 batch 或 round 无法覆盖已被占用的 `entry_id`——store 会拒绝这次创建，并保留原有版本。
重放某个源文档要重发*原始*的 `batch_id`、`correction_round` 与字节；要替换内容，则选择一个尚无人占用的 id。

以下四种状态是一次导入调用可能得到的回答，主机应分别处理：

- **已提交**——每个源文档都能按其固定版本读回，无事可做。
- **终态不完整**——gate 落定的 receipt 中至少有一个目标未发布。已发布的文档保持已发布，未发布的文档不存在，
  后续每次读取都仍是不完整。同身份重放不会重新发布任何东西。
- **进行中或不确定**——仍有活跃尝试可能发布该请求，或已决策的批次尚未落定。稍后重试；不要换新身份重发。
- **已提交但不可读**——gate receipt 与 Git head 都在，但它的 disclosure 行没写进去，于是 receipt 说已提交而
  `read_document` 回答 `NotFound`。用完全相同的原始导入身份与字节重放就是修复路径：gate 的重放会在同一个已
  提交答案上重跑它的 metadata 步骤，随后 `read_document` 即可读回该固定版本。它不会重新发布，也不会新增版本。
  该修复是**尽力而为**的：无论该行是否写成功，重放都回答同一份已提交 receipt，因此再次重放仍可能返回
  `Committed`，而 `read_document`/`start_ingest` 依旧回答 `NotFound`。继续之前必须先确认同一批固定版本确实能
  读回；若仍不可读，停止并上报——不要换新身份重发，也不要把 `Committed` 当作文档可读的证明。

`start_ingest` 只在导入所命名的 gate receipt 被重新读出、且该导入**完整有序**的已提交结果列表与运行声明的源
文档一一对应、每个源文档都在其声明版本上被读回并校验 digest 之后才记录运行——同一 receipt 的缩短、乱序、
多余或改目标的投影都会在任何行写入之前被拒绝。它固定的 manifest——intent、subject、methodology 版本、
extractor 与 reviewer 的 binding 描述符、settlement policy、并发上限、chunk 版本以及每个源文档的 id、版本与
digest——不会被重写：同一个 run id 与同一份 manifest 回答已记录的运行，不同的 manifest 以
`IDEMPOTENCY_CONFLICT` 拒绝且不做任何改动。`ingest_status` 与 `resume_ingest` 按 ordinal 顺序读回某个调用者
的一次运行及其 chunks；`resume_ingest` 重新读取 receipt，而不是从 journal 状态推断成功。

运行在内置的 `mindcore-source-memory-v1` methodology 下执行。宿主通过 `with_ingest_providers` 绑定 extractor
与 reviewer 两个 reasoner 以及 settlement policy；它们实现的 trait 类型由 `mindcore-runtime` 重新导出，因此
宿主只依赖这一个 crate 即可编译。每个 chunk 的提取与审查都在任何存储事务之外进行，被接受或修订的 claim 走既有
的 capture 与 review 边界落定。持久化的 report 为每个 proposal 记账——已提交的 record id、reviewer 的决策与
理由，或 rejected、pending、failed 的具体原因。只有当每个 chunk 与 proposal 都是终态时运行才是 `completed`；
混合或未决的工作报告为 `partial` 或 `failed`。未绑定 provider 的 handle、被重新绑定的描述符或缺少
journal publisher 会拒绝仍有工作的运行，且发生在第一次模型调用之前：全新启动会把它刚记录的运行留在
`declared` 且未推进，恢复则让运行保持原样。若运行的每个 chunk 都已是终态、只是从未写入 report，则在不绑定
上述任何协作者的情况下由 journal 持久化该 report。不支持的 methodology 会在写入任何运行行之前被拒绝：
全新启动不记录任何运行；恢复一份在不支持的 methodology 下记录的运行，会在任何模型调用之前被拒绝并让该
运行保持原样。

重新打开之后，`resume_ingest` 继续同一次运行：已完成的 extractor 与 reviewer checkpoint 会被重新校验而不是
再次调用，不确定的 settlement 复用其稳定的 receipt 身份，因此不会重复产生 Memory。产出的 record 通过 `recall`
与 record read 消费。`cognition_read` 仍是独立的 Knowledge carrier 读取；生产不会把 Memory 投影进它。

因为一次运行只由一份完全提交的 receipt 播种，**终态不完整**的导入既不能用其已发布子集播种运行，也不能把两次
独立导入合并成一次运行：`start_ingest` 只接受一份 receipt 的完整有序结果。要继续 gate 留下的不完整语料，需要
本切片未提供的批量对账步骤。`resume_ingest` 不写入任何文档版本，也不会重复产生 Memory；它会更新运行与 chunk
的 checkpoint、settlement 状态以及持久化的 report。它调用的 receipt 解析器在只有 Git 决策或 head 见证持久化
时，仍可能修复它自己的 receipt 行。

chunk 是确定且无损的。`utf8-lines-v1` 在 4096 字节窗口内遇到第一个换行处结束一个 chunk（换行留在该 chunk
内），更长的行则在上界之前最后一个 code point 边界处切分，每个 span 用 BLAKE3 计算 digest；按序拼接的 chunk
字节可以无缝隙、无重叠地重建精确的已存源字节，每个 `chunk_id` 由文档、版本、ordinal、span 与 digest 推导。

源文档旅程、material-to-Mind 生产旅程、Memory 生命周期旅程、知识旅程与整个 MVP 旅程都由库外的 crate
断言，它只依赖 `mindcore-runtime`，不接触其下任何一层：

```sh
cargo test --locked -p mindcore-consumer-tests --test source_ingest
cargo test --locked -p mindcore-consumer-tests --test material_to_mind
cargo test --locked -p mindcore-consumer-tests --test memory_lifecycle
cargo test --locked -p mindcore-consumer-tests --test knowledge_journey
cargo test --locked -p mindcore-consumer-tests --test consumer_mvp
```

`consumer_mvp` 是验收旅程：冷重开之后走完所有 owner 命名能力——registry、源文档与持久化
report、candidate/subject/record/grant/freeze 生命周期、adoption、文档搜索、`recall_context`、
`absorb`（settle、pending、replay 与 revalidation）、`deliberate`，以及既有的
capture/review/recall/cognition_read/knowledge get/put/list 表面——最后再证明 513+ 存活
knowledge 行的 exact-once 分页。`recall_context` 的知识读取走有界的 512 行列表，因此旅程在
513 行阶段之前执行它：被准入读取 Knowledge 的调用方在存活 knowledge 行超过 512 行时得到
`InternalError`，而只有 recall 准入的调用方仍会收到 knowledge 槽为空的 pack；分页目前不能组合进
该 workflow（记录为 `I-000314`）。

## 服务对端

`mindcore-daemon` 是对端形态的参考宿主：一个进程、一个 store 文件、一个 Unix socket。它的 TOML
配置指明 store、socket、responder 的 seed 文件、journal 目录、准入的对端（每个 `public_key` 映射到
一个 `principal`）以及唯一一条 adoption 路径；每张表都拒绝未知键，所以拼错是启动失败，而不是被静默
忽略的设置。它在打开 store 之前先取单实例锁，因此一个数据库文件只由一个进程服务；收到 `SIGTERM`
或 `SIGINT` 时它做 drain，而不是丢掉存活中的 responder。同一 store 上的第二个实例以退出码 2 结束。

```sh
cargo run --locked -p mindcore-daemon -- --config daemon.toml
```

它实际提供的是 `mindcore-runtime` 的表面。`MindcoreServe` 把 workflow engine、路由后的 knowledge
face、宿主的 memory service 以及可选的 history 与 adoption face 组装成 `MindcoreSurface`：构建
`ConnectResponder` 所需的 ports、manifest 与 handlers。对外声明的 `capabilities` 与 `tools` 由实际
提供的能力推导，而不是来自宿主传入的字符串；runtime 也拒绝替宿主臆造只有宿主才能决定的东西——
transport、身份、准入与 journal publisher。提供同样东西的嵌入式宿主自行构建 responder，无需 daemon。

Connect 表面是 opt-in 的，不在默认构建里。`mindcore-runtime`、`mindcore-spoke` 与
`mindcore-sqlite` 只在各自的 `serving` feature 下编译它，默认闭包不链接 `spoke-connect` 与
`libp2p`，而 `mindcore-daemon` 在三个 crate 上都启用了该 feature。只调用 facade 的宿主保留默认
feature，不编译任何 transport；要服务对端的宿主自行选用 `serving`，并自己提供 transport、身份、
准入与 publisher。

宿主承担的义务、`ServeFaces` 的字段与实际提供的操作清单见 [docs/serving.md](docs/serving.md)。

## 存储与保证

- **单一嵌入式存储，单一 owner。** `mindcore-sqlite` 通过 `MindStore::open` 在一条连接与一套只追加的
  内嵌 migration 集合上打开该 SQLite 文件，启用 WAL、外键与 busy timeout。一个进程内，同一个 canonical
  文件只有一个 owner：第二次独立打开会回答 `StoreError::AlreadyOpen` 且不触碰该文件，store 连接句柄的
  clone 共享这一条连接与这个 owner，`close` 释放它之后下一次 `open` 可以重开该文件。open lock 是
  advisory 的，只覆盖初始化窗口：协作的打开者在这一窗口内串行完成分类与 migration，它不是生命周期锁；
  `MindStore` 不提供跨进程的生命周期互斥——单 owner 规则只在进程内生效。store 路径上的符号链接会以
  `InvalidInput` 拒绝而不会被跟随，因此它的目标与链接不会被当成两个数据库。daemon 有自己的单实例锁；
  让两个进程同时使用同一个文件不受支持。
- **幂等写入。** 重复的 idempotency key 会重新返回已记录的结果，而不是再次执行；重放读取的是
  receipt，而不是重跑操作。
- **条件修订。** `expected_base_revision` 让每次 knowledge 更新成为 compare-and-swap，拒绝不会改动
  该行。
- **可解析的 provenance。** 被采纳的副本锚定到来源的 scope、entry 与 revision，并沿来源的
  retirement chain 解析，因此它命名的是存活终端，而不是已退休的中间跳。
- **不可变的 migration。** 已发布的 migration 文件永不改变——lock 记录其 sha256——新 schema 以新增
  文件追加。打开时会取 store 根目录的锁，并在同一条连接上完成 catalog 快照、WAL 与 migration，协作的
  打开者因此串行。已应用集合是内嵌集合前缀的数据库可以重开并应用追加文件；更新、分叉、无法识别或
  未完成的 schema 会按类型拒绝，主数据库与仍待检查点的 `-wal` 字节保持不变，绝不重建或转换。降级不是
  恢复手段：更新的 store 需要内嵌全部已应用版本号的构建；checksum 冲突只在某构建内嵌该版本文件的校验和
  与记录完全一致时才能打开；gap 会被内嵌集合仍包含该缺失版本的构建拒绝（含仍包含它的 producer）；内嵌集合以
  已观测已应用版本为前缀且校验和一致的构建可以打开；dirty 状态同样需要已知良好副本或修复。

`open` 接受与拒绝哪些数据库见[存储兼容性](docs/storage-compatibility.md)；其背后的版本策略见
[SemVer](docs/semver.md)。

## 状态与边界

- **只到 Mind 层。** facade 与 served surface 只暴露 Mind 层操作。其下的 space 层能力属于尚未暴露
  的高级表面，尚未按 Mind 提供的操作也不会被组合。
- **没有 HTTP 表面。** 本仓库不含任何 HTTP listener、route 或 request type；跨进程契约是
  SPOKE Connect。
- **尚无数据搬迁。** 把既有 store 或 provider 迁入 Mindcore 尚未实现，也没有升级工具。
- **每个数据库文件一个进程。** 单 owner 规则是进程内的：库不会检测同一 canonical 文件上的第二个进程，
  这样运行不受支持；daemon 的单实例锁是对端形态保持单进程的方式。
- **addon 需要构建，不在发布物里。** `bindings/node` 从 `target/{debug,release}` 或
  `MINDCORE_BINDING_PATH` 指定的路径加载 `libmindcore_binding`；构建命令为
  `cargo build -p mindcore-binding`。
- **nshm 属于未来工作。** `mindcore-nshm` 是提议中的 native module 形态，在当前 HEAD 尚未实现，
  也没有对应 crate；上面的 Node addon 仍然保留，任何 proposed ADR 都尚未生效。

## 贡献与变更日志

贡献约定与本地检查见 [CONTRIBUTING.md](CONTRIBUTING.md)，发布历史见 [CHANGELOG.md](CHANGELOG.md)。
在这个仓库里工作（而不是嵌入这个库）见 [docs/for-agents.md](docs/for-agents.md)，发布步骤见
[docs/releasing.md](docs/releasing.md)。
