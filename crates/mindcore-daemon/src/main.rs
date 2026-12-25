//! The `mindcore-daemon` binary: `--config`, the start phase sequence and the exit-code mapping.
//!
//! Every phase begins only after the previous one succeeded, so a daemon that exits non-zero has
//! bound no socket. What a failed start does leave behind is the lock file, a store the lock
//! created, the journal root, and — when the socket directory is unwritable — the socket name,
//! which the refusal names.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use mindcore_daemon::config;
use mindcore_daemon::lock::{self, StoreLock};
use mindcore_daemon::serve;
use mindcore_daemon::DaemonError;
use mindcore_runtime::spoke::entry::evidence::Gap;

const USAGE: &str = "\
usage: mindcore-daemon --config <path>
       mindcore-daemon export --config <path> --tenant <id> --collection <collection> \
--entry <id> --version <n> --out <dir>
       mindcore-daemon rebuild --config <path> --tenant <id>

  --config <path>  the TOML config to read; it is read once, at start
  export           write one version's document.md and manifest.json into --out and exit
  rebuild          drop the tenant's derived projection and replay every head, then exit
  --help           print this message
";

/// What the arguments name: serve a store, export one version, or rebuild a tenant's projection.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Serve { config: PathBuf },
    Export(ExportArgs),
    Rebuild(RebuildArgs),
}

/// One `rebuild` invocation's operands: the tenant whose derived projection is rebuilt.
#[derive(Debug, PartialEq, Eq)]
struct RebuildArgs {
    config: PathBuf,
    tenant: String,
}

/// One `export` invocation's operands (tenant-authority.md §5.1).
#[derive(Debug, PartialEq, Eq)]
struct ExportArgs {
    config: PathBuf,
    tenant: String,
    collection: String,
    entry: String,
    version: u64,
    out: PathBuf,
}

/// Multi-thread on purpose: the runtime's scoped-knowledge and history admissions are synchronous
/// callbacks Connect runs on its blocking pool through `Handle::block_on`.
#[tokio::main(flavor = "multi_thread")]
async fn main() -> ExitCode {
    match command(std::env::args_os().skip(1)) {
        Ok(None) => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprint!("mindcore-daemon: {message}\n\n{USAGE}");
            ExitCode::from(1)
        }
        Ok(Some(Command::Serve { config })) => match start(&config).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("mindcore-daemon: {error}");
                ExitCode::from(error.exit_code())
            }
        },
        Ok(Some(Command::Export(args))) => match export(&args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("mindcore-daemon: {message}");
                ExitCode::from(1)
            }
        },
        Ok(Some(Command::Rebuild(args))) => {
            match mindcore_daemon::rebuild::rebuild(&args.config, &args.tenant).await {
                Ok(report) => {
                    println!(
                    "mindcore-daemon: rebuilt {} ({} derived tables dropped, {} documents replayed)",
                    args.tenant, report.dropped, report.replayed,
                );
                    // D25's report reaches the operator: an anchor the evidence pass could not
                    // classify is named, and the command exits non-zero so an unattended rebuild
                    // cannot pass with part of the derived set unanswered.
                    for anchor in &report.unclassifiable {
                        // The gap decides what the operator can do: a recoverable shape is
                        // supplied by a source read, a rebuild or the next access; an invalid
                        // reference is a citation no read can satisfy.
                        let repair = match anchor.gap {
                            Gap::Recoverable => {
                                "recoverable by a source read, a rebuild or the next access"
                            }
                            Gap::InvalidReference => {
                                "invalid reference: re-anchor the owner or restore that content"
                            }
                        };
                        eprintln!(
                            "mindcore-daemon: unclassifiable anchor: owner {} {} section {:?} \
                             citing version {} ({repair})",
                            anchor.owner_kind,
                            anchor.owner_identity,
                            anchor.section_id,
                            anchor.version,
                        );
                    }
                    if report.unclassifiable.is_empty() {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(3)
                    }
                }
                Err(error) => {
                    eprintln!("mindcore-daemon: {error}");
                    ExitCode::from(error.exit_code())
                }
            }
        }
    }
}

/// Parse the arguments: a leading `export` or `rebuild` names that subcommand, anything else the
/// serving form.
fn command(args: impl Iterator<Item = std::ffi::OsString>) -> Result<Option<Command>, String> {
    let mut args = args.peekable();
    if args
        .peek()
        .is_some_and(|first| first.to_str() == Some("export"))
    {
        args.next();
        return Ok(export_args(args)?.map(Command::Export));
    }
    if args
        .peek()
        .is_some_and(|first| first.to_str() == Some("rebuild"))
    {
        args.next();
        return Ok(rebuild_args(args)?.map(Command::Rebuild));
    }
    Ok(config_path(args)?.map(|config| Command::Serve { config }))
}

/// The export subcommand's work: the config names the authority root, and nothing else of it is
/// read. No store lock is taken and no recovery runs — the export opens the tenant's repository
/// read-only (tenant-authority.md §5.1).
fn export(args: &ExportArgs) -> Result<(), String> {
    let config = config::load(&args.config).map_err(|error| error.to_string())?;
    mindcore_runtime::spoke::entry::export::export(
        &config.store_path,
        &args.tenant,
        &args.collection,
        &args.entry,
        args.version,
        &args.out,
    )
}

/// The `export` operands, each required exactly once.
fn export_args(
    args: impl Iterator<Item = std::ffi::OsString>,
) -> Result<Option<ExportArgs>, String> {
    let mut config = None;
    let mut tenant = None;
    let mut collection = None;
    let mut entry = None;
    let mut version = None;
    let mut out = None;
    let mut args = args;
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("--config") => set(&mut config, "--config", value("--config", &mut args)?)?,
            Some("--tenant") => set(&mut tenant, "--tenant", value("--tenant", &mut args)?)?,
            Some("--collection") => set(
                &mut collection,
                "--collection",
                value("--collection", &mut args)?,
            )?,
            Some("--entry") => set(&mut entry, "--entry", value("--entry", &mut args)?)?,
            Some("--version") => set(&mut version, "--version", value("--version", &mut args)?)?,
            Some("--out") => set(&mut out, "--out", value("--out", &mut args)?)?,
            Some("--help" | "-h") => return Ok(None),
            Some(other) => return Err(format!("unknown argument {other:?}")),
            None => return Err(format!("unknown argument {:?}", argument.to_string_lossy())),
        }
    }
    let text = |slot: Option<std::ffi::OsString>, flag: &str| -> Result<String, String> {
        slot.ok_or_else(|| format!("{flag} is required"))?
            .into_string()
            .map_err(|_| format!("{flag} needs a UTF-8 value"))
    };
    let path = |slot: Option<std::ffi::OsString>, flag: &str| -> Result<PathBuf, String> {
        Ok(PathBuf::from(
            slot.ok_or_else(|| format!("{flag} is required"))?,
        ))
    };
    Ok(Some(ExportArgs {
        config: path(config, "--config")?,
        tenant: text(tenant, "--tenant")?,
        collection: text(collection, "--collection")?,
        entry: text(entry, "--entry")?,
        version: text(version, "--version")?
            .parse()
            .map_err(|_| "--version needs a number".to_string())?,
        out: path(out, "--out")?,
    }))
}

/// The `rebuild` operands, each required exactly once.
fn rebuild_args(
    args: impl Iterator<Item = std::ffi::OsString>,
) -> Result<Option<RebuildArgs>, String> {
    let mut config = None;
    let mut tenant = None;
    let mut args = args;
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("--config") => set(&mut config, "--config", value("--config", &mut args)?)?,
            Some("--tenant") => set(&mut tenant, "--tenant", value("--tenant", &mut args)?)?,
            Some("--help" | "-h") => return Ok(None),
            Some(other) => return Err(format!("unknown argument {other:?}")),
            None => return Err(format!("unknown argument {:?}", argument.to_string_lossy())),
        }
    }
    let text = |slot: Option<std::ffi::OsString>, flag: &str| -> Result<String, String> {
        slot.ok_or_else(|| format!("{flag} is required"))?
            .into_string()
            .map_err(|_| format!("{flag} needs a UTF-8 value"))
    };
    Ok(Some(RebuildArgs {
        config: PathBuf::from(config.ok_or_else(|| "--config is required".to_string())?),
        tenant: text(tenant, "--tenant")?,
    }))
}

/// Store `value` in `slot`, refusing a flag given twice.
fn set(
    slot: &mut Option<std::ffi::OsString>,
    flag: &str,
    value: std::ffi::OsString,
) -> Result<(), String> {
    if slot.replace(value).is_some() {
        Err(format!("{flag} was given twice"))
    } else {
        Ok(())
    }
}

/// The value that must follow `flag`.
fn value(
    flag: &str,
    args: &mut impl Iterator<Item = std::ffi::OsString>,
) -> Result<std::ffi::OsString, String> {
    args.next().ok_or_else(|| format!("{flag} needs a value"))
}

/// The start sequence: config, lock, then the serving phase, which owns the store, the journal
/// root, the surface, the listener and the drain.
async fn start(config_path: &Path) -> Result<(), DaemonError> {
    let config = config::load(config_path)?;
    let store_path = lock::canonical_store_path(&config.store_path)?;
    let lock = StoreLock::acquire(&store_path)?;
    serve::run(config, store_path, lock).await
}

/// `--config <path>`, or `--help` answering `None`.
fn config_path(args: impl Iterator<Item = std::ffi::OsString>) -> Result<Option<PathBuf>, String> {
    let mut config = None;
    let mut args = args;
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("--config") => {
                let value = args
                    .next()
                    .ok_or_else(|| "--config needs a path".to_string())?;
                if config.replace(PathBuf::from(value)).is_some() {
                    return Err("--config was given twice".to_string());
                }
            }
            Some("--help" | "-h") => return Ok(None),
            Some(other) => return Err(format!("unknown argument {other:?}")),
            None => {
                return Err(format!("unknown argument {:?}", argument.to_string_lossy()));
            }
        }
    }
    match config {
        Some(path) => Ok(Some(path)),
        None => Err("--config is required".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{command, config_path, Command, ExportArgs, RebuildArgs};

    /// `config_path` over `arguments`, as `main` calls it.
    fn parse(arguments: &[&str]) -> Result<Option<std::path::PathBuf>, String> {
        config_path(arguments.iter().map(std::ffi::OsString::from))
    }

    /// `command` over `arguments`, as `main` calls it.
    fn parse_command(arguments: &[&str]) -> Result<Option<Command>, String> {
        command(arguments.iter().map(std::ffi::OsString::from))
    }

    /// The argument contract the exit-code table names: `--help` answers `None` (exit 0), and
    /// `--config <path>` answers the path.
    #[test]
    fn the_documented_arguments_answer_their_values() {
        assert_eq!(parse(&["--help"]).expect("--help"), None, "--help exits 0");
        assert_eq!(parse(&["-h"]).expect("-h"), None, "-h exits 0");
        assert_eq!(
            parse(&["--config", "/tmp/daemon.toml"]).expect("--config"),
            Some(std::path::PathBuf::from("/tmp/daemon.toml")),
        );
    }

    /// A path that is not valid UTF-8 is still a path: it reaches the loader unchanged rather than
    /// panicking `args()` or being lossily rewritten.
    #[test]
    fn a_non_utf8_config_path_survives_the_parser() {
        use std::os::unix::ffi::OsStringExt;

        let raw = b"/tmp/daemon-\xff\xfe.toml".to_vec();
        let expected = std::path::PathBuf::from(std::ffi::OsString::from_vec(raw.clone()));
        let parsed = config_path(
            vec![
                std::ffi::OsString::from("--config"),
                std::ffi::OsString::from_vec(raw),
            ]
            .into_iter(),
        )
        .expect("a non-UTF-8 path parses");

        assert_eq!(parsed, Some(expected), "the bytes are not rewritten");
    }

    /// A non-UTF-8 argument where a flag belongs is not a flag: refused, not panicked on.
    #[test]
    fn a_non_utf8_flag_is_refused() {
        use std::os::unix::ffi::OsStringExt;

        let parsed =
            config_path(vec![std::ffi::OsString::from_vec(b"--conf\xffig".to_vec())].into_iter());
        assert!(
            parsed.is_err(),
            "a non-UTF-8 argument is an unknown argument"
        );
    }

    /// Every unusable argument list is an error, which `main` maps to exit 1.
    #[test]
    fn every_unusable_argument_list_is_refused() {
        let cases: [(&str, &[&str]); 5] = [
            ("no arguments", &[]),
            ("a value-less --config", &["--config"]),
            (
                "a repeated --config",
                &["--config", "a.toml", "--config", "b.toml"],
            ),
            ("an unknown argument", &["--socket", "a.sock"]),
            ("--help after a path", &["--config", "a.toml", "--help"]),
        ];
        for (case, arguments) in cases {
            if case == "--help after a path" {
                assert!(parse(arguments).is_ok(), "{case}");
                continue;
            }
            assert!(parse(arguments).is_err(), "{case} is refused");
        }
        assert!(parse(&["--config", "a.toml"]).is_ok(), "the valid form");
    }

    /// The export subcommand's operands reach the run intact, and a leading `export` never
    /// reaches the serving parser.
    #[test]
    fn the_export_operands_answer_their_values() {
        let expected = ExportArgs {
            config: "/tmp/daemon.toml".into(),
            tenant: "acme".to_string(),
            collection: "mind_wren".to_string(),
            entry: "spec.policy".to_string(),
            version: 3,
            out: "/tmp/out".into(),
        };
        assert_eq!(
            parse_command(&[
                "export",
                "--config",
                "/tmp/daemon.toml",
                "--tenant",
                "acme",
                "--collection",
                "mind_wren",
                "--entry",
                "spec.policy",
                "--version",
                "3",
                "--out",
                "/tmp/out",
            ])
            .expect("the export form"),
            Some(Command::Export(expected)),
        );
        assert_eq!(
            parse_command(&["export", "--help"]).expect("--help"),
            None,
            "--help exits 0 under export too"
        );
    }

    /// Every unusable export argument list is refused, which `main` maps to exit 1.
    #[test]
    fn every_unusable_export_argument_list_is_refused() {
        let complete: Vec<&str> = vec![
            "export",
            "--config",
            "a.toml",
            "--tenant",
            "acme",
            "--collection",
            "c",
            "--entry",
            "e",
            "--version",
            "1",
            "--out",
            "o",
        ];
        assert!(parse_command(&complete).is_ok(), "the valid form");
        let cases: [(&str, Vec<&str>); 5] = [
            ("a flag missing its value", complete[..2].to_vec()),
            (
                "an unknown flag",
                [complete.as_slice(), &["--socket", "s"]].concat(),
            ),
            (
                "a repeated flag",
                [complete.as_slice(), &["--tenant", "b"]].concat(),
            ),
            ("a non-numeric version", {
                let mut arguments = complete.clone();
                let version = arguments.iter().position(|a| *a == "1").expect("version");
                arguments[version] = "three";
                arguments
            }),
            ("a missing required flag", {
                let mut arguments = complete.clone();
                let entry = arguments
                    .iter()
                    .position(|a| *a == "--entry")
                    .expect("entry");
                arguments.drain(entry..entry + 2);
                arguments
            }),
        ];
        for (case, arguments) in cases {
            assert!(
                parse_command(&arguments).is_err(),
                "{case} is refused: {arguments:?}",
            );
        }
    }

    /// Arguments that are not a leading `export` still reach the serving parser unchanged.
    #[test]
    fn the_serving_form_reaches_its_parser() {
        assert_eq!(
            parse_command(&["--config", "a.toml"]).expect("the serving form"),
            Some(Command::Serve {
                config: "a.toml".into(),
            }),
        );
        assert!(
            parse_command(&["--socket", "a.sock"]).is_err(),
            "the serving parser still refuses its own unknown arguments"
        );
    }

    /// The `rebuild` operands reach the run intact, and `rebuild` never falls through to the
    /// serving parser.
    #[test]
    fn the_rebuild_operands_answer_their_values() {
        assert_eq!(
            parse_command(&[
                "rebuild",
                "--config",
                "/tmp/daemon.toml",
                "--tenant",
                "acme"
            ])
            .expect("the rebuild form"),
            Some(Command::Rebuild(RebuildArgs {
                config: "/tmp/daemon.toml".into(),
                tenant: "acme".to_string(),
            })),
        );
        assert_eq!(
            parse_command(&["rebuild", "--help"]).expect("--help"),
            None,
            "--help exits 0 under rebuild too"
        );
        // `--config` alone is not the serving form either: a leading `rebuild` is its own
        // subcommand, and its missing `--tenant` is a refusal rather than a daemon start.
        assert!(
            parse_command(&["rebuild", "--config", "a.toml"]).is_err(),
            "a missing --tenant is refused"
        );
        assert!(
            parse_command(&["rebuild", "--config", "a.toml", "--tenant", "acme", "--out", "o"])
                .is_err(),
            "an unknown flag is refused"
        );
    }
}
