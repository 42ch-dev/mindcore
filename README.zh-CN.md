<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-zh-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-zh-light.svg" />
    <img src="docs/assets/hero-zh-light.svg" alt="mindcore：面向 AI Agent 的嵌入式活体心智内核" width="1280" />
  </picture>
</h1>

[![CI](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml/badge.svg)](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust: stable](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![crates.io](https://img.shields.io/crates/v/mindcore-runtime.svg)](https://crates.io/crates/mindcore-runtime)

**面向 AI Agent 的嵌入式活体心智内核。** Mindcore 把一个 Mind 的记忆、知识与认知保存在同一个嵌入式存储的独立记录中，并用确定性的 Write Lint 规则检查外部写入。宿主通过普通调用读写这些记录，每次修订都带有 provenance，语义嵌入则由外层 crate 按需启用。

核心由 Rust 编写，自身不发起任何网络请求。AI 模型调用由宿主负责。

**简体中文** | [English](README.md)

## 什么是 Mind

一个 Mind 就是一个记忆空间，它的 ID 就是空间 ID。`mindcore-runtime` 提供 `Mind` 句柄与 `minds::{create, list, get}` 入口。每个操作都会重新读取实时授权，不缓存任何权限。

`mindcore-base` 定义这些记录类型且不做 I/O，`mindcore-sqlite` 是唯一持久化这些记录的实现。

| 记录 | 形态 | 回答的问题 |
| --- | --- | --- |
| Memory | 经 review 后成为 retained record 的 candidate | agent 听到或观察到了什么？ |
| Knowledge | 带修订号的 scoped `KnowledgeEntry` | agent 为自己采纳了什么，来自哪里？ |
| Cognition | 追加式 carrier 记录推导出的 `MindState` | agent 当前判定什么为真，依据是什么？ |

<p align="center">
  <img src="docs/assets/mind-concept.png" alt="没有 Mindcore 时是一团可变堆叠；使用 Mindcore 后，带 provenance 的显式写入把记忆、知识与认知分开，并输出预算内的 MindFrame。" width="760" />
</p>

读取一条 memory 不会让它变成个人信念。共享源发生变化不会悄悄改写已采纳的条目。只有显式更新 carrier 才会改变当前判断。

## 快速开始

```sh
# Rust host library
cargo add mindcore-runtime

# Standalone CLI and stdio MCP server
cargo install mindcore-cli

# Native Shell / TypeScript module
nsh add mindcore-nshm

# Optional semantic embeddings
cargo add mindcore-embed
nsh add mindcore-embed-nshm

# Optional HTTP System One Judge adapter
cargo add mindcore-judge

# Optional CLI build with HTTP embeddings and the reindex command
# cargo install mindcore-cli --features embed
```

一次构建中的所有 Mindcore crate 必须来自同一来源。稳定构建使用 crates.io 上匹配的已发布版本，构建未发布改动时为整组 crate 使用同一个 Git revision。不要混用 registry 与 Git crate，否则宿主可能加载同一套类型的两份副本。

默认的 `mindcore` 二进制不链接 HTTP 客户端，也不接受任何凭证。连接参数来自 `--authority-root`、`--tenant`、`--principal-id` 和 `--mind-id`，或对应的 `MINDCORE_*` 环境变量。运行 `mindcore --skill` 可打印内嵌的 CLI 与 MCP 规范。

先读[单个 Mind 进程内快速开始](docs/quickstart.md)，再读[概念说明](docs/concepts.md)了解记录模型与 provenance。命令与工具用法见 [CLI 与 stdio MCP 使用指南](docs/cli-mcp.md)。

## 四种接入方式

四种形态都接入同一个内核，并遵守同一条实时授权准入规则。读取任何目标前，Mindcore 会先按实时授权准入 `(principal, Mind)` 组合。跨进程契约是 SPOKE Connect，不包含 HTTP API。

| 形态 | 由谁承载 | 适用对象 |
| --- | --- | --- |
| 进程内 Rust | `mindcore-runtime`（`Mind` 句柄与 `minds::{create, list, get}`） | 把库链接进自身进程的 Rust 宿主 |
| SPOKE 对端 | 通过 Unix socket 监听的 `mindcore-daemon`，或自行组装 `MindcoreServe` 的宿主 | 任意 SPOKE Connect peer |
| 进程内 TSX | `mindcore-nshm`（`"mindcore"` 类型化模块与 `MindHandle`） | 引擎链接 nshm 的 Native Shell 或 TypeScript 宿主 |
| CLI 与 stdio MCP | `mindcore-cli`（`mindcore` 可执行文件） | macOS、Linux 与 Windows 上的编码 agent、shell 和 MCP 客户端 |

Native Shell 模块在自身进程内调用 facade，TSX 只导入 `"mindcore"`。连接 daemon 的 TypeScript 宿主使用 SPOKE 对端形态。四种形态都通过 `mindcore-sqlite` 读写同一个 SQLite 存储。详见[服务对端](docs/serving.md)与 [CLI 与 stdio MCP](docs/cli-mcp.md)。

可选语义嵌入由外层 [mindcore-embed](crates/mindcore-embed/README.md) crate 提供，Native Shell 支持由 [mindcore-embed-nshm](crates/mindcore-embed-nshm/README.md) 提供。可选 HTTP System One 决策模型支持由外层 [mindcore-judge](crates/mindcore-judge/README.md) crate 提供。核心 crate 不依赖这些外层包，并保持零网络。只要 provider、model、模型版本或维度任一不同，嵌入就不会共享已存储的向量行，因为每一行都属于一个确定的 `EmbeddingIdentity`。

## 核心特性

### 语义检索与向量

- **按身份隔离的向量存储。** 可选嵌入写入三个 SQLite 分区：`memory_embedding_vectors` 存记忆记录，`vectors` 存文档小节，`knowledge_vectors` 存知识条目。每行以 `identity_hash` 为键，它是 `provider`、`model`、`model_version` 与 `dim` 组成的规范 JSON 的 SHA-256 摘要。只有身份完全匹配，且记录修订、条目修订或小节指纹仍为最新时，该行才会被使用。写入记忆、知识或文档后的自动向量填充是尽力而为的，失败不会回滚已提交的写入。不同身份的向量行并存，直到某个身份被显式退休。
- **查询排序与如实报告的就绪状态。** `Mind::search` 在绑定了带服务身份的 embedder 且能匹配到向量行时，用倒数排名融合合并词法与向量通道，对已准入的文档小节排序。未绑定 embedder、embedder 没有服务身份，或 embedder 返回 `EmbeddingsUnavailable` 时，它回退到纯词法排序。`Mind::search_with_vector` 直接按调用方提供的 `VectorQuery` 身份排序，不调用宿主 embedder；没有匹配的向量行时回退到纯词法排序。在 `MindFrame` 中，`fact_knowledge` 在有查询向量时用 BM25 加向量倒数排名融合排序，无查询向量时只用 BM25，空查询时按 `entry_id` 顺序排列。`fact_knowledge` 在 `m2` 和 cognition 之后从剩余预算中打包，超出预算的条目会列在 `completeness_flags.truncated` 中。`completeness_flags.retrieval_readiness.vector` 只有在匹配的向量行实际参与排序后才报告 `served`。查询向量匹配不到任何行时报告 `unavailable`。
- **补齐与退休。** `Mind::reindex_vectors` 为存活的文档小节、知识条目和记忆记录补齐缺失的向量，也能补齐不做自动填充的批量文档导入结果。它在事务外按每批 32 条生成嵌入，再在一个事务内写入新鲜行。过期修订会被跳过，其他身份的向量不受影响。没有服务用 embedder 时，它不执行 SQL 或模型调用，直接返回全零报告。`MindcoreSurface::retire_embedding_identity` 在一个事务内删除某个身份在三个分区中的全部行。在 Native Shell 中，`MindHandle.reindexVectors()` 执行相同的补齐，`search(query, limit, vector?)` 可传入显式向量。

具体细节见[概念说明中的搜索一节](docs/concepts.md#search)与[向量存储规范](.agents/specs/data/embedding-vector-store.md)。

### Write Lint

- **确定性规则。** Write Lint 运行 `mindcore_base::write_lint` 中的纯规则，不调用 LLM、网络或文件 I/O。检查项包括密钥泄露、空白或占位内容、正文超过 65,536 字节、非法控制字符、无效 provenance、空壳知识条目、未授权字段，以及缺失或调用方不可读的引用证据。文档没有正文长度上限。
- **写入拒绝。** capture、absorb、记忆记录创建与更新、`knowledge_put`、`review` 中的新覆盖或片段内容、文档写入与导入以及 `cognition_append` 都会运行 Write Lint。违规时写入以 `InvalidInput` 和 `WRITE_LINT_FAILED` 拒绝。标准拒绝中的 `retry_class` 为 `terminal`，`details.violations` 逐项列出 `rule`、`field`、`message` 与 `hint`。错误信息绝不回显密钥。
- **只读预检。** `Mind::lint_write` 返回 `WriteLintReport`，绝不写入数据。CLI `lint-write`、用于 `capture`、`knowledge put`、`cognition append`、`memory update` 和 `source write` 的 `--dry-run` 参数，以及 MCP `mind_lint_write` 运行相同检查且不写入。发现违规时，CLI 预检以退出码 2 结束，MCP 预检返回 `isError: true`，两者都携带 `WRITE_LINT_FAILED`。对管理写入执行 `--dry-run` 仍需 `--allow-admin-writes`，而 `capture --dry-run` 不需要。
- **幂等认知追加。** `Mind::cognition_append` 在单个事务内追加一条经过校验的记录，使用 `expected_carrier_revision` 做版本检查并要求 `idempotency_key`，同时检查引用证据存在且可读。相同幂等键重放时，在 lint 或参数校验之前就返回之前的 receipt。它不会自动填充向量。

### CLI 与 stdio MCP 工具分层

- **默认最小权限工具。** 默认二进制提供读取、recall、frame、source 与 capture 子命令，以及默认 MCP 工具，包括 `mind_capture`、只读预检 `mind_lint_write`，以及 `escalations list`（`mind_escalations_list`，在实时 `recall` 授权下准入）。每次调用都会检查调用方 principal 的实时 SQLite 授权。
- **按需开启的管理写入。** 管理子命令——包括 `escalations dismiss --escalation-id <ID>`、`retention stats` 与 `retention compact [--now <RFC3339>]`——以及管理 MCP 工具（包括 `mind_review`、`mind_knowledge_put`、`mind_cognition_append`、`mind_escalation_dismiss`、`mind_retention_stats` 和 `mind_retention_compact`）都要求命令行传入 `--allow-admin-writes`。该开关绝不读取环境变量。未传入该开关时，管理 MCP 工具不出现在 `tools/list` 中，调用时返回 `ADMIN_WRITES_DISABLED`。传入 `--json` 后，失败只在 stderr 输出一行 JSON 对象 `{code, message, details}`，stdout 保持为空。
- **按能力门控的 provider 工具。** 默认二进制绝不会声明 `mind_absorb`、`mind_absorb_pending`、`mind_consolidate`、`mind_deliberate` 或 `mind_reindex_vectors`。通过 `MindcoreCliBuilder` 组合的二进制在安装了 `Reasoner` 或 System One `Judge` 时提供 `mind_absorb`、`mind_absorb_pending` 与 `mind_consolidate`（`.judge(...)` 可解锁非生成式判断腿，在缺少 `Reasoner` 时挂起生成式或不确定项），且仅在安装了 `Reasoner` 并启用 `deliberation` Cargo feature 时提供 `mind_deliberate`。`absorb-pending`/`mind_absorb_pending` 接受 `--cursor`/`cursor` 与 `--skip-escalated`/`skip_escalated`，并在仍有待处理候选时返回 `next_cursor`。`mind_consolidate` 针对单个 subject 把稳定的 Memory 记录显式沉淀为 Knowledge 与 Cognition（参数为 `subject`、可选 `context`、范围 `1..=256` 的 `max_records`、取值 `knowledge`/`cognition`/`both` 的 `target`、可选 `cursor`，以及必填的 `idempotency_key`），返回包含 `next_cursor` 的 `ConsolidateReport` 形状；对应的 CLI 子命令 `consolidate` 接受 `--cursor <CURSOR>`。`deliberate`/`mind_deliberate` 接受 `--idempotency-key <KEY>`/`idempotency_key`，相同键重放已记录结果且不再调用 provider，同一键下请求变化则拒绝 `IDEMPOTENCY_CONFLICT`。`mind_reindex_vectors` 仅限管理端调用，只在编译了 `embed` feature 且配置了 embedder 时出现。未配置对应能力的工具不会出现在 `tools/list` 中，调用时按未知工具拒绝。安装了 `Reasoner` 时，服务清单会声明 `tools.mindcore.absorb_pending` 与 `tools.mindcore.consolidate`；未安装 Reasoner 的默认服务面不包含两者。组合二进制默认沿用运行时的 `BoundedAutoPolicy` 自动结算；`.human_review_policy()` 让结算等待人工审阅，`.prompt_extension(...)` 追加一个 Layer 3 提示词模块。省略 `--journal-dir` 时，`absorb` 以纯 SQLite 结算新候选，`absorb-pending` 逐候选结算——每个候选的判定在各自的写入边界事务中结算，不是整轮扫描共用一个事务；配置 `--journal-dir` 后两者仍走两阶段 journal publisher 路径。`mind_consolidate`/`consolidate` 逐项通过公共写入边界（`knowledge_put`、`knowledge_supersede`、`cognition_append`）结算并记录顶层 receipt，在未绑定 journal publisher 的 `shared_sqlite` 下只接受 `cognition` 目标（`knowledge`/`both` 需要 `read_write`）。
- **可选 `embed` feature 与内嵌 `--skill`。** `mindcore-cli` 的 `embed` Cargo feature 默认关闭，因此默认构建不链接 HTTP 客户端。使用 `--features embed` 构建会加入 `reindex` 命令和非凭证参数 `--embed-endpoint` 与 `--embed-model`，或使用 `MINDCORE_EMBED_ENDPOINT` 与 `MINDCORE_EMBED_MODEL`。它不接受 API key。只设置两者之一会返回 `INVALID_INPUT`。`mindcore --skill` 打印内嵌的 `SKILL.md`，并仅根据配置为已安装的 `Reasoner`、deliberation 支持和已配置的 embedder 追加说明段落，不做任何网络请求。

标志、退出码与组合示例见 [CLI 与 stdio MCP 使用指南](docs/cli-mcp.md) 和 [Mindcore CLI 规范](.agents/specs/applications/mindcore-cli.md)。

### Native Shell Reasoner 桥接

- **`MindHandle` 上的拉取式方法组。** JavaScript 和 TypeScript 宿主可以在宿主语言中直接回答 `Reasoner` 提示，无需在 Rust 侧注入 provider。默认的 `mindcore-nshm` 构建包含 `absorbStep`/`absorbAnswer`、`absorbPending`/`absorbPendingStep`/`absorbPendingAnswer`、`consolidate`/`consolidateStep`/`consolidateAnswer`，以及 `listEscalations`/`dismissEscalation`。`CognitiveTaskKind::Consolidate` 的 wire 名称为 `"consolidate"`，`promptExtensions` 的 `taskKinds` 与其他任务类型一样接受该值。启用 `deliberation` Cargo feature 会额外提供带各自 DTO 的 `deliberate`、`deliberateStep` 与 `deliberateAnswer`。`MindcoreClient::set_providers` 是默认构建也提供的仅限 Rust 接缝，绝不会进入 TypeScript 声明；`fixtures/native-shell-consumer/nsh.json` 保持启用默认 features。
- **结算策略与提示词扩展。** `OpenClientOptions.settlementPolicy` 默认为 `"bounded_auto"`，接受 `"human_review"` 让候选保持 `Pending`；`promptExtensions` 向客户端打开的每个句柄附加 Layer 3 `PromptExtensionInput` 模块（`{ id, title, content, taskKinds? }`）。`absorbPendingStep` 以 `{ items, hasMore, nextCursor? }` 结束，每项包含 `candidateId`、`outcome` 和可选的 `escalation: { candidateId, rationale, citedRecordIds }`；`absorbPending` 接受可选的 `cursor` 与 `skipEscalated`，`consolidate` 接受可选的 `cursor` 并在 `hasMore` 为真时返回 `nextCursor`。启用 `deliberation` 时，`deliberate` 接受可选的 `idempotencyKey`，以零额外 provider 调用重放已记录结果。`listEscalations()` 列出该 Mind 的持久升级标记，`dismissEscalation(escalationId)` 关闭其中一个。
- **拉取式 step 与 answer 循环。** `step` 调用返回的 Promise 会解析为 `kind` 为 `"needs"` 且带 `request` 的对象，`request` 包含 `callId`、`taskKind`、`systemPrompt`、`userPayload` 和 `outputSchema`；也可能直接解析为 `kind` 为 `"finished"` 的对象。`taskKind` 对两个 absorb 工作流为 `"absorb"`，对 consolidation 为 `"consolidate"`，对 deliberation 为 `"deliberate"`。收到 `"needs"` 步骤时，宿主生成判定结果，并携带该 `callId` 调用 `absorbAnswer`、`absorbPendingAnswer`、`consolidateAnswer` 或 `deliberateAnswer`。`"finished"` 步骤在成功时携带 `result`，在工作流失败、权限拒绝或取消时携带 `error`。这些终止错误作为返回值解析，不会导致 Promise 进入拒绝状态。
- **运行限制与取消。** 每个句柄同时只能有一个进行中的桥接运行，且 `step` 要求独占的 `read_write` 写者。上一个运行未结束时启动新运行会失败，返回 `INVALID_INPUT`，`details.reason` 为 `REASONER_RUN_IN_PROGRESS`。没有待处理调用或 `callId` 不匹配时，`answer` 会失败并返回 `NO_PENDING_REASONER_CALL` 或 `REASONER_CALL_MISMATCH`，不影响正在进行的运行；若 `*Answer` 调用对应的活动运行属于另一工作流类型，则以 `details.reason` `REASONER_RUN_MISMATCH` 失败，不结算也不丢弃待处理调用，该调用仍可由匹配的方法回答。关闭或丢弃句柄会取消待处理的运行并返回 `REASONER_CANCELLED`。

DTO 形状与错误原因见[拉取式 Reasoner 桥接规范](.agents/specs/architecture/native-shell-module.md#the-pull-based-reasoner-bridge)。

## 存储与保证

- 每个数据库只有一个 `ReadWrite` 写者，支持无限 `ReadOnly` 读者，并在 `SharedSqlite` 下支持并发 SQLite 写入。
- 带 key 的写入是幂等的并返回 receipt。Knowledge 更新使用 `expected_base_revision` 做 compare-and-swap。
- provenance 锚点沿 retirement chain 解析，被采纳的副本指向存活的目标条目与修订。
- migration 只追加且不可变。`open` 拒绝更新、分叉、无法识别或未完成的 schema，且不改动数据库字节。
- knowledge、SPOKE 与 deliberation 三层作为 `mindcore-runtime` 的增量 Cargo feature 发布。默认构建不链接任何 transport。
- 嵌入与 Judge 所需的 HTTP/TLS 传输只存在于外层 `mindcore-embed` 与 `mindcore-judge` 适配器中，不会进入核心 crate 的依赖闭包。

完整 `open` 矩阵见[存储兼容性](docs/storage-compatibility.md)，版本策略见 [SemVer 与存储兼容性策略](docs/semver.md)。

Mindcore 只暴露 Mind 层操作。它不包含 HTTP listener，不在存储之间搬迁数据，也不提供升级工具。

## 面向 AI Agent

- [llms.txt](llms.txt) 为消费型 Agent 路由到快速开始、概念说明、语义检索、Write Lint、CLI 与 MCP 工具、存储兼容性与 crate README，为仓库贡献型 Agent 路由到 for-agents、specs 与 ADRs。
- `mindcore --skill` 从已安装的二进制打印内嵌的 CLI 与 MCP 规范，并仅根据配置追加能力说明段落，不做任何网络请求。
- [docs/for-agents.md](docs/for-agents.md) 说明仓库布局、本地检查与公开 API 不变量。规范性契约在 [.agents/specs/](.agents/specs/README.md)，决策记录在 [.agents/adr/](.agents/adr/README.md)。

## 贡献

本地检查与约定见 [CONTRIBUTING.md](CONTRIBUTING.md)，发布历史见 [CHANGELOG.md](CHANGELOG.md)，发布步骤见[发布到 crates.io](docs/releasing.md)。
