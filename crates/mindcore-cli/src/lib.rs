pub mod app;
pub mod cli;
pub mod context;
pub mod error;
pub mod mcp;
pub mod meta;
pub mod ops;

pub use app::{CustomTool, CustomToolHandler, MindcoreApp, MindcoreCliBuilder};
pub use context::RuntimeComposition;

use std::io::{self, Write};
use std::path::Path;

use mindcore_runtime::{
    KnowledgeAdoptRequest, KnowledgeEntry, MemoryCandidatesReviewDecision, WriteLintRequest,
};
use serde_json::{json, Value};

use crate::cli::{
    CandidatesCommand, CognitionCommand, Command, EscalationsCommand, GrantCommand,
    KnowledgeCommand, LintWriteArg, MemoryCommand, MindCommand, RetentionCommand, SourceCommand,
    SubjectCommand,
};
use crate::context::{block_on, open_mind_with, open_store_with, MindConfig, TenantConfig};
use crate::error::CliError;
use crate::meta::ENV_MIND_ID;
use crate::ops::{
    AbsorbPendingParams, AutoPromoteContext, CandidatesListParams, CaptureParams,
    ConsolidateParams, FrameParams, GrantIssueParams, GrantListParams, InitParams,
    RecallContextParams, RecallParams, SourceWriteParams, WriteReceiptParams,
};

/// Execute the default provider-free `mindcore` CLI against process arguments and return the
/// process exit code.
///
/// For a composed binary, use [`MindcoreCliBuilder`] / [`MindcoreApp`].
pub fn run() -> i32 {
    MindcoreCliBuilder::new().build().run()
}

pub(crate) fn execute_command_with(
    conn: &cli::ConnectionArgs,
    command: Command,
    app: &MindcoreApp,
) -> Result<Value, CliError> {
    // Enforce --allow-admin-writes and installed capabilities before opening the authority so
    // unprivileged or uninstalled calls fail fast.
    match &command {
        Command::Mcp => return Err(CliError::mcp_requires_serve_stdio()),
        Command::Absorb { .. } if !app.installed_absorb() => {
            return Err(CliError::capability_unavailable("absorb"));
        }
        Command::AbsorbPending { .. } if !app.installed_absorb() => {
            return Err(CliError::capability_unavailable("absorb-pending"));
        }
        Command::Consolidate { .. } if !app.installed_absorb() => {
            return Err(CliError::capability_unavailable("consolidate"));
        }
        #[cfg(feature = "deliberation")]
        Command::Deliberate { .. } if !app.installed_deliberate() => {
            return Err(CliError::capability_unavailable("deliberate"));
        }
        #[cfg(feature = "embed")]
        Command::Reindex if !app.installed_reindex() => {
            return Err(CliError::capability_unavailable("reindex"));
        }
        #[cfg(feature = "embed")]
        Command::Reindex if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("reindex"));
        }
        Command::Escalations {
            command: EscalationsCommand::Dismiss { .. },
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("escalations dismiss"));
        }
        Command::Retention { .. } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("retention"));
        }
        Command::Review { .. } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("review"));
        }
        Command::Adopt { .. } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("adopt"));
        }
        Command::WriteReceipt { .. } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("write-receipt"));
        }
        Command::Cognition {
            command: Some(CognitionCommand::Append { .. }),
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("cognition append"));
        }
        Command::Knowledge {
            command: KnowledgeCommand::Put { .. },
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("knowledge put"));
        }
        Command::Knowledge {
            command: KnowledgeCommand::Supersede { .. },
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("knowledge supersede"));
        }
        Command::Knowledge {
            command: KnowledgeCommand::Revoke { .. },
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("knowledge revoke"));
        }
        Command::Memory {
            command: MemoryCommand::Update { .. },
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("memory update"));
        }
        Command::Memory {
            command: MemoryCommand::Delete { .. },
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("memory delete"));
        }
        Command::Source {
            command: SourceCommand::Write { .. },
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("source write"));
        }
        Command::Source {
            command: SourceCommand::Import { .. },
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("source import"));
        }
        Command::Grant {
            command: GrantCommand::Issue { .. },
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("grant issue"));
        }
        Command::Grant {
            command: GrantCommand::Revoke { .. },
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("grant revoke"));
        }
        Command::Capture {
            auto_promote: true,
            dry_run: false,
            ..
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("capture --auto-promote"));
        }
        _ => {}
    }

    // Bootstrap does not require a pre-existing authority, Mind, or subject.
    if let Command::Init {
        display_name,
        subject,
    } = command
    {
        return block_on(Box::pin(ops::init(
            conn,
            app.runtime(),
            InitParams {
                display_name: display_name.as_deref(),
                subject: &subject,
                mode: conn.mode.as_str(),
                server_name: app.server_name(),
                command: app.mcp_command(),
            },
        )));
    }

    // Tenant-level lifecycle commands do not require a pre-existing `--mind-id`.
    if let Command::Mind { command: mind_cmd } = command {
        let tenant_cfg = TenantConfig::from_args(conn)?;
        return block_on(Box::pin(async {
            let opened = open_store_with(&tenant_cfg, app.runtime()).await?;
            let result = async {
                match mind_cmd {
                    MindCommand::Create { display_name } => {
                        ops::mind_create(&opened, conn.mind_id.as_deref(), display_name.as_deref())
                            .await
                    }
                    MindCommand::List => ops::mind_list(&opened).await,
                    MindCommand::Get => {
                        let mind_id = conn.mind_id.as_deref().ok_or_else(|| {
                            CliError::invalid_input(format!(
                                "missing required --mind-id (or {ENV_MIND_ID})"
                            ))
                        })?;
                        ops::mind_get(&opened, mind_id).await
                    }
                }
            }
            .await;
            opened.close().await;
            result
        }));
    }

    let config = MindConfig::from_args(conn)?;
    block_on(Box::pin(async {
        let opened = open_mind_with(&config, app.runtime()).await?;
        let mind = &opened.mind;
        let result = async {
            match command {
                Command::Init { .. } => unreachable!("handled above"),
                Command::Mind { .. } => unreachable!("handled above"),
                Command::Subject { command } => match command {
                    SubjectCommand::Ensure {
                        subject,
                        kind_ns,
                        kind_id,
                    } => {
                        ops::subject_ensure(mind, &subject, kind_ns.as_deref(), kind_id.as_deref())
                            .await
                    }
                },
                Command::Grant { command } => match command {
                    GrantCommand::Issue {
                        grantee,
                        capabilities,
                        subject,
                        context_ids,
                        shared_access,
                        expires_at,
                        idempotency_key,
                    } => {
                        let expires_at = match expires_at.as_deref() {
                            Some(raw) => Some(ops::parse_rfc3339(raw, "expires_at")?),
                            None => None,
                        };
                        ops::grant_issue(
                            mind,
                            config.allow_admin_writes,
                            GrantIssueParams {
                                grantee: &grantee,
                                capabilities: &capabilities,
                                subject: subject.as_deref(),
                                context_ids: &context_ids,
                                shared_access,
                                expires_at,
                                idempotency_key: &idempotency_key,
                            },
                        )
                        .await
                    }
                    GrantCommand::Revoke {
                        grant_id,
                        expected_revision,
                        idempotency_key,
                    } => {
                        ops::grant_revoke(
                            mind,
                            config.allow_admin_writes,
                            &grant_id,
                            expected_revision,
                            &idempotency_key,
                        )
                        .await
                    }
                    GrantCommand::List {
                        grantee,
                        subject,
                        limit,
                        cursor,
                    } => {
                        ops::grant_list(
                            mind,
                            GrantListParams {
                                grantee: grantee.as_deref(),
                                subject: subject.as_deref(),
                                limit,
                                cursor: cursor.as_deref(),
                            },
                        )
                        .await
                    }
                },
                Command::Candidates { command } => match command {
                    CandidatesCommand::List {
                        subject,
                        status,
                        limit,
                        cursor,
                    } => {
                        ops::candidates_list(
                            mind,
                            CandidatesListParams {
                                subject: &subject,
                                status,
                                limit,
                                cursor: cursor.as_deref(),
                            },
                        )
                        .await
                    }
                },
                Command::Memory { command } => match command {
                    MemoryCommand::Update {
                        record_id,
                        expected_revision,
                        idempotency_key,
                        content_json,
                        file,
                        dry_run,
                    } => {
                        let raw = read_json_input(
                            content_json.as_deref(),
                            file.as_deref(),
                            "--content-json / --file",
                        )?;
                        let content = ops::parse_json_object(&raw, "--content-json / --file")?;
                        if dry_run {
                            ops::lint_write(
                                mind,
                                WriteLintRequest::Memory {
                                    subject: String::new(),
                                    context: None,
                                    content,
                                    extensions: None,
                                },
                            )
                            .await
                        } else {
                            ops::memory_update(
                                mind,
                                config.allow_admin_writes,
                                &record_id,
                                expected_revision,
                                &idempotency_key,
                                content,
                            )
                            .await
                        }
                    }
                    MemoryCommand::Delete {
                        record_id,
                        expected_revision,
                        idempotency_key,
                        reason,
                    } => {
                        ops::memory_delete(
                            mind,
                            config.allow_admin_writes,
                            &record_id,
                            expected_revision,
                            &idempotency_key,
                            reason.as_deref(),
                        )
                        .await
                    }
                },
                Command::Frame {
                    request_json,
                    file,
                    subject,
                    counterparty_id,
                    scene_ctx,
                    query,
                    selection,
                    max_items,
                    k,
                    per_document_cap,
                    budget,
                    min_reserve,
                    now,
                    host_ext_json,
                    watermark_json,
                } => {
                    let arguments = if request_json.is_some() || file.is_some() {
                        let raw = read_json_input(
                            request_json.as_deref(),
                            file.as_deref(),
                            "--request-json / --file",
                        )?;
                        ops::parse_json_object(&raw, "--request-json / --file")?
                    } else {
                        let subject = subject.ok_or_else(|| {
                            CliError::invalid_input(
                                "frame requires --subject (or pass --request-json / --file)",
                            )
                        })?;
                        let selection_val = match selection.as_deref() {
                            Some(raw) => ops::parse_json_object(raw, "--selection")?,
                            None => json!({ "mode": "subject_all" }),
                        };
                        let now = match now.as_deref() {
                            Some(raw) => Some(ops::parse_rfc3339(raw, "now")?),
                            None => None,
                        };
                        let host_ext = match host_ext_json.as_deref() {
                            Some(raw) => Some(ops::parse_json_object(raw, "--host-ext-json")?),
                            None => None,
                        };
                        let watermark = match watermark_json.as_deref() {
                            Some(raw) => Some(ops::parse_json_object(raw, "--watermark-json")?),
                            None => None,
                        };
                        ops::build_frame_arguments(
                            mind,
                            FrameParams {
                                subject: &subject,
                                counterparty_id: counterparty_id.as_deref().unwrap_or(""),
                                scene_ctx: scene_ctx.as_deref().unwrap_or(""),
                                query: query.as_deref().unwrap_or(""),
                                selection: selection_val,
                                max_items: max_items.unwrap_or(20),
                                k: k.unwrap_or(10),
                                per_document_cap: per_document_cap.unwrap_or(5),
                                budget: budget.unwrap_or(2048),
                                min_reserve: min_reserve.unwrap_or(0),
                                now,
                                host_ext,
                                watermark,
                            },
                        )?
                    };
                    ops::frame(mind, arguments, app.providers()).await
                }
                Command::Status => Ok(ops::status(mind, &config)),
                Command::RecallContext {
                    subject,
                    selection,
                    max_items,
                    max_bytes,
                    query,
                    cursor,
                    max_tokens,
                    knowledge_reserve,
                } => {
                    let selection_val = ops::parse_json_object(&selection, "--selection")?;
                    ops::recall_context(
                        mind,
                        RecallContextParams {
                            recall: RecallParams {
                                subject: &subject,
                                selection: selection_val,
                                max_items,
                                max_bytes,
                                query: query.as_deref(),
                                cursor: cursor.as_deref(),
                            },
                            max_tokens,
                            knowledge_reserve,
                        },
                    )
                    .await
                }
                Command::Recall {
                    subject,
                    selection,
                    max_items,
                    max_bytes,
                    query,
                    cursor,
                } => {
                    let selection_val = ops::parse_json_object(&selection, "--selection")?;
                    ops::recall(
                        mind,
                        RecallParams {
                            subject: &subject,
                            selection: selection_val,
                            max_items,
                            max_bytes,
                            query: query.as_deref(),
                            cursor: cursor.as_deref(),
                        },
                    )
                    .await
                }
                Command::Search { query, limit } => ops::search(mind, &query, limit).await,
                Command::Knowledge { command } => match command {
                    KnowledgeCommand::List { limit, cursor } => {
                        ops::knowledge_list(mind, limit, cursor.as_deref()).await
                    }
                    KnowledgeCommand::Get { entry_id, revision } => {
                        ops::knowledge_get(mind, &entry_id, revision).await
                    }
                    KnowledgeCommand::Put {
                        entry_json,
                        file,
                        expected_base_revision,
                        idempotency_key,
                        dry_run,
                    } => {
                        let raw = read_json_input(
                            entry_json.as_deref(),
                            file.as_deref(),
                            "--entry-json / --file",
                        )?;
                        let entry: KnowledgeEntry = serde_json::from_str(&raw).map_err(|err| {
                            CliError::invalid_input(format!("invalid KnowledgeEntry JSON: {err}"))
                        })?;
                        if dry_run {
                            ops::lint_write(
                                mind,
                                WriteLintRequest::Knowledge {
                                    entry: Box::new(entry),
                                },
                            )
                            .await
                        } else {
                            ops::knowledge_put(
                                mind,
                                config.allow_admin_writes,
                                entry,
                                expected_base_revision,
                                &idempotency_key,
                            )
                            .await
                        }
                    }
                    KnowledgeCommand::Supersede {
                        entry_id,
                        expected_base_revision,
                        superseding_entry_id,
                        idempotency_key,
                    } => {
                        ops::knowledge_supersede(
                            mind,
                            config.allow_admin_writes,
                            &entry_id,
                            expected_base_revision,
                            &superseding_entry_id,
                            &idempotency_key,
                        )
                        .await
                    }
                    KnowledgeCommand::Revoke {
                        entry_id,
                        expected_base_revision,
                        idempotency_key,
                    } => {
                        ops::knowledge_revoke(
                            mind,
                            config.allow_admin_writes,
                            &entry_id,
                            expected_base_revision,
                            &idempotency_key,
                        )
                        .await
                    }
                    KnowledgeCommand::Retired { limit, cursor } => {
                        ops::knowledge_list_retired(mind, limit, cursor.as_deref()).await
                    }
                    KnowledgeCommand::History { entry_id } => {
                        ops::knowledge_history(mind, &entry_id).await
                    }
                },
                Command::Cognition { command } => match command {
                    None => ops::cognition_read(mind).await,
                    Some(CognitionCommand::Append {
                        record_json,
                        file,
                        expected_carrier_revision,
                        idempotency_key,
                        dry_run,
                    }) => {
                        let raw = read_json_input(
                            record_json.as_deref(),
                            file.as_deref(),
                            "--record-json / --file",
                        )?;
                        let record = ops::parse_json_object(&raw, "--record-json / --file")?;
                        if dry_run {
                            ops::lint_write(
                                mind,
                                WriteLintRequest::Cognition {
                                    record: Box::new(record),
                                },
                            )
                            .await
                        } else {
                            ops::cognition_append(
                                mind,
                                config.allow_admin_writes,
                                record,
                                expected_carrier_revision,
                                &idempotency_key,
                            )
                            .await
                        }
                    }
                },
                Command::LintWrite {
                    kind,
                    content_json,
                    entry_json,
                    record_json,
                    text,
                    file,
                    subject,
                    context,
                    extensions_json,
                } => {
                    let request = match kind {
                        LintWriteArg::Memory => {
                            let raw = read_json_input(
                                content_json.as_deref(),
                                file.as_deref(),
                                "--content-json / --file",
                            )?;
                            let content = ops::parse_json_object(&raw, "--content-json / --file")?;
                            let extensions = match extensions_json.as_deref() {
                                Some(raw) => {
                                    Some(ops::parse_json_object(raw, "--extensions-json")?)
                                }
                                None => None,
                            };
                            WriteLintRequest::Memory {
                                subject: subject.unwrap_or_default(),
                                context,
                                content,
                                extensions,
                            }
                        }
                        LintWriteArg::Knowledge => {
                            let raw = read_json_input(
                                entry_json.as_deref(),
                                file.as_deref(),
                                "--entry-json / --file",
                            )?;
                            let entry: KnowledgeEntry =
                                serde_json::from_str(&raw).map_err(|err| {
                                    CliError::invalid_input(format!(
                                        "invalid KnowledgeEntry JSON: {err}"
                                    ))
                                })?;
                            WriteLintRequest::Knowledge {
                                entry: Box::new(entry),
                            }
                        }
                        LintWriteArg::Cognition => {
                            let raw = read_json_input(
                                record_json.as_deref(),
                                file.as_deref(),
                                "--record-json / --file",
                            )?;
                            let record = ops::parse_json_object(&raw, "--record-json / --file")?;
                            WriteLintRequest::Cognition {
                                record: Box::new(record),
                            }
                        }
                        LintWriteArg::Document => {
                            let content = match (text, file) {
                                (Some(text), None) => text,
                                (None, Some(path)) => {
                                    std::fs::read_to_string(&path).map_err(|err| {
                                        CliError::invalid_input(format!(
                                            "failed to read {}: {err}",
                                            path.display()
                                        ))
                                    })?
                                }
                                (None, None) => {
                                    return Err(CliError::invalid_input(
                                        "document lint requires --text or --file",
                                    ));
                                }
                                (Some(_), Some(_)) => {
                                    return Err(CliError::invalid_input(
                                        "--text and --file are mutually exclusive",
                                    ));
                                }
                            };
                            WriteLintRequest::Document { text: content }
                        }
                    };
                    ops::lint_write(mind, request).await
                }
                Command::Source { command } => match command {
                    SourceCommand::Read { entry_id, version } => {
                        ops::read_source(mind, &entry_id, version).await
                    }
                    SourceCommand::Passage {
                        entry_id,
                        version,
                        byte_start,
                        byte_end,
                    } => ops::source_passage(mind, &entry_id, version, byte_start, byte_end).await,
                    SourceCommand::Write {
                        entry_id,
                        text,
                        file,
                        expected_base_revision,
                        request_id,
                        dry_run,
                    } => {
                        let content = match (text, file) {
                            (Some(text), None) => text,
                            (None, Some(path)) => {
                                std::fs::read_to_string(&path).map_err(|err| {
                                    CliError::invalid_input(format!(
                                        "failed to read {}: {err}",
                                        path.display()
                                    ))
                                })?
                            }
                            (None, None) => {
                                return Err(CliError::invalid_input(
                                    "source write requires --text or --file",
                                ));
                            }
                            (Some(_), Some(_)) => {
                                return Err(CliError::invalid_input(
                                    "--text and --file are mutually exclusive",
                                ));
                            }
                        };
                        if dry_run {
                            ops::lint_write(mind, WriteLintRequest::Document { text: content })
                                .await
                        } else {
                            ops::source_write(
                                mind,
                                config.allow_admin_writes,
                                SourceWriteParams {
                                    entry_id: &entry_id,
                                    content: &content,
                                    expected_base_revision,
                                    request_id: &request_id,
                                },
                            )
                            .await
                        }
                    }
                    SourceCommand::Import { batch_id, files } => {
                        let mut documents = Vec::with_capacity(files.len());
                        for path in &files {
                            let display = source_import_display_path(path)?;
                            let bytes = std::fs::read_to_string(path).map_err(|err| {
                                CliError::invalid_input(format!(
                                    "failed to read {}: {err}",
                                    path.display()
                                ))
                            })?;
                            documents.push(mindcore_runtime::ingest::SourceDocumentInput {
                                bytes,
                                path: Some(display),
                            });
                        }
                        ops::source_import(mind, config.allow_admin_writes, &batch_id, &documents)
                            .await
                    }
                },
                Command::Capture {
                    subject,
                    content,
                    content_json,
                    context,
                    kind_hint,
                    occurred_at,
                    idempotency_key,
                    source_id,
                    quote_span,
                    source_kind,
                    source_ref,
                    extensions_json,
                    auto_promote,
                    dry_run,
                } => {
                    let content_val = match (content, content_json) {
                        (Some(text), None) => json!({ "text": text }),
                        (None, Some(raw)) => ops::parse_json_object(&raw, "--content-json")?,
                        (None, None) => {
                            return Err(CliError::invalid_input(
                                "capture requires either --content or --content-json",
                            ));
                        }
                        (Some(_), Some(_)) => {
                            return Err(CliError::invalid_input(
                                "--content and --content-json are mutually exclusive",
                            ));
                        }
                    };
                    let extensions_value = match extensions_json.as_deref() {
                        Some(raw) => Some(ops::parse_json_object(raw, "--extensions-json")?),
                        None => None,
                    };
                    let extensions = ops::build_capture_extensions(
                        extensions_value,
                        source_kind,
                        source_ref.as_deref(),
                        source_id.as_deref(),
                        quote_span.as_deref(),
                    )?;
                    let occurred_at = match occurred_at.as_deref() {
                        Some(raw) => Some(ops::parse_rfc3339(raw, "occurred_at")?),
                        None => None,
                    };
                    if dry_run {
                        return ops::lint_write(
                            mind,
                            WriteLintRequest::Memory {
                                subject,
                                context,
                                content: content_val,
                                extensions: Some(extensions),
                            },
                        )
                        .await;
                    }
                    let params = CaptureParams {
                        subject: &subject,
                        content: content_val,
                        context: context.as_deref(),
                        kind_hint: kind_hint.as_deref(),
                        occurred_at,
                        idempotency_key: &idempotency_key,
                        extensions,
                    };
                    if auto_promote {
                        ops::capture_auto_promote(
                            mind,
                            params,
                            AutoPromoteContext {
                                allow_admin_writes: config.allow_admin_writes,
                                principal_id: &config.principal_id,
                                has_journal_dir: config.journal_dir.is_some(),
                            },
                        )
                        .await
                    } else {
                        ops::capture(mind, params).await
                    }
                }
                Command::Absorb {
                    subject,
                    content,
                    content_json,
                    context,
                    kind_hint,
                    occurred_at,
                    idempotency_key,
                    source_id,
                    quote_span,
                    source_kind,
                    source_ref,
                    extensions_json,
                } => {
                    if !app.installed_absorb() {
                        return Err(CliError::capability_unavailable("absorb"));
                    }
                    let content_val = match (content, content_json) {
                        (Some(text), None) => json!({ "text": text }),
                        (None, Some(raw)) => ops::parse_json_object(&raw, "--content-json")?,
                        (None, None) => {
                            return Err(CliError::invalid_input(
                                "absorb requires either --content or --content-json",
                            ));
                        }
                        (Some(_), Some(_)) => {
                            return Err(CliError::invalid_input(
                                "--content and --content-json are mutually exclusive",
                            ));
                        }
                    };
                    let extensions_value = match extensions_json.as_deref() {
                        Some(raw) => Some(ops::parse_json_object(raw, "--extensions-json")?),
                        None => None,
                    };
                    let extensions = ops::build_capture_extensions(
                        extensions_value,
                        source_kind,
                        source_ref.as_deref(),
                        source_id.as_deref(),
                        quote_span.as_deref(),
                    )?;
                    let occurred_at = match occurred_at.as_deref() {
                        Some(raw) => Some(ops::parse_rfc3339(raw, "occurred_at")?),
                        None => None,
                    };
                    ops::absorb(
                        mind,
                        CaptureParams {
                            subject: &subject,
                            content: content_val,
                            context: context.as_deref(),
                            kind_hint: kind_hint.as_deref(),
                            occurred_at,
                            idempotency_key: &idempotency_key,
                            extensions,
                        },
                    )
                    .await
                }
                Command::AbsorbPending {
                    subject,
                    context,
                    max_candidates,
                    idempotency_key,
                    cursor,
                    skip_escalated,
                } => {
                    if !app.installed_absorb() {
                        return Err(CliError::capability_unavailable("absorb-pending"));
                    }
                    ops::absorb_pending(
                        mind,
                        AbsorbPendingParams {
                            subject: &subject,
                            context: context.as_deref(),
                            max_candidates,
                            idempotency_key: &idempotency_key,
                            cursor: cursor.as_deref(),
                            skip_escalated,
                        },
                    )
                    .await
                }
                Command::Consolidate {
                    subject,
                    context,
                    max_records,
                    target,
                    idempotency_key,
                    cursor,
                } => {
                    if !app.installed_absorb() {
                        return Err(CliError::capability_unavailable("consolidate"));
                    }
                    ops::consolidate(
                        mind,
                        ConsolidateParams {
                            subject: &subject,
                            context: context.as_deref(),
                            max_records,
                            target: target.into(),
                            idempotency_key: &idempotency_key,
                            cursor: cursor.as_deref(),
                        },
                    )
                    .await
                }
                #[cfg(feature = "deliberation")]
                Command::Deliberate {
                    target_json,
                    file,
                    evidence_json,
                    timeout_ms,
                    idempotency_key,
                } => {
                    if !app.installed_deliberate() {
                        return Err(CliError::capability_unavailable("deliberate"));
                    }
                    let target = read_json_input(
                        target_json.as_deref(),
                        file.as_deref(),
                        "--target-json / --file",
                    )?;
                    ops::deliberate(
                        mind,
                        &target,
                        evidence_json.as_deref().unwrap_or("[]"),
                        timeout_ms.unwrap_or(30_000),
                        idempotency_key.as_deref(),
                    )
                    .await
                }
                Command::Escalations { command } => match command {
                    EscalationsCommand::List => ops::escalations_list(mind).await,
                    EscalationsCommand::Dismiss { escalation_id } => {
                        ops::escalation_dismiss(
                            mind,
                            config.allow_admin_writes,
                            &config.principal_id,
                            &escalation_id,
                        )
                        .await
                    }
                },
                Command::Retention { command } => match command {
                    RetentionCommand::Stats => {
                        ops::retention_stats(mind, config.allow_admin_writes).await
                    }
                    RetentionCommand::Compact { now } => {
                        let now = match now.as_deref() {
                            Some(raw) => Some(ops::parse_rfc3339(raw, "now")?),
                            None => None,
                        };
                        ops::retention_compact(mind, config.allow_admin_writes, now).await
                    }
                },
                Command::Review {
                    candidate_id,
                    decision_json,
                    file,
                    idempotency_key,
                } => {
                    let raw = read_json_input(
                        decision_json.as_deref(),
                        file.as_deref(),
                        "--decision-json / --file",
                    )?;
                    let decision: MemoryCandidatesReviewDecision = serde_json::from_str(&raw)
                        .map_err(|err| {
                            CliError::invalid_input(format!("invalid review decision JSON: {err}"))
                        })?;
                    ops::review(
                        mind,
                        config.allow_admin_writes,
                        &candidate_id,
                        &decision,
                        &idempotency_key,
                    )
                    .await
                }
                Command::Adopt { request_json, file } => {
                    let raw = read_json_input(
                        request_json.as_deref(),
                        file.as_deref(),
                        "--request-json / --file",
                    )?;
                    let request: KnowledgeAdoptRequest =
                        serde_json::from_str(&raw).map_err(|err| {
                            CliError::invalid_input(format!(
                                "invalid KnowledgeAdoptRequest JSON: {err}"
                            ))
                        })?;
                    ops::adopt(mind, config.allow_admin_writes, &request).await
                }
                Command::WriteReceipt {
                    kind,
                    operation,
                    idempotency_key,
                    request_id,
                    digest,
                } => {
                    ops::write_receipt(
                        mind,
                        config.allow_admin_writes,
                        WriteReceiptParams {
                            kind,
                            operation: operation.as_deref(),
                            idempotency_key: idempotency_key.as_deref(),
                            request_id: request_id.as_deref(),
                            digest: digest.as_deref(),
                        },
                    )
                    .await
                }
                #[cfg(feature = "embed")]
                Command::Reindex => ops::reindex_vectors(mind).await,
                Command::Mcp => Err(CliError::mcp_requires_serve_stdio()),
            }
        }
        .await;
        opened.close().await;
        result
    }))
}

/// Derive the public relative display path for one `source import --file` argument.
///
/// Roots, drive prefixes, `.` segments and internal `..` segments are normalized away; a path
/// that still has no valid relative form is a structured `INVALID_INPUT`, never silent `None`.
fn source_import_display_path(path: &Path) -> Result<String, CliError> {
    use std::path::Component;

    let raw = path.to_string_lossy();
    let mut segments: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                if segments.pop().is_none() {
                    return Err(CliError::invalid_input(format!(
                        "invalid --file display path '{raw}': '..' escapes the relative root"
                    )));
                }
            }
            Component::Normal(part) => segments.push(part.to_string_lossy().into_owned()),
        }
    }
    let display = segments.join("/");
    mindcore_base::knowledge::validate_display_path(&display).map_err(|reason| {
        CliError::invalid_input(format!("invalid --file display path '{raw}': {reason}"))
    })?;
    Ok(display)
}

fn read_json_input(
    inline: Option<&str>,
    file: Option<&Path>,
    label: &str,
) -> Result<String, CliError> {
    match (inline, file) {
        (Some(raw), None) => Ok(raw.to_owned()),
        (None, Some(path)) => std::fs::read_to_string(path).map_err(|err| {
            CliError::invalid_input(format!("failed to read {}: {err}", path.display()))
        }),
        (None, None) => Err(CliError::invalid_input(format!(
            "missing required input: pass {label}"
        ))),
        (Some(_), Some(_)) => Err(CliError::invalid_input(format!("pass only one of {label}"))),
    }
}

pub(crate) fn emit_success(value: &Value, as_json: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let rendered = if as_json {
        serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned())
    } else {
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned())
    };
    writeln!(out, "{rendered}")?;
    out.flush()
}

pub(crate) fn emit_error(error: &CliError, as_json: bool) {
    let mut err = io::stderr().lock();
    if as_json {
        let _ = writeln!(err, "{}", error.render_json());
    } else {
        let _ = writeln!(err, "{error}");
    }
    let _ = err.flush();
}

#[cfg(test)]
mod tests {
    use super::source_import_display_path;
    use std::path::Path;

    #[test]
    fn source_import_display_path_normalizes_relative_forms() {
        assert_eq!(
            source_import_display_path(Path::new("/tmp/docs/alpha.md")).expect("absolute"),
            "tmp/docs/alpha.md"
        );
        assert_eq!(
            source_import_display_path(Path::new("docs/./a/../alpha.md")).expect("parent"),
            "docs/alpha.md"
        );
    }

    #[test]
    fn source_import_display_path_rejects_unrepresentable_paths() {
        for raw in ["..", "a/../../b.md", "/", ""] {
            let err = source_import_display_path(Path::new(raw)).expect_err(raw);
            assert_eq!(err.code, "INVALID_INPUT", "{raw}");
        }
        #[cfg(unix)]
        {
            let err = source_import_display_path(Path::new("docs/bad\\name.md"))
                .expect_err("backslash is not a valid display path");
            assert_eq!(err.code, "INVALID_INPUT");
        }
    }
}
