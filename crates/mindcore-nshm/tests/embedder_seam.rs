//! The Rust-only embedder seam on the default build: `set_embedder` reaches handles opened after
//! it, already-open handles keep their snapshot, and `set_providers` preserves the embedder.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use mindcore_nshm::{
    CaptureWriteRequest, EnsureSubjectInput, MindHandle, MindcoreClient, OpenClientOptions,
    RecallContextInput, RecallInput, ReviewWriteRequest,
};
use mindcore_runtime::{Embedder, EmbeddingIdentity, SpiError};
use nsh_core::element::Instance;
use serde_json::json;
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const SUBJECT: &str = "subject_one";

/// Counts `embed_batch` calls, then reports embeddings unavailable so the ranking path falls back
/// to lexical order and the pack still succeeds.
struct RecordingEmbedder {
    calls: AtomicUsize,
    identity: EmbeddingIdentity,
}

impl RecordingEmbedder {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            identity: EmbeddingIdentity {
                provider_id: "provider_seam".to_owned(),
                model_id: "model_seam".to_owned(),
                model_version: "v1".to_owned(),
                dim: 2,
            },
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Embedder for RecordingEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    fn embed_batch<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _texts: &'life1 [String],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(SpiError::EmbeddingsUnavailable) })
    }
}

struct Seeded {
    _dir: TempDir,
    client: Instance<MindcoreClient>,
    mind_id: String,
    handle: Instance<MindHandle>,
}

async fn open_handle(client: &Instance<MindcoreClient>, mind_id: &str) -> Instance<MindHandle> {
    Instance::new(
        MindcoreClient::open_mind(client.clone(), mind_id.to_owned())
            .await
            .expect("the handle opens"),
    )
}

async fn seeded_host() -> Seeded {
    let dir = TempDir::new().expect("a temporary authority root");
    let root = dir.path().join("authority");
    let client = Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: None,
            adoption_route: None,
            mode: None,
            settlement_policy: None,
            prompt_extensions: None,
        })
        .await
        .expect("the client opens"),
    );
    let mind = MindcoreClient::create_mind(client.clone(), None)
        .await
        .expect("the Mind is created");
    let handle = open_handle(&client, &mind.id).await;
    MindHandle::ensure_subject(
        handle.clone(),
        EnsureSubjectInput {
            subject_id: SUBJECT.to_owned(),
        },
    )
    .await
    .expect("the subject is ensured");
    let text = "the memory page embeds its query when an embedder is installed";
    let captured = MindHandle::capture(
        handle.clone(),
        CaptureWriteRequest {
            idempotency_key: "embedder-seam-capture".to_owned(),
            subject: SUBJECT.to_owned(),
            text: text.to_owned(),
            context: None,
            kind_hint: Some("fact".to_owned()),
            extensions: Some(json!({
                "mindcore": {
                    "source_id": "docs/embedder-seam",
                    "quote_span": { "start": 0, "end": text.len() },
                }
            })),
        },
    )
    .await
    .expect("the memory is captured");
    MindHandle::review(
        handle.clone(),
        ReviewWriteRequest {
            idempotency_key: "embedder-seam-review".to_owned(),
            candidate_id: captured.candidate_ids[0].clone(),
            decision: json!({ "action": "promote" }),
        },
    )
    .await
    .expect("the candidate is promoted");
    Seeded {
        _dir: dir,
        client,
        mind_id: mind.id,
        handle,
    }
}

fn pack_input() -> RecallContextInput {
    RecallContextInput {
        recall: RecallInput {
            subject: SUBJECT.to_owned(),
            selection: json!({ "mode": "subject_all" }),
            max_items: 5,
            max_bytes: None,
            query: Some("memory query".to_owned()),
            cursor: None,
        },
        max_tokens: 4096,
        knowledge: None,
        knowledge_reserve: None,
    }
}

#[tokio::test]
async fn set_embedder_carries_into_handles_opened_after_it() {
    let seeded = seeded_host().await;
    let embedder = RecordingEmbedder::new();
    seeded
        .client
        .with_mut(|client| client.set_embedder(Some(embedder.clone())));

    MindHandle::recall_context(seeded.handle.clone(), pack_input())
        .await
        .expect("a handle opened earlier still packs");
    assert_eq!(
        embedder.calls(),
        0,
        "a handle already open keeps its providers snapshot"
    );

    let handle = open_handle(&seeded.client, &seeded.mind_id).await;
    MindHandle::recall_context(handle.clone(), pack_input())
        .await
        .expect("an embeddings-unavailable embedder falls back to lexical order");
    assert!(
        embedder.calls() > 0,
        "a handle opened after set_embedder carries the embedder"
    );

    MindcoreClient::close(seeded.client)
        .await
        .expect("the client closes");
}

#[cfg(feature = "deliberation")]
#[tokio::test]
async fn set_providers_preserves_the_installed_embedder() {
    let seeded = seeded_host().await;
    let embedder = RecordingEmbedder::new();
    seeded.client.with_mut(|client| {
        client.set_embedder(Some(embedder.clone()));
        client.set_providers(None, None, None);
    });

    let handle = open_handle(&seeded.client, &seeded.mind_id).await;
    MindHandle::recall_context(handle.clone(), pack_input())
        .await
        .expect("the pack still succeeds");
    assert!(
        embedder.calls() > 0,
        "set_providers preserves the installed embedder"
    );

    MindcoreClient::close(seeded.client)
        .await
        .expect("the client closes");
}
