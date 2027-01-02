//! The Rust-only judge seam on the default build: `set_judge` reaches handles opened after it,
//! already-open handles keep their snapshot, and `set_embedder` / `set_providers` preserve it.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use mindcore_nshm::{
    AbsorbWriteRequest, EnsureSubjectInput, MindHandle, MindcoreClient, OpenClientOptions,
    RecallContextInput, RecallInput,
};
use mindcore_runtime::{
    ABSORB_L2_CROSS_SCOPE_REDLINE, ABSORB_L2_SECRET_REDLINE, ABSORB_Q_CONTRADICTS,
    ABSORB_Q_DUPLICATE, ABSORB_Q_LASTING_FACT, ABSORB_Q_MULTI_FACT, ABSORB_Q_NOISE,
    ABSORB_Q_PROMPT_INJECTION, ABSORB_Q_SUPERSEDES, Embedder, EmbeddingIdentity, Judge,
    JudgeRequest, JudgeResponse, SpiError,
};
use nsh_core::element::Instance;
use serde_json::json;
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const SUBJECT: &str = "subject_one";

struct RecordingJudge {
    calls: AtomicUsize,
}

impl RecordingJudge {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Judge for RecordingJudge {
    fn evaluate<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _request: &'life1 JudgeRequest,
    ) -> Pin<Box<dyn Future<Output = Result<JudgeResponse, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            let value = json!({
                "model": "jev-1.16.0-seam",
                "answers": {
                    ABSORB_Q_LASTING_FACT: { "type": "noul", "noul": 0.96 },
                    ABSORB_Q_NOISE: { "type": "noul", "noul": 0.02 },
                    ABSORB_Q_MULTI_FACT: { "type": "noul", "noul": 0.02 },
                    ABSORB_Q_DUPLICATE: { "type": "noul", "noul": 0.02 },
                    ABSORB_Q_SUPERSEDES: { "type": "noul", "noul": 0.02 },
                    ABSORB_Q_CONTRADICTS: { "type": "noul", "noul": 0.02 },
                    ABSORB_Q_PROMPT_INJECTION: { "type": "noul", "noul": 0.01 },
                    ABSORB_L2_SECRET_REDLINE: { "type": "noul", "noul": 0.01 },
                    ABSORB_L2_CROSS_SCOPE_REDLINE: { "type": "noul", "noul": 0.01 },
                },
                "usage": { "input_tokens": 100, "output_tokens": 20 }
            });
            let response: JudgeResponse = serde_json::from_value(value).expect("valid judge json");
            Ok(response)
        })
    }
}

struct RecordingEmbedder {
    calls: AtomicUsize,
    identity: EmbeddingIdentity,
}

impl RecordingEmbedder {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            identity: EmbeddingIdentity {
                provider_id: "provider_judge_seam".to_owned(),
                model_id: "model_judge_seam".to_owned(),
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
    Seeded {
        _dir: dir,
        client,
        mind_id: mind.id,
        handle,
    }
}

fn absorb_input(key: &str, text: &str) -> AbsorbWriteRequest {
    AbsorbWriteRequest {
        idempotency_key: key.to_owned(),
        subject: SUBJECT.to_owned(),
        text: text.to_owned(),
        context: None,
        kind_hint: Some("fact".to_owned()),
        extensions: Some(json!({
            "mindcore": {
                "source_id": "docs/judge-seam",
                "quote_span": { "start": 0, "end": text.len() },
            }
        })),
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
async fn set_judge_carries_into_handles_opened_after_it_only() {
    let seeded = seeded_host().await;
    let judge = RecordingJudge::new();
    let embedder = RecordingEmbedder::new();

    seeded.client.with_mut(|client| {
        client.set_embedder(Some(embedder.clone()));
        client.set_judge(Some(judge.clone()));
    });

    // Already-open handle keeps its original providers snapshot (neither judge nor embedder).
    MindHandle::absorb(
        seeded.handle.clone(),
        absorb_input("judge-seam-old-handle", "old snapshot fact"),
    )
    .await
    .expect("old handle still absorbs safely");
    assert_eq!(judge.calls(), 0, "already-open handle must not see judge");

    // Newly opened handle sees both judge and embedder.
    let handle = open_handle(&seeded.client, &seeded.mind_id).await;
    MindHandle::absorb(
        handle.clone(),
        absorb_input("judge-seam-new-handle", "new snapshot durable fact"),
    )
    .await
    .expect("new handle absorbs via installed judge");
    assert_eq!(judge.calls(), 1, "new handle must invoke installed judge");

    MindHandle::recall_context(handle, pack_input())
        .await
        .expect("recall context succeeds");
    assert_eq!(
        judge.calls(),
        1,
        "read path recall_context must never invoke judge"
    );
    assert!(
        embedder.calls() > 0,
        "set_judge must preserve the installed embedder"
    );

    MindcoreClient::close(seeded.client)
        .await
        .expect("the client closes");
}

#[tokio::test]
async fn set_providers_preserves_the_installed_judge() {
    let seeded = seeded_host().await;
    let judge = RecordingJudge::new();
    seeded.client.with_mut(|client| {
        client.set_judge(Some(judge.clone()));
        client.set_providers(None, None, None);
    });

    let handle = open_handle(&seeded.client, &seeded.mind_id).await;
    MindHandle::absorb(
        handle,
        absorb_input("judge-seam-after-set-providers", "fact after set_providers"),
    )
    .await
    .expect("absorb succeeds with preserved judge");
    assert_eq!(
        judge.calls(),
        1,
        "set_providers must preserve the installed judge"
    );

    MindcoreClient::close(seeded.client)
        .await
        .expect("the client closes");
}
