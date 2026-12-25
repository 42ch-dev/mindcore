//! The projection's classification: what one document's cursor means against its head.
//!
//! [`classify`] is the six-row table of `projection-engine.md` §2.2. It is pure — it takes the
//! cursor and the document's chain and answers with a [`Classification`], naming no store, no
//! clock and no pool, and it rewrites nothing: the caller owns the rows and the transaction.
//!
//! The chain, not `log`, is the ancestry evidence (§2.2, §7, compass D12): `log(from, to)`
//! resolves both endpoints by version on the head's chain and answers a same-version
//! different-commit cursor as an ordinary range, so it cannot see the desync the table names.
//! Classification reads the chain's **commit** column — the entry at the cursor's version must
//! carry the cursor's exact commit — and the caller passes the one `DocumentStore::changes` read
//! it already holds, which §3 then reuses as the walk's step list.
//!
//! [`plan`] turns one classification plus that same chain into the ordered steps a catch-up
//! applies (§3.1). It is pure like [`classify`]: it names versions and commits, never a pool, a
//! clock or a compiled row, so the caller keeps every store read outside its apply transaction.

use mindcore_spi::knowledge::ChangeEntry;

/// The projection facts of one document, as the caller reads them from `projection_cursors`.
///
/// The compiler stamp is absent on purpose: a compiler mismatch is the walk's precondition
/// (§3.2, compass D13), detected by the caller before it classifies, not a classification row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// The document version whose derived rows are in place.
    pub version: u64,
    /// The commit that carries that version.
    pub commit: String,
    /// Whether that version's index rows were written in the same step (§1.2).
    pub index_ready: bool,
}

/// What the caller does with one document's cursor (`projection-engine.md` §2.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Classification {
    /// No cursor and the head exists: replay from the document's root (§4).
    Adoption,
    /// The cursor is at the head's version and commit with its index rows in place: no write.
    Current,
    /// The cursor is at the head's version and commit with `index_ready` false: rewrite only the
    /// index rows (§3.4). `index_ready` is a classification input, never a refusal and never
    /// [`Classification::Current`] (compass D18).
    Reindex,
    /// The cursor's commit is an ancestor of the head at the version it claims, version behind:
    /// catch up (§3).
    Lag,
    /// The cursor names work the head's chain does not contain: refuse the document. The refusal
    /// names the two commits; the head commit is absent when the document has no head. Repair is
    /// the explicit rebuild in §5.3 — a refusal never rewrites the cursor, never drops rows and
    /// never resets a head.
    Desync {
        /// The commit the cursor names.
        cursor_commit: String,
        /// The commit the head names, `None` when the document has no head.
        head_commit: Option<String>,
    },
    /// No cursor and no head: the document does not exist at the store, so there is nothing to
    /// project. No delivery path reaches it (§5.1 — a read stops before naming a store when it
    /// found no head); the variant completes the function over its inputs.
    Nothing,
}

/// Classify one document's cursor against its head chain (`projection-engine.md` §2.2).
///
/// `chain` is the caller's one `DocumentStore::changes` read, oldest first; its last entry is
/// the head, and an empty chain means the document has no head. The rows are decided in the
/// table's order, and ancestry is a fact of the commit column: the chain entry at the cursor's
/// version must carry the cursor's exact commit, so a same-version different-commit cursor is
/// [`Classification::Desync`] where a version-resolved `log` would have answered a range.
///
/// # No head
///
/// `DocumentStore::changes` answers `KnowledgeError::NotFound` for a document with no head and an
/// empty chain for nothing else (`crates/mindcore-runtime/src/knowledge/store/history.rs:268-275`), so
/// **exactly** `NotFound` is the caller's "no head" answer and becomes the empty chain this
/// function reads. Every other store refusal is returned unchanged, never mapped to a chain: a
/// read that failed is not evidence that the document is absent, and a `ProviderFailed` passed
/// through as `[]` would classify a live document as [`Classification::Nothing`] and let a
/// catch-up skip it silently.
pub fn classify(cursor: Option<&Cursor>, chain: &[ChangeEntry]) -> Classification {
    let Some(head) = chain.last() else {
        return match cursor {
            // The document has no head; a cursor row for one is ref surgery (§6).
            Some(cursor) => Classification::Desync {
                cursor_commit: cursor.commit.clone(),
                head_commit: None,
            },
            None => Classification::Nothing,
        };
    };
    let Some(cursor) = cursor else {
        return Classification::Adoption;
    };
    if cursor.version == head.version {
        return if cursor.commit == head.commit.0 {
            if cursor.index_ready {
                Classification::Current
            } else {
                Classification::Reindex
            }
        } else {
            refusal(cursor, Some(head))
        };
    }
    // An ancestor pair: the chain carries the cursor's exact (version, commit) below its head.
    let ancestor = chain
        .iter()
        .any(|entry| entry.version == cursor.version && entry.commit.0 == cursor.commit);
    if ancestor {
        Classification::Lag
    } else {
        refusal(cursor, Some(head))
    }
}

/// The refusal's shape: both commits, named (§2.2).
fn refusal(cursor: &Cursor, head: Option<&ChangeEntry>) -> Classification {
    Classification::Desync {
        cursor_commit: cursor.commit.clone(),
        head_commit: head.map(|entry| entry.commit.0.clone()),
    }
}

/// One step a catch-up applies: the version whose derived rows it writes and the commit that
/// carries it (§3.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub version: u64,
    pub commit: String,
}

/// What a catch-up does with one document, once its classification and chain are read (§3.1, §3.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// No write: the cursor already names the head, or the document exists at neither side.
    None,
    /// Rewrite the head version's index rows only, from its already-compiled content (§3.4). The
    /// content rows the cursor names are never written by this plan.
    Reindex { version: u64, commit: String },
    /// Apply these steps oldest first; one transaction each, with the walk's store reads outside
    /// it. Every row that reaches this variant is behind the head, so the list is never empty.
    Steps(Vec<Step>),
    /// Refuse the document; repair is the explicit rebuild in §5.3.
    Refused {
        cursor_commit: String,
        head_commit: Option<String>,
    },
}

/// The ordered steps a catch-up applies, from one classification and the chain it read (§3.1).
///
/// The walk is bounded by the lag: a cursor at its head answers [`Plan::None`], so a catch-up
/// with no lag performs no compile and no write, and a `Lag` answers only the entries the cursor
/// has not reached. [`Classification::Adoption`] walks the whole chain — a cursorless document is
/// replayed from its root — and [`Classification::Reindex`] answers the single index-only step.
/// [`Classification::Desync`] is carried through as [`Plan::Refused`]: the walk must be able to
/// see a refusal and write nothing, which is why the plan is total over the classification.
pub fn plan(cursor: Option<&Cursor>, chain: &[ChangeEntry]) -> Plan {
    match classify(cursor, chain) {
        Classification::Nothing | Classification::Current => Plan::None,
        Classification::Reindex => match chain.last() {
            Some(head) => Plan::Reindex {
                version: head.version,
                commit: head.commit.0.clone(),
            },
            None => Plan::None,
        },
        Classification::Adoption => Plan::Steps(chain.iter().map(step).collect()),
        Classification::Lag => Plan::Steps(
            chain
                .iter()
                .filter(|entry| cursor.is_some_and(|cursor| entry.version > cursor.version))
                .map(step)
                .collect(),
        ),
        Classification::Desync {
            cursor_commit,
            head_commit,
        } => Plan::Refused {
            cursor_commit,
            head_commit,
        },
    }
}

fn step(entry: &ChangeEntry) -> Step {
    Step {
        version: entry.version,
        commit: entry.commit.0.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mindcore_spi::knowledge::CommitRef;

    /// One chain, oldest first: v1 carried by `a`, v2 by `b` (the head).
    fn chain() -> Vec<ChangeEntry> {
        vec![
            ChangeEntry {
                version: 1,
                commit: CommitRef("a".to_owned()),
                deleted: false,
            },
            ChangeEntry {
                version: 2,
                commit: CommitRef("b".to_owned()),
                deleted: false,
            },
        ]
    }

    fn cursor(version: u64, commit: &str, index_ready: bool) -> Cursor {
        Cursor {
            version,
            commit: commit.to_owned(),
            index_ready,
        }
    }

    #[test]
    fn absent_cursor_with_a_head_is_adopted() {
        let chain = chain();
        assert_eq!(
            classify(None, &chain),
            Classification::Adoption,
            "a head without a cursor is adopted from the root"
        );
    }

    #[test]
    fn head_pair_with_its_index_is_current() {
        let chain = chain();
        assert_eq!(
            classify(Some(&cursor(2, "b", true)), &chain),
            Classification::Current,
            "the head's exact pair with ready index rows is current"
        );
    }

    #[test]
    fn head_pair_without_its_index_is_reindex_never_current() {
        // compass D18: `index_ready` false is a classification input, never `Current`.
        let chain = chain();
        let classified = classify(Some(&cursor(2, "b", false)), &chain);
        assert_eq!(classified, Classification::Reindex);
        assert_ne!(classified, Classification::Current);
    }

    #[test]
    fn an_ancestor_pair_behind_the_head_is_lag() {
        let chain = chain();
        assert_eq!(
            classify(Some(&cursor(1, "a", true)), &chain),
            Classification::Lag,
            "the cursor's exact pair on the chain below the head is lag"
        );
    }

    #[test]
    fn same_version_with_another_chain_commit_is_desync_where_log_would_answer_a_range() {
        // The cursor names the head's version with an older commit: the commit *is* on the
        // chain, so a version-resolved read would call the pair ordinary. The commit column
        // says the entry at v2 carries `b`, so the pair is desync (§2.2, §7).
        let chain = chain();
        assert_eq!(
            classify(Some(&cursor(2, "a", true)), &chain),
            Classification::Desync {
                cursor_commit: "a".to_owned(),
                head_commit: Some("b".to_owned()),
            },
            "a same-version different-commit cursor is desync, not ancestry"
        );
    }

    #[test]
    fn a_commit_the_chain_does_not_carry_is_desync() {
        let chain = chain();
        assert_eq!(
            classify(Some(&cursor(1, "x", true)), &chain),
            Classification::Desync {
                cursor_commit: "x".to_owned(),
                head_commit: Some("b".to_owned()),
            },
            "a commit that is neither the head nor an ancestor is desync"
        );
    }

    #[test]
    fn a_cursor_without_a_head_is_desync() {
        assert_eq!(
            classify(Some(&cursor(3, "c", true)), &[]),
            Classification::Desync {
                cursor_commit: "c".to_owned(),
                head_commit: None,
            },
            "a cursor for a document whose head is gone is desync"
        );
    }

    #[test]
    fn no_cursor_and_no_head_is_nothing() {
        assert_eq!(classify(None, &[]), Classification::Nothing);
    }

    #[test]
    fn a_version_behind_the_head_is_lag_only_for_its_own_commit() {
        // Genuine ancestry answers lag; a cursor naming another version's commit at a lagging
        // version does not, even though that commit is on the chain.
        let chain = chain();
        assert_eq!(
            classify(Some(&cursor(1, "a", false)), &chain),
            Classification::Lag
        );
        assert_eq!(
            classify(Some(&cursor(1, "b", true)), &chain),
            Classification::Desync {
                cursor_commit: "b".to_owned(),
                head_commit: Some("b".to_owned()),
            },
            "a lagging cursor whose commit is not its version's entry is desync"
        );
    }

    #[test]
    fn a_cursor_ahead_of_the_head_is_desync() {
        let chain = chain();
        assert_eq!(
            classify(Some(&cursor(3, "c", true)), &chain),
            Classification::Desync {
                cursor_commit: "c".to_owned(),
                head_commit: Some("b".to_owned()),
            },
            "a version the chain does not reach is desync"
        );
    }

    /// The plan is total over the classification: every row the walk can act on names its steps,
    /// and every refusal names nothing to write.
    #[test]
    fn a_current_or_absent_document_plans_no_step() {
        let chain = chain();
        assert_eq!(plan(Some(&cursor(2, "b", true)), &chain), Plan::None);
        assert_eq!(plan(None, &[]), Plan::None);
    }

    #[test]
    fn a_lag_plan_bounded_by_the_cursor_reaches_the_head() {
        // Three versions, the cursor at the first: the walk is exactly the lag, so the applied
        // list is the tail, never the entry the cursor already covers.
        let chain = vec![
            ChangeEntry {
                version: 1,
                commit: CommitRef("a".to_owned()),
                deleted: false,
            },
            ChangeEntry {
                version: 2,
                commit: CommitRef("b".to_owned()),
                deleted: false,
            },
            ChangeEntry {
                version: 3,
                commit: CommitRef("c".to_owned()),
                deleted: false,
            },
        ];
        assert_eq!(
            plan(Some(&cursor(1, "a", true)), &chain),
            Plan::Steps(vec![
                Step {
                    version: 2,
                    commit: "b".to_owned()
                },
                Step {
                    version: 3,
                    commit: "c".to_owned()
                },
            ]),
        );
    }

    #[test]
    fn an_adopted_document_plans_the_whole_chain_from_its_root() {
        let chain = chain();
        assert_eq!(
            plan(None, &chain),
            Plan::Steps(vec![
                Step {
                    version: 1,
                    commit: "a".to_owned()
                },
                Step {
                    version: 2,
                    commit: "b".to_owned()
                },
            ]),
        );
    }

    #[test]
    fn a_reindex_plan_names_the_head_and_no_content_step() {
        let chain = chain();
        assert_eq!(
            plan(Some(&cursor(2, "b", false)), &chain),
            Plan::Reindex {
                version: 2,
                commit: "b".to_owned()
            },
            "index_ready false at the head is the one index-only step (compass D18)"
        );
    }

    #[test]
    fn a_desync_plan_carries_the_refusal_and_no_steps() {
        let chain = chain();
        assert_eq!(
            plan(Some(&cursor(1, "x", true)), &chain),
            Plan::Refused {
                cursor_commit: "x".to_owned(),
                head_commit: Some("b".to_owned()),
            },
        );
    }

    #[test]
    fn a_desync_names_both_commits_and_the_read_is_pure() {
        // The refusal carries the two commits it names; the inputs are borrowed, so no call
        // rewrites any state.
        let chain = chain();
        let stored = cursor(2, "a", true);
        let classified = classify(Some(&stored), &chain);
        assert_eq!(chain.len(), 2);
        assert_eq!(stored, cursor(2, "a", true));
        assert_eq!(
            classified,
            Classification::Desync {
                cursor_commit: "a".to_owned(),
                head_commit: Some("b".to_owned()),
            }
        );
    }
}
