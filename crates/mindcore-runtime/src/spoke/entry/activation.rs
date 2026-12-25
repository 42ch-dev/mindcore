//! Activation: the per-tenant seed and the marker read that gates a document write.
//!
//! [`activate`] runs `write-entry-orchestration.md` §6.3's one-transaction seed through
//! `mindcore_sqlite::entry::activate`: every row already in `knowledge_entries` under `spec.` gains
//! a `legacy_occupied` claim, then the `memory_provider_meta` marker is written. The marker read,
//! the seed and the marker write share one `BEGIN IMMEDIATE`, so a second run — a restart, or
//! another process opening the same tenant — reads the marker and writes nothing.
//! `legacy_occupied` is written once and never leaves the table: the seed is its only writer and
//! no rule un-reserves it, so a document can never shadow a live SQLite citation.
//!
//! [`require_activated`] is the gate's marker read (`tenant-authority.md` §3.3): a marker that is
//! absent, or present with any value other than [`ACTIVATION_ACTIVE`], refuses a document write as
//! `INVALID_INPUT {reason: ACTIVATION_REQUIRED}`, the wire spelling. Presence alone would admit
//! writes on a tenant whose seed never ran.
//! Before the marker exists a `spec.`-prefixed id stays a dynamic row and takes the SQLite path
//! unchanged; after it, every such id is in the claim inventory.
//!
//! **Wiring is deferred, deliberately.** Nothing calls [`require_activated`] or [`activate`] yet:
//! the daemon's startup call and the write path's gate check are `knowledge-write-admission`
//! tasks 2 and 6, which own the per-tenant selection and the wire split those call sites need. Until
//! they land, a document write is not refused with `ACTIVATION_REQUIRED` and no tenant is seeded
//! automatically. The gap is stated here so it is visible rather than implied, and the plan that
//! closes it is named.

use mindcore_sqlite::entry;
use mindcore_sqlite::ConnectionHandle;
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};

/// `details.reason` of a document write refused because its tenant has not activated.
pub const ACTIVATION_REQUIRED: &str = "ACTIVATION_REQUIRED";

/// Run the activation transaction for one tenant, answering how many `spec.` rows it seeded.
///
/// Zero answers either an already-active tenant or one with no `spec.` row to seed; both leave the
/// marker in place, so a caller that needs to know which case it was reads the marker first.
pub async fn activate(connection: &ConnectionHandle) -> SpokeResult<u64> {
    if connection.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
        return crate::spoke::reject::read_only_secondary();
    }
    entry::activate(connection).await
}

/// Refuse a document write unless this tenant's activation marker holds the active value
/// (`tenant-authority.md` §3.3).
///
/// The gate and the activation transaction agree on the same rule: only [`entry::ACTIVATION_ACTIVE`]
/// is activation, and a row carrying anything else is one the seed never wrote — so `activate`
/// repairs it by seeding and overwriting rather than treating it as done.
pub async fn require_activated(connection: &ConnectionHandle) -> SpokeResult<()> {
    match entry::is_activated(connection).await {
        SpokeResult::Ok(true) => SpokeResult::Ok(()),
        SpokeResult::Ok(false) => {
            let mut details = serde_json::Map::new();
            details.insert(
                "reason".to_string(),
                serde_json::Value::String(ACTIVATION_REQUIRED.to_string()),
            );
            spoke_reject(
                SpokeRejectCode::InvalidInput,
                "this tenant has not activated its knowledge claims".to_string(),
                Some(details),
            )
        }
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mindcore_sqlite::entry::{read_claim, ClaimState, ACTIVATION_KEY};
    use mindcore_sqlite::{TenantAuthorities, TenantDb};
    use std::sync::Arc;
    use tempfile::TempDir;

    const COLLECTION: &str = "persona";

    struct Fixture {
        _temp: TempDir,
        _authorities: Arc<TenantAuthorities>,
        db: Arc<TenantDb>,
    }

    async fn fixture() -> Fixture {
        let temp = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(temp.path().join("root")).await,
            "the authority root",
        ));
        let db = expect_ok(authorities.for_tenant("acme").await, "acme");
        Fixture {
            _temp: temp,
            _authorities: authorities,
            db,
        }
    }

    fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
        }
    }

    fn expect_reject<T: std::fmt::Debug>(
        result: SpokeResult<T>,
        context: &str,
    ) -> spoke_operations::SpokeReject {
        match result {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(value) => panic!("{context}: expected a refusal, got {value:?}"),
        }
    }

    fn reason(reject: &spoke_operations::SpokeReject) -> Option<&str> {
        reject.details.as_ref()?.get("reason")?.as_str()
    }

    /// An existing SQLite row, written the way the dynamic path writes one.
    async fn insert_entry(connection: &mindcore_sqlite::ConnectionHandle, entry_id: &str) {
        sqlx::query(
            "INSERT INTO knowledge_entries (\
                 collection, entry_id, revision, payload, created_at, updated_at\
             ) VALUES (?, ?, 1, '{}', 'now', 'now')",
        )
        .bind(COLLECTION)
        .bind(entry_id)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("an existing row");
    }

    async fn count(connection: &mindcore_sqlite::ConnectionHandle, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect(sql)
    }

    #[tokio::test]
    async fn activation_seeds_every_existing_spec_row_and_a_second_run_writes_nothing() {
        let fixture = fixture().await;
        let connection = &fixture.db.connection;
        insert_entry(connection, "spec.a").await;
        insert_entry(connection, "persona.1").await;

        assert_eq!(
            expect_ok(activate(connection).await, "activate"),
            1,
            "every existing spec. row is seeded"
        );
        let claim = expect_ok(
            read_claim(connection, COLLECTION, "spec.a").await,
            "read the seeded claim",
        )
        .expect("the seeded claim");
        assert_eq!(claim.state, ClaimState::LegacyOccupied);
        assert_eq!(
            (claim.principal_id, claim.request_id),
            (None, None),
            "a legacy claim has no reservation owner"
        );
        assert!(
            expect_ok(
                read_claim(connection, COLLECTION, "persona.1").await,
                "read the dynamic id"
            )
            .is_none(),
            "an unprefixed id stays a dynamic row"
        );

        assert_eq!(
            expect_ok(activate(connection).await, "a second activation"),
            0,
            "a second run seeds nothing"
        );
        assert_eq!(
            count(connection, "SELECT COUNT(*) FROM knowledge_claims").await,
            1,
            "the second run writes no claim"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_provider_meta WHERE key = ?")
                .bind(ACTIVATION_KEY)
                .fetch_one(&mut *connection.acquire().await.expect("the tenant's connection"))
                .await
                .expect("count the marker"),
            1,
            "the marker is written once"
        );
    }

    #[tokio::test]
    async fn a_spec_row_created_before_activation_is_seeded_after_one_refused_write() {
        let fixture = fixture().await;
        let connection = &fixture.db.connection;
        insert_entry(connection, "spec.a").await;
        expect_reject(
            require_activated(connection).await,
            "a document write before activation",
        );
        insert_entry(connection, "spec.b").await;

        assert_eq!(
            expect_ok(activate(connection).await, "activate"),
            2,
            "the row written between the refusal and the activation is seeded too"
        );
        for entry_id in ["spec.a", "spec.b"] {
            let claim = expect_ok(
                read_claim(connection, COLLECTION, entry_id).await,
                "read the seeded claim",
            )
            .expect("the seeded claim");
            assert_eq!(claim.state, ClaimState::LegacyOccupied);
        }
    }

    #[tokio::test]
    async fn the_marker_gates_a_document_write() {
        let fixture = fixture().await;
        let connection = &fixture.db.connection;

        let refusal = expect_reject(
            require_activated(connection).await,
            "a document write before activation",
        );
        assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
        assert_eq!(reason(&refusal), Some(ACTIVATION_REQUIRED));

        expect_ok(activate(connection).await, "activate");
        expect_ok(
            require_activated(connection).await,
            "a document write after activation",
        );
    }

    #[tokio::test]
    async fn a_marker_row_with_another_value_does_not_activate() {
        let fixture = fixture().await;
        let connection = &fixture.db.connection;
        insert_entry(connection, "spec.a").await;
        sqlx::query(
            "INSERT INTO memory_provider_meta (key, value, updated_at) VALUES (?, 'manual', 'now')",
        )
        .bind(ACTIVATION_KEY)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("a hand-written marker row");

        // Presence is not activation: a row carrying another value must not admit document writes
        // while the `legacy_occupied` rows its seed would have produced are missing.
        let reject = expect_reject(require_activated(connection).await, "the gate");
        assert_eq!(
            reason(&reject),
            Some(ACTIVATION_REQUIRED),
            "a marker with another value is not an activated tenant"
        );
        // Activation repairs exactly that state: it seeds and overwrites the foreign value, so the
        // gate and the transaction end up agreeing instead of locking the tenant out.
        assert_eq!(
            expect_ok(activate(connection).await, "activate"),
            1,
            "a foreign marker is replaced, not treated as done"
        );
        assert_eq!(
            expect_ok(
                read_claim(connection, COLLECTION, "spec.a").await,
                "read the seeded claim"
            )
            .map(|claim| claim.state),
            Some(ClaimState::LegacyOccupied),
            "the seed ran"
        );
        expect_ok(
            require_activated(connection).await,
            "the repaired tenant now admits writes",
        );
    }
}
