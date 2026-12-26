//! Real multi-process falsifier tests for Route B (single-writer + unlimited readers).
//!
//! Spawns actual child OS processes via `std::env::current_exe()` so advisory `flock` ownership
//! on `.<db-file-name>.writer.lock`, macOS WAL `-shm` + `PRAGMA query_only = ON` behavior, and `SIGKILL`
//! crash recovery are exercised across distinct kernel process boundaries.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use mindcore_sqlite::{
    AccessMode, MindStore, OpenMode, SchemaRefusalKind, StoreError, TransactionGuard,
};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};

const ROLE_ENV: &str = "MINDCORE_MP_ROLE";
const DB_PATH_ENV: &str = "MINDCORE_MP_DB_PATH";
const OPEN_MODE_ENV: &str = "MINDCORE_MP_OPEN_MODE";
const HELPER_TEST_NAME: &str = "mp_child_helper";

fn writer_lock_path(db: &Path) -> PathBuf {
    let parent = db.parent().expect("db has a parent directory");
    let leaf = db
        .file_name()
        .expect("db has a file name")
        .to_string_lossy();
    parent.join(format!(".{leaf}.writer.lock"))
}

fn dir_entries(dir: &Path) -> Vec<String> {
    let mut entries: Vec<String> = std::fs::read_dir(dir)
        .expect("read store directory")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    entries.sort();
    entries
}

fn spawn_child(role: &str, db: &Path, mode: &str) -> (Child, ChildStdin, BufReader<ChildStdout>) {
    let exe = std::env::current_exe().expect("current test executable");
    let mut child = Command::new(exe)
        .arg("--exact")
        .arg(HELPER_TEST_NAME)
        .arg("--nocapture")
        .env(ROLE_ENV, role)
        .env(DB_PATH_ENV, db)
        .env(OPEN_MODE_ENV, mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn child process");
    let stdin = child.stdin.take().expect("child stdin");
    let stdout = BufReader::new(child.stdout.take().expect("child stdout"));
    (child, stdin, stdout)
}

fn read_signal(stdout: &mut BufReader<ChildStdout>, expected_prefix: &str) -> String {
    let mut line = String::new();
    loop {
        line.clear();
        let n = stdout.read_line(&mut line).expect("read child stdout");
        assert!(n > 0, "child exited before sending {expected_prefix:?}");
        let trimmed = line.trim();
        if trimmed.starts_with(expected_prefix) {
            return trimmed.to_owned();
        }
    }
}

fn send_cmd(stdin: &mut ChildStdin, cmd: &str) {
    writeln!(stdin, "{cmd}").expect("write child stdin");
    stdin.flush().expect("flush child stdin");
}

fn read_line_blocking() -> String {
    let mut line = String::new();
    let n = std::io::stdin()
        .read_line(&mut line)
        .expect("read parent stdin");
    assert!(n > 0, "parent closed stdin unexpectedly");
    line.trim().to_owned()
}

fn emit(msg: &str) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{msg}").expect("write stdout");
    out.flush().expect("flush stdout");
}

fn parse_mode(raw: &str) -> OpenMode {
    match raw {
        "rw" => OpenMode::ReadWrite,
        "ro" => OpenMode::ReadOnly,
        "auto" => OpenMode::Auto,
        other => panic!("unexpected open mode {other:?}"),
    }
}

/// Entrypoint invoked inside child OS processes spawned by the parent tests below.
#[tokio::test]
async fn mp_child_helper() {
    let Ok(role) = std::env::var(ROLE_ENV) else {
        return;
    };
    let db = PathBuf::from(std::env::var(DB_PATH_ENV).expect("db path env"));
    let mode = parse_mode(&std::env::var(OPEN_MODE_ENV).unwrap_or_else(|_| "rw".to_owned()));

    match role.as_str() {
        "writer" => child_writer(&db, mode).await,
        "reader" => child_reader(&db, mode).await,
        "shared_sqlite" => child_shared_sqlite(&db, mode).await,
        "sigkill_writer" => child_sigkill_writer(&db).await,
        "promoter" => child_promoter(&db).await,
        "lock_holder" => child_lock_holder(&db).await,
        other => panic!("unknown child role {other:?}"),
    }
}

async fn child_writer(db: &Path, mode: OpenMode) {
    let store = MindStore::open_with_mode(db, mode)
        .await
        .expect("writer opens store");
    assert_eq!(store.access_mode(), AccessMode::ReadWrite);
    assert_eq!(store.connection().access_mode(), AccessMode::ReadWrite);

    {
        let mut lease = store.connection().acquire().await.expect("writer lease");
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("begin schema tx");
        sqlx::query("CREATE TABLE mp_probe (id INTEGER PRIMARY KEY, val TEXT NOT NULL)")
            .execute(&mut **tx)
            .await
            .expect("create mp_probe");
        for i in 0..10_i64 {
            sqlx::query("INSERT INTO mp_probe (id, val) VALUES (?1, ?2)")
                .bind(i)
                .bind(format!("batch-1-{i}"))
                .execute(&mut **tx)
                .await
                .expect("insert batch 1 row");
        }
        tx.commit().await.expect("commit batch 1");
    }
    emit("READY_1");

    let cmd = read_line_blocking();
    assert_eq!(cmd, "WRITE_2");
    for batch in 1..=5_i64 {
        let mut lease = store.connection().acquire().await.expect("writer lease");
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("begin batch tx");
        for offset in 0..10_i64 {
            let id = batch * 10 + offset;
            sqlx::query("INSERT INTO mp_probe (id, val) VALUES (?1, ?2)")
                .bind(id)
                .bind(format!("batch-{}-{offset}", batch + 1))
                .execute(&mut **tx)
                .await
                .expect("insert batch row");
        }
        tx.commit().await.expect("commit batch");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    emit("READY_2");

    let cmd = read_line_blocking();
    assert_eq!(cmd, "EXIT");
    store.close().await;
}

async fn child_reader(db: &Path, mode: OpenMode) {
    let store = MindStore::open_with_mode(db, mode)
        .await
        .expect("reader opens store");
    assert_eq!(store.access_mode(), AccessMode::ReadOnly);
    assert_eq!(store.connection().access_mode(), AccessMode::ReadOnly);

    // Verify initial batch is visible.
    {
        let mut lease = store.connection().acquire().await.expect("reader lease");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mp_probe")
            .fetch_one(&mut *lease)
            .await
            .expect("read batch 1 count");
        assert_eq!(count, 10);

        // 1. fenced_until refuses before touching SQLite.
        let fence_err = lease
            .fenced_until(Instant::now() + Duration::from_secs(2), |_| (), |_| true)
            .expect_err("fenced_until must fail on read-only lease");
        assert!(
            matches!(fence_err, StoreError::ReadOnly),
            "expected StoreError::ReadOnly, got {fence_err:?}"
        );

        // 2. TransactionGuard::begin with BEGIN IMMEDIATE refuses before touching SQLite.
        let tx_err = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .err()
            .expect("BEGIN IMMEDIATE must fail on read-only lease");
        assert!(
            tx_err.to_string().contains("read-only"),
            "expected read-only error, got {tx_err:?}"
        );

        // 3. Raw SQL write is rejected by SQLite itself via PRAGMA query_only = ON.
        let raw_err = sqlx::query("INSERT INTO mp_probe (id, val) VALUES (99999, 'illegal')")
            .execute(&mut *lease)
            .await
            .expect_err("PRAGMA query_only = ON must reject raw SQL write");
        assert!(
            raw_err
                .to_string()
                .to_ascii_lowercase()
                .contains("readonly"),
            "expected SQLite readonly error, got {raw_err:?}"
        );
    }
    emit("READER_CHECKED_1");

    // Continuously read until all 60 rows written by Child A are observed with zero SQLITE_BUSY.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut last_count = 10_i64;
    let mut polls = 0_usize;
    while last_count < 60 {
        assert!(
            Instant::now() < deadline,
            "reader timed out waiting for writer commits (last_count={last_count})"
        );
        let mut lease = store.connection().acquire().await.expect("reader lease");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mp_probe")
            .fetch_one(&mut *lease)
            .await
            .expect("concurrent read must succeed without SQLITE_BUSY");
        assert!(count >= last_count, "row count must be monotonic");
        last_count = count;
        polls += 1;
        drop(lease);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    emit(&format!("READER_OBSERVED_ALL:{polls}"));

    let cmd = read_line_blocking();
    assert_eq!(cmd, "EXIT");
    store.close().await;
}

async fn child_shared_sqlite(db: &Path, mode: OpenMode) {
    let store = MindStore::open_with_mode(db, mode)
        .await
        .expect("shared sqlite opens store");
    assert_eq!(store.access_mode(), AccessMode::SharedSqlite);
    assert_eq!(store.connection().access_mode(), AccessMode::SharedSqlite);
    store
        .ensure_sqlite_writable()
        .expect("ensure_sqlite_writable must allow SharedSqlite");
    assert!(
        matches!(store.ensure_exclusive_writer(), Err(StoreError::ReadOnly)),
        "ensure_exclusive_writer must refuse SharedSqlite"
    );

    // Concurrent SQLite atomic writes succeed via BEGIN IMMEDIATE + busy_timeout(5s).
    for i in 0..50_i64 {
        let mut lease = store.connection().acquire().await.expect("shared lease");
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("begin immediate on SharedSqlite");
        sqlx::query("INSERT INTO mp_probe (id, val) VALUES (?1, ?2)")
            .bind(10_000 + i)
            .bind(format!("shared-{i}"))
            .execute(&mut **tx)
            .await
            .expect("insert on SharedSqlite");
        tx.commit().await.expect("commit on SharedSqlite");
    }
    emit("SHARED_WRITES_DONE");

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(
            Instant::now() < deadline,
            "shared sqlite timed out waiting for writer commits"
        );
        let mut lease = store.connection().acquire().await.expect("shared lease");
        let writer_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mp_probe WHERE id < 10000")
            .fetch_one(&mut *lease)
            .await
            .expect("read writer rows");
        let shared_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM mp_probe WHERE id >= 10000")
                .fetch_one(&mut *lease)
                .await
                .expect("read shared rows");
        assert_eq!(shared_rows, 50);
        if writer_rows >= 60 {
            break;
        }
        drop(lease);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    emit("SHARED_OBSERVED_ALL");

    let cmd = read_line_blocking();
    assert_eq!(cmd, "EXIT");
    store.close().await;
}

async fn child_sigkill_writer(db: &Path) {
    let store = MindStore::open(db).await.expect("sigkill writer opens");
    {
        let mut lease = store.connection().acquire().await.expect("writer lease");
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("begin tx");
        sqlx::query("CREATE TABLE mp_probe (id INTEGER PRIMARY KEY, val TEXT NOT NULL)")
            .execute(&mut **tx)
            .await
            .expect("create table");
        sqlx::query("INSERT INTO mp_probe (id, val) VALUES (1, 'before-kill')")
            .execute(&mut **tx)
            .await
            .expect("insert sentinel");
        tx.commit().await.expect("commit before-kill");
    }
    emit("WRITER_READY");
    // Park until parent sends SIGKILL.
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

async fn child_promoter(db: &Path) {
    let store = MindStore::open_with_mode(db, OpenMode::Auto)
        .await
        .expect("promoter opens auto");
    assert_eq!(store.access_mode(), AccessMode::SharedSqlite);

    let contended = store
        .try_promote_writer()
        .await
        .expect_err("promotion must fail while writer holds lock");
    assert!(
        matches!(contended, StoreError::WriterLocked(_)),
        "expected WriterLocked, got {contended:?}"
    );
    assert_eq!(store.access_mode(), AccessMode::SharedSqlite);

    // Handle remains usable in SharedSqlite mode (both read and atomic SQLite write) after
    // refused promotion.
    {
        let mut lease = store.connection().acquire().await.expect("shared lease");
        let val: String = sqlx::query_scalar("SELECT val FROM mp_probe WHERE id = 1")
            .fetch_one(&mut *lease)
            .await
            .expect("read before-kill");
        assert_eq!(val, "before-kill");
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("begin write after failed promote");
        sqlx::query("INSERT INTO mp_probe (id, val) VALUES (10, 'shared-after-refused-promote')")
            .execute(&mut **tx)
            .await
            .expect("insert after failed promote");
        tx.commit().await.expect("commit after failed promote");
    }
    emit("CONTENDED_OK");

    let cmd = read_line_blocking();
    assert_eq!(cmd, "PROMOTE");
    let promoted = store
        .try_promote_writer()
        .await
        .expect("promotion succeeds after SIGKILL");
    assert_eq!(promoted, AccessMode::ReadWrite);
    assert_eq!(store.access_mode(), AccessMode::ReadWrite);
    assert_eq!(store.connection().access_mode(), AccessMode::ReadWrite);

    {
        let mut lease = store.connection().acquire().await.expect("promoted lease");
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("begin post-promote write");
        sqlx::query("INSERT INTO mp_probe (id, val) VALUES (2, 'after-promote')")
            .execute(&mut **tx)
            .await
            .expect("insert after-promote");
        tx.commit().await.expect("commit after-promote");
    }
    store.close().await;
    emit("PROMOTED_OK");
}

async fn child_lock_holder(db: &Path) {
    let store = MindStore::open(db).await.expect("lock holder opens");
    emit("LOCK_HELD");
    let cmd = read_line_blocking();
    assert_eq!(cmd, "EXIT");
    store.close().await;
}

#[tokio::test]
async fn test_a_writer_and_multiple_readers_no_busy_and_readonly_refused() {
    let temp = tempfile::tempdir().expect("tempdir");
    let db = temp.path().join("store.sqlite3");

    let (mut writer, mut writer_in, mut writer_out) = spawn_child("writer", &db, "auto");
    read_signal(&mut writer_out, "READY_1");

    // Verify companion writer lock exists and is exclusively held with mode 0600 on Unix.
    let lock_path = writer_lock_path(&db);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&lock_path)
            .expect("writer lock exists")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "companion writer lock must be owner-only");
    }
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open writer lock");
    assert!(
        matches!(lock_file.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        "companion writer lock must be held by writer process"
    );
    drop(lock_file);

    // A second ReadWrite opener in another process (here, parent) is refused with WriterLocked.
    let rw_err = MindStore::open(&db)
        .await
        .err()
        .expect("second writer must be refused");
    assert!(
        matches!(rw_err, StoreError::WriterLocked(_)),
        "expected WriterLocked, got {rw_err:?}"
    );

    let (mut reader_ro, mut reader_ro_in, mut reader_ro_out) = spawn_child("reader", &db, "ro");

    read_signal(&mut reader_ro_out, "READER_CHECKED_1");

    let before_bytes = std::fs::read(&db).expect("read db bytes");
    let wal = db.with_file_name("store.sqlite3-wal");
    let before_wal = std::fs::read(&wal).unwrap_or_default();

    // Spawn SharedSqlite only after reader_ro verifies the initial 10-row batch
    // and the baseline db/wal snapshot is captured.
    let (mut shared, mut shared_in, mut shared_out) = spawn_child("shared_sqlite", &db, "auto");

    // Trigger concurrent writes in Child A while ReadOnly polls and SharedSqlite writes 50 rows.
    send_cmd(&mut writer_in, "WRITE_2");
    read_signal(&mut shared_out, "SHARED_WRITES_DONE");
    read_signal(&mut writer_out, "READY_2");
    let obs_ro = read_signal(&mut reader_ro_out, "READER_OBSERVED_ALL:");
    read_signal(&mut shared_out, "SHARED_OBSERVED_ALL");
    assert!(obs_ro.starts_with("READER_OBSERVED_ALL:"));

    // Sanity check: Child A actually committed more data (readers' refused writes didn't break WAL).
    let after_bytes = std::fs::read(&db).expect("read db bytes after");
    let after_wal = std::fs::read(&wal).unwrap_or_default();
    assert!(
        after_bytes != before_bytes || after_wal != before_wal,
        "writer commits must advance db or wal"
    );

    send_cmd(&mut reader_ro_in, "EXIT");
    send_cmd(&mut shared_in, "EXIT");
    send_cmd(&mut writer_in, "EXIT");

    assert!(reader_ro.wait().expect("wait reader_ro").success());
    assert!(shared.wait().expect("wait shared_sqlite").success());
    assert!(writer.wait().expect("wait writer").success());
}

#[cfg(unix)]
#[tokio::test]
async fn test_b_sigkill_crash_recovery_and_promotion() {
    let temp = tempfile::tempdir().expect("tempdir");
    let db = temp.path().join("store.sqlite3");

    let (mut writer, _writer_in, mut writer_out) = spawn_child("sigkill_writer", &db, "rw");
    read_signal(&mut writer_out, "WRITER_READY");

    let (mut promoter, mut promoter_in, mut promoter_out) = spawn_child("promoter", &db, "auto");
    read_signal(&mut promoter_out, "CONTENDED_OK");

    // SIGKILL the active writer and wait for the kernel to reap it and release its flock.
    let pid = writer.id() as libc::pid_t;
    let rc = unsafe { libc::kill(pid, libc::SIGKILL) };
    assert_eq!(rc, 0, "kill(SIGKILL) failed");
    let status = writer.wait().expect("reap sigkilled writer");
    assert!(!status.success(), "sigkilled writer must not exit 0");

    send_cmd(&mut promoter_in, "PROMOTE");
    read_signal(&mut promoter_out, "PROMOTED_OK");
    assert!(promoter.wait().expect("wait promoter").success());

    // Verify both sentinels are intact.
    let store = MindStore::open(&db).await.expect("reopen after promotion");
    let mut lease = store.connection().acquire().await.expect("lease");
    let rows: Vec<(i64, String)> = sqlx::query_as("SELECT id, val FROM mp_probe ORDER BY id")
        .fetch_all(&mut *lease)
        .await
        .expect("read sentinel rows");
    assert_eq!(
        rows,
        vec![
            (1, "before-kill".to_owned()),
            (2, "after-promote".to_owned()),
            (10, "shared-after-refused-promote".to_owned()),
        ]
    );
    drop(lease);
    store.close().await;
}

#[tokio::test]
async fn test_c_read_only_refusals_and_zero_write_invariants() {
    // 1. Missing DB -> NotInitialized, zero files created.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let missing = temp.path().join("missing.sqlite3");
        let err = MindStore::open_read_only(&missing)
            .await
            .err()
            .expect("missing DB refused");
        assert!(
            matches!(err, StoreError::NotInitialized(_)),
            "expected NotInitialized, got {err:?}"
        );
        assert!(!missing.exists());
        assert!(dir_entries(temp.path()).is_empty());
    }

    // 2. Empty 0-byte DB -> NotInitialized, zero bytes & no sidecars/locks created.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let empty = temp.path().join("empty.sqlite3");
        std::fs::write(&empty, b"").expect("create 0-byte file");
        let entries_before = dir_entries(temp.path());
        let err = MindStore::open_read_only(&empty)
            .await
            .err()
            .expect("empty DB refused");
        assert!(
            matches!(err, StoreError::NotInitialized(_)),
            "expected NotInitialized, got {err:?}"
        );
        assert_eq!(std::fs::metadata(&empty).expect("empty meta").len(), 0);
        assert_eq!(dir_entries(temp.path()), entries_before);
    }

    // 3. DB missing latest migration -> MigrationRequired, exact bytes & dir entries unchanged.
    {
        let seed_dir = tempfile::tempdir().expect("seed tempdir");
        let seed_db = seed_dir.path().join("store.sqlite3");
        MindStore::open(&seed_db)
            .await
            .expect("seed db")
            .close()
            .await;

        // Copy the main DB file and any uncheckpointed WAL into a fresh dir (without
        // .mindcore-open.lock), checkpoint, remove the latest migration row, and switch to rollback
        // journal mode so we can verify zero bytes and zero new sidecar files on read-only refusal.
        let temp = tempfile::tempdir().expect("test tempdir");
        let old_db = temp.path().join("old.sqlite3");
        std::fs::copy(&seed_db, &old_db).expect("copy seed db");
        let seed_wal = seed_db.with_file_name("store.sqlite3-wal");
        if seed_wal.exists() {
            std::fs::copy(&seed_wal, old_db.with_file_name("old.sqlite3-wal"))
                .expect("copy seed wal");
        }
        {
            let opts = SqliteConnectOptions::new()
                .filename(&old_db)
                .create_if_missing(false);
            let mut conn = SqliteConnection::connect_with(&opts)
                .await
                .expect("raw connect");
            sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                .execute(&mut conn)
                .await
                .expect("checkpoint seed db");
            sqlx::query("PRAGMA journal_mode = DELETE")
                .fetch_one(&mut conn)
                .await
                .expect("switch fixture to rollback journal");
            let deleted = sqlx::query(
                "DELETE FROM _sqlx_migrations WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)",
            )
            .execute(&mut conn)
            .await
            .expect("remove latest migration row")
            .rows_affected();
            assert_eq!(
                deleted, 1,
                "expected exactly one latest migration row removed"
            );
            conn.close().await.expect("close fixture conn");
        }
        let bytes_before = std::fs::read(&old_db).expect("bytes before");
        let entries_before = dir_entries(temp.path());

        let err = MindStore::open_read_only(&old_db)
            .await
            .err()
            .expect("behind schema refused");
        match err {
            StoreError::MigrationRequired { applied, embedded } => {
                assert_eq!(applied.len() + 1, embedded.len());
            }
            other => panic!("expected MigrationRequired, got {other:?}"),
        }
        assert_eq!(
            std::fs::read(&old_db).expect("bytes after"),
            bytes_before,
            "read-only refusal must not modify database bytes"
        );
        assert_eq!(
            dir_entries(temp.path()),
            entries_before,
            "read-only refusal must not create lock or sidecar files"
        );
    }

    // 3b. User tables without _sqlx_migrations -> UnrecognizedSchema.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let foreign = temp.path().join("foreign.sqlite3");
        let opts = SqliteConnectOptions::new()
            .filename(&foreign)
            .create_if_missing(true);
        let mut conn = SqliteConnection::connect_with(&opts)
            .await
            .expect("raw connect");
        sqlx::query("CREATE TABLE unrelated (x INTEGER)")
            .execute(&mut conn)
            .await
            .expect("create unrelated");
        conn.close().await.expect("close foreign");
        let err = MindStore::open_read_only(&foreign)
            .await
            .err()
            .expect("foreign db refused");
        match err {
            StoreError::Schema(refusal) => {
                assert_eq!(refusal.kind, SchemaRefusalKind::UnrecognizedSchema);
            }
            other => panic!("expected UnrecognizedSchema, got {other:?}"),
        }
    }

    // 4. Symlink leaf DB -> refused on both ReadOnly and ReadWrite.
    #[cfg(unix)]
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let target = temp.path().join("target.sqlite3");
        MindStore::open(&target)
            .await
            .expect("create target")
            .close()
            .await;
        let link = temp.path().join("link.sqlite3");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");

        assert!(MindStore::open_read_only(&link).await.is_err());
        assert!(MindStore::open(&link).await.is_err());
    }

    // 5. Hard link DB (nlink() > 1) -> HardLinkRefused on both ReadOnly and ReadWrite.
    #[cfg(unix)]
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let original = temp.path().join("orig.sqlite3");
        MindStore::open(&original)
            .await
            .expect("create original")
            .close()
            .await;
        let hard = temp.path().join("hard.sqlite3");
        std::fs::hard_link(&original, &hard).expect("create hard link");

        let ro_err = MindStore::open_read_only(&hard)
            .await
            .err()
            .expect("ro hard link refused");
        assert!(
            matches!(ro_err, StoreError::HardLinkRefused(_)),
            "expected HardLinkRefused on ReadOnly, got {ro_err:?}"
        );

        let rw_err = MindStore::open(&hard)
            .await
            .err()
            .expect("rw hard link refused");
        assert!(
            matches!(rw_err, StoreError::HardLinkRefused(_)),
            "expected HardLinkRefused on ReadWrite, got {rw_err:?}"
        );
    }

    // 6. Non-regular .<db-file-name>.writer.lock (symlink and directory) -> refused.
    #[cfg(unix)]
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = temp.path().join("store.sqlite3");
        let target = temp.path().join("decoy");
        std::fs::write(&target, b"keep").expect("create decoy");
        let lock = writer_lock_path(&db);
        std::os::unix::fs::symlink(&target, &lock).expect("create symlink lock");

        assert!(matches!(
            MindStore::open(&db).await,
            Err(StoreError::Sqlx(sqlx::Error::Io(_)))
        ));
        assert!(matches!(
            MindStore::open_with_mode(&db, OpenMode::Auto).await,
            Err(StoreError::Sqlx(sqlx::Error::Io(_)))
        ));
        assert!(!db.exists(), "refused writer lock must not create db");
        assert_eq!(std::fs::read(&target).expect("decoy untouched"), b"keep");
    }
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = temp.path().join("store.sqlite3");
        let lock = writer_lock_path(&db);
        std::fs::create_dir(&lock).expect("create dir lock");

        assert!(matches!(
            MindStore::open(&db).await,
            Err(StoreError::Sqlx(sqlx::Error::Io(_)))
        ));
        assert!(matches!(
            MindStore::open_with_mode(&db, OpenMode::Auto).await,
            Err(StoreError::Sqlx(sqlx::Error::Io(_)))
        ));
        assert!(lock.is_dir(), "refused directory lock must survive");
        assert!(!db.exists(), "refused writer lock must not create db");
    }

    // 7. Cross-process WriterLocked refusal on OpenMode::ReadWrite.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = temp.path().join("store.sqlite3");
        let (mut holder, mut holder_in, mut holder_out) = spawn_child("lock_holder", &db, "rw");
        read_signal(&mut holder_out, "LOCK_HELD");

        let err = MindStore::open(&db)
            .await
            .err()
            .expect("contended ReadWrite must fail");
        assert!(
            matches!(err, StoreError::WriterLocked(_)),
            "expected WriterLocked, got {err:?}"
        );

        send_cmd(&mut holder_in, "EXIT");
        assert!(holder.wait().expect("wait lock holder").success());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_d_hardlinked_and_fifo_lock_files_are_refused_without_blocking() {
    // 1. Hard-linked companion writer lock is refused on ReadWrite and Auto.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = temp.path().join("store.sqlite3");
        let decoy = temp.path().join("decoy-lock");
        std::fs::write(&decoy, b"untouched").expect("create decoy lock");
        let lock = writer_lock_path(&db);
        std::fs::hard_link(&decoy, &lock).expect("create hard-linked writer lock");

        assert!(matches!(
            MindStore::open(&db).await,
            Err(StoreError::Sqlx(sqlx::Error::Io(ref e)))
                if e.kind() == std::io::ErrorKind::InvalidInput
        ));
        assert!(matches!(
            MindStore::open_with_mode(&db, OpenMode::Auto).await,
            Err(StoreError::Sqlx(sqlx::Error::Io(ref e)))
                if e.kind() == std::io::ErrorKind::InvalidInput
        ));
        assert!(!db.exists(), "hard-linked writer lock must not create db");
        assert_eq!(std::fs::read(&decoy).expect("read decoy"), b"untouched");
    }

    // 2. Hard-linked .mindcore-open.lock is refused on ReadOnly and ReadWrite.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = temp.path().join("store.sqlite3");
        MindStore::open(&db)
            .await
            .expect("seed store")
            .close()
            .await;
        let open_lock = temp.path().join(".mindcore-open.lock");
        let alias = temp.path().join("open-lock-hardlink");
        std::fs::hard_link(&open_lock, &alias).expect("hard-link open lock");

        assert!(matches!(
            MindStore::open_read_only(&db).await,
            Err(StoreError::Sqlx(sqlx::Error::Io(ref e)))
                if e.kind() == std::io::ErrorKind::InvalidInput
        ));
        assert!(matches!(
            MindStore::open(&db).await,
            Err(StoreError::Sqlx(sqlx::Error::Io(ref e)))
                if e.kind() == std::io::ErrorKind::InvalidInput
        ));
    }

    // 3. FIFO companion writer lock is refused without blocking on ReadWrite and Auto.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = temp.path().join("store.sqlite3");
        let lock = writer_lock_path(&db);
        let c_lock = std::ffi::CString::new(lock.as_os_str().as_encoded_bytes())
            .expect("valid CString lock path");
        let rc = unsafe { libc::mkfifo(c_lock.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());

        let rw_res = tokio::time::timeout(Duration::from_secs(2), MindStore::open(&db))
            .await
            .expect("FIFO writer lock must not block ReadWrite open");
        assert!(matches!(
            rw_res,
            Err(StoreError::Sqlx(sqlx::Error::Io(ref e)))
                if e.kind() == std::io::ErrorKind::InvalidInput
        ));

        let auto_res = tokio::time::timeout(
            Duration::from_secs(2),
            MindStore::open_with_mode(&db, OpenMode::Auto),
        )
        .await
        .expect("FIFO writer lock must not block Auto open");
        assert!(matches!(
            auto_res,
            Err(StoreError::Sqlx(sqlx::Error::Io(ref e)))
                if e.kind() == std::io::ErrorKind::InvalidInput
        ));
        assert!(!db.exists(), "FIFO writer lock must not create db");
    }
}

// Unlinking an open SQLite database file relies on POSIX unlink-while-open semantics;
// Windows NTFS rejects the delete with ERROR_SHARING_VIOLATION (os error 32).
#[cfg(unix)]
#[tokio::test]
async fn test_e_promote_after_external_delete_returns_not_initialized_without_recreating() {
    let temp = tempfile::tempdir().expect("tempdir");
    let db = temp.path().join("store.sqlite3");
    MindStore::open(&db)
        .await
        .expect("create store")
        .close()
        .await;

    let reader = MindStore::open_read_only(&db)
        .await
        .expect("open read-only store");
    assert_eq!(reader.access_mode(), AccessMode::ReadOnly);

    // Externally unlink the database and any WAL/SHM sidecars.
    std::fs::remove_file(&db).expect("unlink db");
    let _ = std::fs::remove_file(db.with_file_name("store.sqlite3-wal"));
    let _ = std::fs::remove_file(db.with_file_name("store.sqlite3-shm"));
    assert!(!db.exists());

    let err = reader
        .try_promote_writer()
        .await
        .expect_err("promotion after external deletion must fail");
    assert!(
        matches!(err, StoreError::NotInitialized(_)),
        "expected NotInitialized, got {err:?}"
    );
    assert!(!db.exists(), "promotion must not recreate a deleted db");
    assert_eq!(reader.access_mode(), AccessMode::ReadOnly);

    reader.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_f_concurrent_readwrite_and_auto_never_double_fail() {
    let temp = tempfile::tempdir().expect("tempdir");
    for round in 0..16 {
        let db = temp.path().join(format!("race-{round}.sqlite3"));
        // Seed so Auto's ReadOnly fallback always observes an initialized store.
        MindStore::open(&db).await.expect("seed db").close().await;

        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let rw_task = {
            let db = db.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            tokio::spawn(async move {
                barrier.wait().await;
                MindStore::open_with_mode(&db, OpenMode::ReadWrite).await
            })
        };
        let auto_task = {
            let db = db.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            tokio::spawn(async move {
                barrier.wait().await;
                MindStore::open_with_mode(&db, OpenMode::Auto).await
            })
        };

        let rw_res = rw_task.await.expect("rw task");
        let auto_res = auto_task.await.expect("auto task");

        match (rw_res, auto_res) {
            (Ok(rw), Ok(auto)) => {
                assert_eq!(rw.access_mode(), AccessMode::ReadWrite);
                assert_eq!(auto.access_mode(), AccessMode::SharedSqlite);
                auto.close().await;
                rw.close().await;
            }
            (Err(StoreError::AlreadyOpen(_)), Ok(auto)) => {
                assert_eq!(auto.access_mode(), AccessMode::ReadWrite);
                auto.close().await;
            }
            (rw_other, auto_other) => {
                panic!(
                    "round {round}: unexpected concurrent open outcome: rw={:?}, auto={:?}",
                    rw_other.as_ref().map(MindStore::access_mode),
                    auto_other.as_ref().map(MindStore::access_mode),
                );
            }
        }
    }
}
