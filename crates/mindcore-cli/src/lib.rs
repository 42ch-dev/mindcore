pub mod cli;
pub mod context;
pub mod error;
pub mod mcp;
pub mod meta;
pub mod ops;

use std::io::{self, Write};
use std::path::Path;

use clap::error::ErrorKind;
use clap::Parser;
use mindcore_runtime::{KnowledgeAdoptRequest, KnowledgeEntry, MemoryCandidatesReviewDecision};
use serde_json::{json, Value};

use crate::cli::{Cli, Command, KnowledgeCommand, SourceCommand};
use crate::context::{block_on, open_mind, MindConfig};
use crate::error::{CliError, EXIT_INVALID_INPUT};
use crate::meta::SKILL_MD;
use crate::ops::{CaptureParams, RecallContextParams, RecallParams, WriteReceiptParams};

/// Execute the `mindcore` CLI against process arguments and return the process exit code.
pub fn run() -> i32 {
    let raw_args: Vec<String> = std::env::args().collect();
    let wants_json = raw_args.iter().any(|a| a == "--json");

    let cli = match Cli::try_parse_from(&raw_args) {
        Ok(cli) => cli,
        Err(err) => {
            return match err.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                    let _ = err.print();
                    0
                }
                _ => {
                    let cli_err = CliError::new(
                        "INVALID_INPUT",
                        err.to_string().trim().to_owned(),
                        None,
                        EXIT_INVALID_INPUT,
                    );
                    emit_error(&cli_err, wants_json);
                    cli_err.exit_code
                }
            };
        }
    };

    if cli.skill {
        let mut out = io::stdout().lock();
        if out.write_all(SKILL_MD.as_bytes()).is_err() || out.flush().is_err() {
            return error::EXIT_INTERNAL;
        }
        return 0;
    }

    let Some(command) = cli.command else {
        let err = CliError::invalid_input("missing subcommand; run with --help or --skill");
        emit_error(&err, cli.conn.json);
        return err.exit_code;
    };

    if matches!(command, Command::Mcp) {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut reader = stdin.lock();
        let mut writer = stdout.lock();
        return match mcp::serve_stdio(&mut reader, &mut writer, &cli.conn) {
            Ok(()) => 0,
            Err(err) => {
                let cli_err = CliError::internal(format!("MCP stdio I/O error: {err}"));
                emit_error(&cli_err, true);
                cli_err.exit_code
            }
        };
    }

    match execute_command(&cli.conn, command) {
        Ok(value) => {
            if let Err(io_err) = emit_success(&value, cli.conn.json) {
                let err = CliError::internal(format!("failed to write output to stdout: {io_err}"));
                emit_error(&err, cli.conn.json);
                return err.exit_code;
            }
            0
        }
        Err(err) => {
            emit_error(&err, cli.conn.json);
            err.exit_code
        }
    }
}

fn execute_command(conn: &cli::ConnectionArgs, command: Command) -> Result<Value, CliError> {
    // Enforce --allow-admin-writes before opening the authority so unprivileged calls fail fast.
    match &command {
        Command::Review { .. } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("review"));
        }
        Command::Adopt { .. } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("adopt"));
        }
        Command::WriteReceipt { .. } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("write-receipt"));
        }
        Command::Knowledge {
            command: KnowledgeCommand::Put { .. },
        } if !conn.allow_admin_writes => {
            return Err(CliError::admin_writes_disabled("knowledge put"));
        }
        _ => {}
    }

    let config = MindConfig::from_args(conn)?;
    block_on(async {
        let mind = open_mind(&config).await?;
        match command {
            Command::Status => Ok(ops::status(&mind, &config)),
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
                    &mind,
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
                    &mind,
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
            Command::Search { query, limit } => ops::search(&mind, &query, limit).await,
            Command::Knowledge { command } => match command {
                KnowledgeCommand::List { limit, cursor } => {
                    ops::knowledge_list(&mind, limit, cursor.as_deref()).await
                }
                KnowledgeCommand::Get { entry_id, revision } => {
                    ops::knowledge_get(&mind, &entry_id, revision).await
                }
                KnowledgeCommand::Put {
                    entry_json,
                    file,
                    expected_base_revision,
                    idempotency_key,
                } => {
                    let raw = read_json_input(
                        entry_json.as_deref(),
                        file.as_deref(),
                        "--entry-json / --file",
                    )?;
                    let entry: KnowledgeEntry = serde_json::from_str(&raw).map_err(|err| {
                        CliError::invalid_input(format!("invalid KnowledgeEntry JSON: {err}"))
                    })?;
                    ops::knowledge_put(
                        &mind,
                        config.allow_admin_writes,
                        entry,
                        expected_base_revision,
                        &idempotency_key,
                    )
                    .await
                }
            },
            Command::Cognition => ops::cognition_read(&mind).await,
            Command::Source { command } => match command {
                SourceCommand::Read { entry_id, version } => {
                    ops::read_source(&mind, &entry_id, version).await
                }
                SourceCommand::Passage {
                    entry_id,
                    version,
                    byte_start,
                    byte_end,
                } => ops::source_passage(&mind, &entry_id, version, byte_start, byte_end).await,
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
                extensions_json,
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
                let extensions = ops::build_capture_extensions(
                    extensions_json.as_deref(),
                    source_id.as_deref(),
                    quote_span.as_deref(),
                )?;
                let occurred_at = match occurred_at.as_deref() {
                    Some(raw) => Some(ops::parse_rfc3339(raw)?),
                    None => None,
                };
                ops::capture(
                    &mind,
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
                let decision: MemoryCandidatesReviewDecision =
                    serde_json::from_str(&raw).map_err(|err| {
                        CliError::invalid_input(format!("invalid review decision JSON: {err}"))
                    })?;
                ops::review(
                    &mind,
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
                let request: KnowledgeAdoptRequest = serde_json::from_str(&raw).map_err(|err| {
                    CliError::invalid_input(format!("invalid KnowledgeAdoptRequest JSON: {err}"))
                })?;
                ops::adopt(&mind, config.allow_admin_writes, &request).await
            }
            Command::WriteReceipt {
                kind,
                operation,
                idempotency_key,
                request_id,
                digest,
            } => {
                ops::write_receipt(
                    &mind,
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
            Command::Mcp => unreachable!("handled before execute_command"),
        }
    })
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

fn emit_success(value: &Value, as_json: bool) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let rendered = if as_json {
        serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned())
    } else {
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned())
    };
    writeln!(out, "{rendered}")?;
    out.flush()
}

fn emit_error(error: &CliError, as_json: bool) {
    let mut err = io::stderr().lock();
    if as_json {
        let _ = writeln!(err, "{}", error.render_json());
    } else {
        let _ = writeln!(err, "{error}");
    }
    let _ = err.flush();
}
