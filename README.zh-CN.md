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

**面向 AI Agent 的嵌入式活体心智内核。** Mindcore 把一个 Mind 的记忆、知识与认知保存在同一个嵌入式存储的独立记录中，并通过普通调用读写。

一个面向需要 Mind 的应用的零网络 Rust 内核，支持宿主注入 AI 回调，并在每次修订后保留 provenance。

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
# Rust 宿主库
cargo add mindcore-runtime

# 独立 CLI 与 stdio MCP 服务
cargo install mindcore-cli

# Rust 宿主的可选语义嵌入
cargo add mindcore-embed

# Native Shell / TypeScript 模块
nsh add mindcore-nshm

# 可选语义嵌入 Native Shell 模块
nsh add mindcore-embed-nshm
```

整组 Mindcore crate 必须来自同一来源。稳定构建使用 crates.io 上匹配的已发布版本，构建未发布改动时使用同一个 Git revision。不要逐个 crate 混用 registry 与 Git，否则宿主可能加载同一套类型的两份副本。

先读[单个 Mind 进程内快速开始](docs/quickstart.md)，再读[概念说明](docs/concepts.md)了解记录模型与 provenance。

## 四种接入方式

四种形态都通向同一个内核，并遵守同一条实时授权准入规则。读取任何目标前，Mindcore 会先按实时授权准入 `(principal, Mind)`。跨进程契约是 SPOKE Connect，不包含 HTTP API。

| 形态 | 由谁承载 | 适用对象 |
| --- | --- | --- |
| 进程内 Rust | `mindcore-runtime`（`Mind` 句柄与 `minds::{create, list, get}`） | 把库链接进自身进程的 Rust 宿主 |
| SPOKE 对端 | 通过 Unix socket 监听的 `mindcore-daemon`，或自行组装 `MindcoreServe` 的宿主 | 任意 SPOKE Connect peer |
| 进程内 TSX | `mindcore-nshm`（带类型的 `"mindcore"` 模块） | 引擎链接 nshm 的 Native Shell 或 TypeScript 宿主 |
| CLI 与 stdio MCP | `mindcore-cli`（`mindcore` 可执行文件） | macOS、Linux、Windows 上的编码 agent、shell 与 MCP 客户端 |

Native Shell 模块在自身进程内调用 facade，TSX 只导入 `"mindcore"`。连接 daemon 的 TypeScript 宿主使用 SPOKE 对端形态。四种形态都通过 `mindcore-sqlite` 读写同一个 SQLite 存储。详见[服务对端](docs/serving.md)与 [CLI 与 stdio MCP](docs/cli-mcp.md)。

可选的语义嵌入由 `mindcore-embed` 在各消费方之间共享：它构建规范的 `EmbeddingIdentity`（不含宿主应用名），并提供分层 Cargo feature：`http`（默认，基于 `ureq` + rustls 的阻塞式 OpenAI 兼容 HTTP）、`local-discover`（默认，显式启用的本机回环 Ollama 与 LM Studio 发现），以及非默认的 `local-embedded` 扩展缝。核心 crate 从不依赖它，并保持零网络。Native Shell 宿主通过 `mindcore-embed-nshm`（`"mindcore-embed"` 模块）使用它；Mind Viewer 现已使用该共享模块，替代其原先私有的 `viewer-embedder`。

## 存储与保证

- 每个数据库只有一个 `ReadWrite` 写者，支持无限 `ReadOnly` 读者，并在 `SharedSqlite` 下支持并发 SQLite 写入。
- 带 key 的写入是幂等的并返回 receipt。Knowledge 更新使用 `expected_base_revision` 做 compare-and-swap。
- provenance 锚点沿 retirement chain 解析，被采纳的副本指向存活的目标条目与修订。
- migration 只追加且不可变。`open` 拒绝更新、分叉、无法识别或未完成的 schema，且不改动数据库字节。
- knowledge、SPOKE 与 deliberation 三层作为 `mindcore-runtime` 的增量 Cargo feature 发布，默认构建不链接任何 transport。
- 嵌入所需的 HTTP/TLS 传输只存在于外层 `mindcore-embed` 适配器中，不会进入核心 crate 的依赖闭包。

完整 `open` 矩阵见[存储兼容性](docs/storage-compatibility.md)，版本策略见 [SemVer 与存储兼容性策略](docs/semver.md)。

Mindcore 只暴露 Mind 层操作。它不包含 HTTP listener，不在存储或 provider 之间搬迁数据，也不提供升级工具。

## 面向 AI Agent

- [llms.txt](llms.txt) 是导航索引，为消费型 Agent 路由到快速开始、概念说明、CLI 与 MCP、存储兼容性与 crate README，为仓库贡献型 Agent 路由到 for-agents、specs 与 ADRs。
- `mindcore --skill` 从已安装的二进制原样打印内嵌的 CLI 与 MCP 规范。
- [docs/for-agents.md](docs/for-agents.md) 说明仓库布局、本地检查与公开 API 不变量。规范性契约在 [.agents/specs/](.agents/specs/README.md)，决策记录在 [.agents/adr/](.agents/adr/README.md)。

## 贡献

本地检查与约定见 [CONTRIBUTING.md](CONTRIBUTING.md)，发布历史见 [CHANGELOG.md](CHANGELOG.md)，发布步骤见[发布到 crates.io](docs/releasing.md)。
