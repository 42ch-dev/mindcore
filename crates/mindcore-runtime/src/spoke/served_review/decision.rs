use super::admission::{admitted_on, owner_visible};
use super::*;

impl MindReviewDecisions {
    /// Records one explicit decision on one finding, attributed to the admitted caller.
    ///
    /// The reviewer is the principal the request names — never a caller-supplied string — and the
    /// timestamp is this call's. The finding must still be evidence of `document`, and its owner must
    /// live in a collection this caller may read. An existing decision on the same key is replaced.
    pub async fn decide(
        &self,
        principal: &Principal,
        scope: &Scope,
        document: &DocumentRef,
        key: &FindingKey,
        status: DecisionStatus,
        note: Option<&str>,
    ) -> SpokeResult<Decision> {
        if status == DecisionStatus::Reanchored {
            return invalid(
                REANCHOR_NOT_A_DECISION,
                "the re-anchored status is written by a re-anchor, which also writes the owner",
            );
        }
        let admitted = match self
            .admit(
                principal,
                scope,
                &[KNOWLEDGE_WRITE, KNOWLEDGE_READ],
                document,
            )
            .await
        {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if !admitted.collections.contains(&key.collection) {
            return not_found("no finding of this document carries the key the decision names");
        }
        let decision = Decision {
            key: key.clone(),
            status,
            reviewer: crate::spoke::principal_id(principal).to_owned(),
            decided_at: decided_at(),
            note: note.map(str::to_owned),
        };
        // One transaction re-checks admission, disclosure and the evidence, and writes the decision:
        // a withdrawal or a removed finding between the probe and this write leaves no mutation.
        let mut lease = match admitted.db.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(_) => return storage_unavailable(),
        };
        let recorded = async {
            let collections = match admitted_on(
                &mut transaction,
                admitted.store.as_ref(),
                principal,
                scope,
                &[KNOWLEDGE_WRITE, KNOWLEDGE_READ],
                document,
            )
            .await
            {
                SpokeResult::Ok(collections) => collections,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            if !collections.contains(&key.collection) {
                return not_found("no finding of this document carries the key the decision names");
            }
            if let SpokeResult::Reject(reject) =
                require_finding_on(&mut transaction, &admitted.store, document, key).await
            {
                return SpokeResult::Reject(reject);
            }
            match owner_visible(&mut transaction, scope, key).await {
                SpokeResult::Ok(true) => {}
                SpokeResult::Ok(false) => {
                    return not_found(
                        "no finding of this document carries the key the decision names",
                    )
                }
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
            if let SpokeResult::Reject(reject) = record_decision(&mut transaction, &decision).await
            {
                return SpokeResult::Reject(reject);
            }
            SpokeResult::Ok(decision)
        }
        .await;
        match recorded {
            SpokeResult::Ok(decision) => match transaction.commit().await {
                Ok(()) => SpokeResult::Ok(decision),
                Err(_) => storage_unavailable(),
            },
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                SpokeResult::Reject(reject)
            }
        }
    }
}
