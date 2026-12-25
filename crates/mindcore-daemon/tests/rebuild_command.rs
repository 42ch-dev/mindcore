//! The `rebuild` command's behaviour over a real authority root: a tenant the root holds is
//! rebuilt, a misspelled tenant is refused without creating anything, a lock another process
//! holds is refused with its own exit code, and a database the command cannot open fails as a
//! storage error.
//!
//! The fourth case is the command's only "a document cannot be projected" path. A document
//! cannot stay refused *after* a rebuild: the drop takes every cursor, and a refusal is made of
//! a cursor — which is why `projection_rebuild.rs` asserts the rebuild's replay leaves the
//! desync window's cursor naming the head. What the command can hit is the storage failure
//! under the walk, asserted here.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};
use mindcore_sqlite::projection;
use mindcore_sqlite::{ConnectionHandle, TenantAuthorities};
use spoke_operations::SpokeResult;

use mindcore_daemon::lock::{self, StoreLock};
use mindcore_daemon::rebuild;
use mindcore_daemon::DaemonError;

const TENANT: &str = "acme";
const TYPO: &str = "acm";
const COLLECTION: &str = "mind_wren";

struct Fixture {
    _temp: tempfile::TempDir,
    /// The canonical authority root, exactly what the command resolves the config's path to.
    root: PathBuf,
    config: PathBuf,
}

fn document() -> DocumentRef {
    DocumentRef {
        collection: COLLECTION.to_owned(),
        entry_id: "spec.a".to_owned(),
    }
}

fn ok<T>(result: SpokeResult<T>, step: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{step}: {reject:?}"),
    }
}

async fn open_authorities(root: &Path) -> Arc<TenantAuthorities> {
    Arc::new(ok(
        TenantAuthorities::open(root.to_path_buf()).await,
        "the authority root",
    ))
}

/// A root holding one tenant with one published document, and a config naming that root.
async fn fixture() -> Fixture {
    let temp = tempfile::TempDir::new().expect("temporary root");
    let root = temp.path().join("root");
    let authorities = open_authorities(&root).await;
    let repos = TenantRepos::new(Arc::clone(&authorities));
    let store = ok(repos.for_tenant(TENANT).await, "the tenant store");
    let attempt = store.begin_attempt().await.expect("an attempt");
    let staged = store
        .stage(StageRequest {
            document: &document(),
            path: "docs/spec.a.md",
            bytes: b"---\ncanonical_path: docs/spec.a.md\nsummary: one revision\n---\n\n\
                     # spec.a\n\n## rule {#rule kind=policy}\n\nkeep 30 days.\n",
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("a staged candidate");
    store.publish(&attempt, &staged).await.expect("a head");
    // The connection holds the database's page cache: until it closes, its checkpoint can rewrite
    // anything an assertion writes over the file. The command reopens what it needs.
    let db = ok(authorities.for_tenant(TENANT).await, "the tenant database");
    db.connection.close().await.expect("close the tenant");
    drop(store);
    drop(repos);
    drop(authorities);

    let seed = temp.path().join("daemon.seed");
    std::fs::write(&seed, "0".repeat(64)).expect("the seed file");
    // Config load refuses a world-readable seed, the same guard the real start enforces.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&seed, std::fs::Permissions::from_mode(0o600))
            .expect("the seed file's mode");
    }
    std::fs::create_dir_all(temp.path().join("journal")).expect("the journal root");
    let config = temp.path().join("daemon.toml");
    std::fs::write(
        &config,
        format!(
            "store_path = \"{}\"\nsocket_path = \"{}\"\nhost_id = \"host-rebuild\"\n\n\
             [identity]\nseed_file = \"{}\"\n\n[journal]\ndir = \"{}\"\n",
            root.display(),
            temp.path().join("unused.sock").display(),
            seed.display(),
            temp.path().join("journal").display(),
        ),
    )
    .expect("the config file");

    Fixture {
        root: lock::canonical_store_path(&root).expect("the canonical root"),
        _temp: temp,
        config,
    }
}

/// Reopening the tenant the way a caller after the command would, so an assertion reads what the
/// command left and not what the fixture held.
async fn reopened(fixture: &Fixture) -> (ConnectionHandle, Arc<GitDocumentStore>) {
    let authorities = open_authorities(&fixture.root).await;
    let repos = TenantRepos::new(Arc::clone(&authorities));
    let db = ok(authorities.for_tenant(TENANT).await, "the reopened tenant");
    let store = ok(repos.for_tenant(TENANT).await, "the reopened store");
    (db.connection.clone(), store)
}

#[tokio::test]
async fn the_command_rebuilds_a_tenant_the_root_holds() {
    let fixture = fixture().await;

    let report = rebuild::rebuild(&fixture.config, TENANT)
        .await
        .expect("the rebuild succeeds");
    assert_eq!(
        report.dropped,
        projection::DERIVED_SET.len(),
        "every present derived table is dropped"
    );
    assert_eq!(report.replayed, 1, "the tenant's one document is replayed");

    let (connection, _store) = reopened(&fixture).await;
    let stored = ok(
        projection::read_document(&connection, COLLECTION, "spec.a").await,
        "the projection read",
    )
    .expect("the document is projected at its head");
    assert_eq!(stored.document.version, 1, "the replay adopted the head");
}

/// A tenant name the root does not hold is refused before anything is created: `for_tenant`
/// would materialize `acm` as a fresh database and repository and report a rebuild of nothing.
#[tokio::test]
async fn a_misspelled_tenant_is_refused_and_creates_nothing() {
    let fixture = fixture().await;

    let error = rebuild::rebuild(&fixture.config, TYPO)
        .await
        .expect_err("the misspelled tenant is refused");
    let DaemonError::Store(message) = &error else {
        panic!("expected a store refusal, got {error:?}");
    };
    assert!(
        message.contains(TYPO),
        "the refusal names the tenant: {message}"
    );
    assert!(
        message.contains("not found"),
        "the refusal says the tenant was not found: {message}"
    );

    let tenants = fixture.root.join("tenants");
    assert!(
        !tenants.join(TYPO).exists(),
        "no directory was created for the misspelled tenant"
    );
    assert!(
        !tenants.join(TYPO).join("authority.sqlite3").exists(),
        "no authority database was created"
    );
    assert!(
        !tenants.join(TYPO).join("knowledge.git").exists(),
        "no repository was created"
    );
    // The tenant the root does hold is untouched, and the command still works for it.
    let report = rebuild::rebuild(&fixture.config, TENANT)
        .await
        .expect("the held tenant still rebuilds");
    assert_eq!(report.replayed, 1);
}

/// The same typo against a root that does not exist yet: the check is the command's first act,
/// judged from the config's raw path, so even the root's `lock` file and `tenants` directory —
/// which the lock and the authority open would create — are never written.
#[tokio::test]
async fn a_misspelled_tenant_against_an_absent_root_creates_nothing() {
    let temp = tempfile::TempDir::new().expect("temporary root");
    let absent_root = temp.path().join("nowhere");
    let config = temp.path().join("daemon.toml");
    let seed = temp.path().join("daemon.seed");
    std::fs::write(&seed, "0".repeat(64)).expect("the seed file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&seed, std::fs::Permissions::from_mode(0o600))
            .expect("the seed file's mode");
    }
    std::fs::create_dir_all(temp.path().join("journal")).expect("the journal root");
    std::fs::write(
        &config,
        format!(
            "store_path = \"{}\"\nsocket_path = \"{}\"\nhost_id = \"host-rebuild\"\n\n\
             [identity]\nseed_file = \"{}\"\n\n[journal]\ndir = \"{}\"\n",
            absent_root.display(),
            temp.path().join("unused.sock").display(),
            seed.display(),
            temp.path().join("journal").display(),
        ),
    )
    .expect("the config file");

    let error = rebuild::rebuild(&config, TYPO)
        .await
        .expect_err("the misspelled tenant is refused");
    let DaemonError::Store(message) = &error else {
        panic!("expected a store refusal, got {error:?}");
    };
    assert!(
        message.contains(TYPO) && message.contains("not found"),
        "{message}"
    );
    assert!(
        !absent_root.exists(),
        "the authority root itself was never created: {absent_root:?}"
    );
}

/// A lock another process holds refuses the command with the held-lock exit code, and releases
/// the command to run once the lock does.
#[tokio::test]
async fn a_lock_another_process_holds_refuses_the_command() {
    let fixture = fixture().await;
    let lock = StoreLock::acquire(&fixture.root).expect("the test holds the lock");

    let error = rebuild::rebuild(&fixture.config, TENANT)
        .await
        .expect_err("the held lock refuses the command");
    assert!(
        matches!(error, DaemonError::LockHeld(_)),
        "the held lock is its own refusal: {error:?}"
    );
    drop(lock);

    let report = rebuild::rebuild(&fixture.config, TENANT)
        .await
        .expect("the command runs once the lock is released");
    assert_eq!(report.replayed, 1);
}

/// A database the command cannot open fails as a storage error, the one "a document cannot be
/// projected" path the command can reach: the walk never starts, and nothing is reported as
/// rebuilt.
#[tokio::test]
async fn a_database_the_command_cannot_open_fails_as_a_store_error() {
    let fixture = fixture().await;
    let database = fixture
        .root
        .join("tenants")
        .join(TENANT)
        .join("authority.sqlite3");
    // A file smaller than one page is treated by SQLite as an empty database and quietly
    // re-initialized, so the corruption is a full page of non-SQLite bytes: every later read
    // answers SQLITE_NOTADB instead of a fresh schema.
    std::fs::write(&database, vec![0xAB; 4096]).expect("the authority file corrupted");
    // A live `-wal` replays its frames over the corrupt main file on the next open — the one
    // recovery WAL exists for — so the corruption removes any sidecar the pool left behind.
    for sidecar in ["authority.sqlite3-wal", "authority.sqlite3-shm"] {
        let path = fixture.root.join("tenants").join(TENANT).join(sidecar);
        if path.exists() {
            std::fs::remove_file(&path).expect("the sidecar removed");
        }
    }

    let error = rebuild::rebuild(&fixture.config, TENANT)
        .await
        .expect_err("an unopenable database refuses the command");
    assert!(
        matches!(error, DaemonError::Store(_)),
        "the unopenable database is a storage refusal: {error:?}"
    );
}

/// The binary's exit codes, run as an operator runs them: success 0, a held lock 2, every other
/// refusal 1. The library tests above pin the refusals; this one pins the mapping that turns
/// them into the process's exit code.
mod binary {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use mindcore_daemon::lock::{self, StoreLock};

    /// Runs `rebuild` exactly as an operator types it, and answers the exit code.
    fn run(config: &Path, tenant: &str) -> i32 {
        Command::new(env!("CARGO_BIN_EXE_mindcore-daemon"))
            .arg("rebuild")
            .arg("--config")
            .arg(config)
            .arg("--tenant")
            .arg(tenant)
            .output()
            .expect("start the rebuild command")
            .status
            .code()
            .expect("the command was not killed by a signal")
    }

    fn config(root: &Path) -> PathBuf {
        let config = root.parent().unwrap().join("binary.toml");
        std::fs::write(
            &config,
            format!(
                "store_path = \"{}\"\nsocket_path = \"{}\"\nhost_id = \"host-binary\"\n\n\
                 [identity]\nseed_file = \"{}\"\n\n[journal]\ndir = \"{}\"\n",
                root.display(),
                root.parent().unwrap().join("unused.sock").display(),
                root.parent().unwrap().join("binary.seed").display(),
                root.parent().unwrap().join("journal").display(),
            ),
        )
        .expect("the config file");
        config
    }

    #[tokio::test]
    async fn the_exit_codes_follow_the_refusals() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let root = temp.path().join("root");
        let authorities = std::sync::Arc::new(
            match mindcore_sqlite::TenantAuthorities::open(root.clone()).await {
                spoke_operations::SpokeResult::Ok(authorities) => authorities,
                spoke_operations::SpokeResult::Reject(_) => panic!("the authority root"),
            },
        );
        let repos =
            mindcore_runtime::spoke::entry::TenantRepos::new(std::sync::Arc::clone(&authorities));
        match repos.for_tenant("acme").await {
            spoke_operations::SpokeResult::Ok(_) => {}
            spoke_operations::SpokeResult::Reject(_) => panic!("the tenant store"),
        }
        drop(repos);
        drop(authorities);

        let seed = temp.path().join("binary.seed");
        std::fs::write(&seed, "0".repeat(64)).expect("the seed file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&seed, std::fs::Permissions::from_mode(0o600))
                .expect("the seed file's mode");
        }
        std::fs::create_dir_all(temp.path().join("journal")).expect("the journal root");
        let config = config(&lock::canonical_store_path(&root).expect("the canonical root"));

        // A misspelled tenant: refused before anything is created, exit 1.
        assert_eq!(run(&config, "acm"), 1, "a store refusal exits 1");

        // A lock another process holds: the held-lock exit code, 2.
        let canonical = mindcore_daemon::lock::canonical_store_path(&root).expect("canonical");
        let lock = StoreLock::acquire(&canonical).expect("the test holds the lock");
        assert_eq!(run(&config, "acme"), 2, "a held lock exits 2");
        drop(lock);

        // The plain rebuild of a tenant the root holds: success.
        assert_eq!(run(&config, "acme"), 0, "a rebuild exits 0");
    }
}

/// The `rebuild` subcommand names **every** anchor its evidence pass could not classify on stderr
/// and exits 3 — D25's report reaching the operator, so an unattended rebuild cannot pass with
/// part of the derived set unanswered.
///
/// Two anchors, unclassifiable for the two different reasons this pass has: one cites a section the
/// cited version does not carry, the other cites a version the chain does not carry at all. Their
/// owner ids, sections and versions differ, so a report that named only the first would fail below.
///
/// Each named anchor also carries the repair that applies to it: `ke_ghost` cites a section its
/// version does not carry and `ke_lost` a version the chain does not carry, so **both** are invalid
/// references — no read and no rebuild supplies them — and the report says so rather than promising
/// a recovery that cannot happen.
///
/// Mutation: exit `SUCCESS` on unclassifiable anchors, drop the naming, report only one anchor, or
/// promise a rebuild for an invalid reference, and the assertions below fail.
#[tokio::test]
async fn the_command_names_unclassifiable_anchors_and_exits_three() {
    let fixture = fixture().await;
    {
        let (connection, _store) = reopened(&fixture).await;
        let mut lease = connection.acquire().await.expect("the tenant's connection");
        // (owner id, section, version): `ghost` is absent from v1's compiled document, and v9 is
        // absent from the chain.
        for (owner, section, version) in [("ke_ghost", "ghost", 1), ("ke_lost", "rule", 9)] {
            let payload = serde_json::json!({
                "body": {"summary": "an anchored owner"},
                "canonical_name": format!("{owner} name"),
                "entry_id": owner,
                "entry_type": "claim",
                "extensions": {},
                "modules": {},
                "schema_version": 1,
                "source_anchor": {
                    "schema_version": 1,
                    "source_id": "docs/spec.a.md",
                    "extensions": {"mindcore": {"document_anchor": {
                        "collection": COLLECTION,
                        "entry_id": "spec.a",
                        "version": version,
                        "section": section,
                    }}},
                },
                "status": "confirmed",
            });
            sqlx::query(
                "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
                 updated_at) VALUES (?, ?, 1, ?, '2026-12-01T00:00:00Z', \
                 '2026-12-01T00:00:00Z')",
            )
            .bind(COLLECTION)
            .bind(owner)
            .bind(payload.to_string())
            .execute(&mut *lease)
            .await
            .expect("the owner row");
        }
        drop(lease);
        connection.close().await.expect("close the tenant");
    }

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_mindcore-daemon"))
        .args([
            "rebuild",
            "--config",
            fixture.config.to_str().expect("the config path"),
            "--tenant",
            TENANT,
        ])
        .output()
        .expect("the rebuild binary runs");

    assert_eq!(
        output.status.code(),
        Some(3),
        "exit 3 on unclassifiable anchors, got {}",
        output.status
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unclassifiable anchor"), "{stderr}");
    for (owner, section, version) in [("ke_ghost", "ghost", 1), ("ke_lost", "rule", 9)] {
        let line = stderr
            .lines()
            .find(|line| {
                line.contains("unclassifiable anchor")
                    && line.contains(owner)
                    && line.contains(section)
                    && line.contains(&format!("citing version {version}"))
            })
            .unwrap_or_else(|| {
                panic!("{owner} at section {section} citing v{version} is named: {stderr}")
            });
        assert!(
            line.contains("invalid reference"),
            "the line names the gap as invalid: {line}"
        );
        // The line must not also offer the repair that cannot work. A message that named both
        // would pass a mere `contains` and send the operator round the loop this split exists to
        // end.
        assert!(
            !line.contains("recoverable"),
            "the invalid line does not also promise a recovery: {line}"
        );
        assert!(
            !line.contains("rebuild"),
            "the invalid line does not promise a rebuild: {line}"
        );
    }
}

/// A tenant authority a newer build wrote is refused with the schema kind and version, so an
/// operator can tell a downgrade from a dirty or divergent history.
#[tokio::test]
async fn a_newer_tenant_authority_names_its_schema_kind_and_version() {
    use sqlx::Connection as _;

    let fixture = fixture().await;
    let database = fixture
        .root
        .join("tenants")
        .join(TENANT)
        .join("authority.sqlite3");
    // An outside writer's own connection: a pool would need a SQLx runtime feature the libraries
    // no longer enable, and one connection is all this seed needs.
    let mut writer = sqlx::sqlite::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(&database),
    )
    .await
    .expect("open a raw connection on the tenant authority");
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (9999, 'newer than this build', TRUE, X'00', -1)",
    )
    .execute(&mut writer)
    .await
    .expect("record a version this build does not embed");
    writer.close().await.expect("close the outside writer");

    let error = rebuild::rebuild(&fixture.config, TENANT)
        .await
        .expect_err("a newer tenant authority is refused");
    let DaemonError::Store(message) = &error else {
        panic!("expected a store refusal, got {error:?}");
    };
    assert!(
        message.contains("schema_newer"),
        "the typed kind is named: {message}"
    );
    assert!(
        message.contains("9999"),
        "the offending version is named: {message}"
    );
    assert!(
        message.contains("applied") && message.contains("embedded"),
        "the compared sets are named: {message}"
    );
}
