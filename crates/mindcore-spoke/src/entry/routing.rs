//! Claims read routing: which store serves one by-id read (`tenant-authority.md` §4).
//!
//! The claim row is a namespace fact, not content authority: it says who owns an id, never what
//! the id means. A `published` claim owns the id for the document's whole life, tombstones
//! included, so a deleted document can never be shadowed by a dynamic row that reuses its id.
//!
//! Recovery runs head first, claim second, and never the other way: a head that exists while its
//! claim still reads `reserved` is served, and the claim is repaired to `published`. That repair
//! is the caller's, because only it has read the head this table asks about.

use mindcore_sqlite::entry::{Claim, ClaimState};

/// What one claim row routes a by-id read to, before the head is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// The file store owns the id.
    File,
    /// A live reservation: the head decides (§4, row 4).
    Reserved,
    /// SQLite owns the id — the row, or not-found.
    Sqlite,
    /// The id's owner has no published document behind it, so the read answers absent.
    Absent,
}

/// The decision, after [`Route::Reserved`] has been settled against the head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// Serve the document from the file store.
    File,
    /// Serve the wrapped SQLite store.
    Sqlite,
    /// Answer absent.
    Absent,
}

/// The claim's row of §4's table.
///
/// An absent claim is SQLite's: the id may be a dynamic row or nothing at all, and only the
/// dynamic store can tell — the claim inventory records document occupants, not their absence.
pub fn route(claim: Option<&Claim>) -> Route {
    match claim.map(|claim| claim.state) {
        None => Route::Sqlite,
        Some(ClaimState::Published) => Route::File,
        Some(ClaimState::LegacyOccupied) => Route::Sqlite,
        Some(ClaimState::Reserved) => Route::Reserved,
    }
}

/// Settle [`Route::Reserved`] against the head: a reservation whose head exists is a publication
/// its claim update never recorded, and head wins.
pub fn resolve(route: Route, head_exists: bool) -> Reading {
    match route {
        Route::File => Reading::File,
        Route::Reserved if head_exists => Reading::File,
        Route::Reserved | Route::Absent => Reading::Absent,
        Route::Sqlite => Reading::Sqlite,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(state: ClaimState) -> Claim {
        Claim {
            collection: "mind_wren".to_string(),
            entry_id: "spec.policy".to_string(),
            state,
            principal_id: None,
            request_id: None,
            created_at: "2026-11-30T00:00:00.000Z".to_string(),
            updated_at: "2026-11-30T00:00:00.000Z".to_string(),
        }
    }

    #[test]
    fn every_row_of_the_table_routes_as_the_spec_says() {
        let published = claim(ClaimState::Published);
        let legacy = claim(ClaimState::LegacyOccupied);
        let reserved = claim(ClaimState::Reserved);
        assert_eq!(route(Some(&published)), Route::File);
        assert_eq!(route(Some(&legacy)), Route::Sqlite);
        assert_eq!(route(Some(&reserved)), Route::Reserved);
        assert_eq!(route(None), Route::Sqlite);

        assert_eq!(resolve(Route::File, false), Reading::File);
        assert_eq!(resolve(Route::Reserved, true), Reading::File);
        assert_eq!(resolve(Route::Reserved, false), Reading::Absent);
        assert_eq!(resolve(Route::Sqlite, true), Reading::Sqlite);
        assert_eq!(resolve(Route::Absent, true), Reading::Absent);
    }
}
