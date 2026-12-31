//! The authenticated client and its Mind handles, driven as a host drives them.
//!
//! Every journey here runs the real composition: one tenant authority root under a temporary
//! directory, one owning client, and the handles it opens. Nothing is mocked, so a teardown that
//! kept the file claimed would fail the reopen the same way it would for a host.

use std::path::Path;

use mindcore_nshm::{
    CreateMindOptions, DocumentImportRequest, DocumentProgressState, GrantIssueInput,
    GrantRevokeInput, IngestAnswerInput, IngestRole, IngestStepKind, MindHandle, MindStatusKind,
    MindcoreClient, OpenClientOptions, PassageRequest, ProductionKind, ProfileInput, RefusalProbe,
    RoleReply, RoleReplyKind, SourceDocumentInput, SourceIdentityQuery, SourcePin, SpokeRejectCode,
    StartIngestRequest, WriteOperationKind, WriteReceiptState,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::json;
use tempfile::TempDir;

fn options(root: &Path) -> OpenClientOptions {
    OpenClientOptions {
        authority_root: root.display().to_string(),
        tenant: "tenant_one".to_owned(),
        principal_id: "caller_one".to_owned(),
        journal_dir: None,
        adoption_route: None,
        mode: None,
        settlement_policy: None,
        prompt_extensions: None,
    }
}

async fn open(root: &Path) -> Instance<MindcoreClient> {
    Instance::new(
        MindcoreClient::open(options(root))
            .await
            .expect("the client opens"),
    )
}

async fn create(client: &Instance<MindcoreClient>, mind_id: &str) -> String {
    MindcoreClient::create_mind(
        client.clone(),
        Some(CreateMindOptions {
            mind_id: Some(mind_id.to_owned()),
            display_name: Some(format!("{mind_id} display")),
        }),
    )
    .await
    .expect("the Mind is created")
    .id
}

/// The code, message and details of one structured refusal.
fn refusal(error: JsError) -> (String, String, JsonValue) {
    let JsError::Fields(fields) = error else {
        panic!("expected a structured refusal, got {error:?}");
    };
    let mut code = None;
    let mut details = JsonValue::Null;
    for (name, value) in &fields.fields {
        match *name {
            "code" => code = value.as_str().map(str::to_owned),
            "details" => details = value.clone(),
            _ => {}
        }
    }
    (code.expect("a refusal code"), fields.message, details)
}

#[tokio::test]
async fn host_inputs_are_refused_before_the_filesystem_is_touched() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");

    let mut empty_caller = options(&root);
    empty_caller.principal_id = String::new();
    let (code, _, details) = refusal(
        MindcoreClient::open(empty_caller)
            .await
            .expect_err("an empty caller is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "PRINCIPAL_ID_INVALID");

    let mut control_caller = options(&root);
    control_caller.principal_id = "caller\u{7}one".to_owned();
    let (code, _, details) = refusal(
        MindcoreClient::open(control_caller)
            .await
            .expect_err("a caller carrying a control character is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "PRINCIPAL_ID_INVALID");

    let mut escaped_tenant = options(&root);
    escaped_tenant.tenant = "../escape".to_owned();
    let (code, _, details) = refusal(
        MindcoreClient::open(escaped_tenant)
            .await
            .expect_err("a tenant that is not a token is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "TENANT_INVALID");

    let mut empty_journal = options(&root);
    empty_journal.journal_dir = Some(String::new());
    let (code, _, details) = refusal(
        MindcoreClient::open(empty_journal)
            .await
            .expect_err("an empty journal directory is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "JOURNAL_DIR_INVALID");

    // The host's adoption route is input too: an empty source scope or collection is refused
    // before the authority root exists.
    for route in [
        mindcore_nshm::AdoptionRouteOptions {
            scope_id: String::new(),
            source_collection: "shared_source".to_owned(),
        },
        mindcore_nshm::AdoptionRouteOptions {
            scope_id: "spc_shared".to_owned(),
            source_collection: String::new(),
        },
    ] {
        let mut invalid_route = options(&root);
        invalid_route.adoption_route = Some(route);
        let (code, _, details) = refusal(
            MindcoreClient::open(invalid_route)
                .await
                .expect_err("an empty adoption route is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");
        assert_eq!(details["reason"], "ADOPTION_ROUTE_INVALID");
    }

    assert!(
        !root.exists(),
        "a refused input must not create the authority root"
    );
}

/// One definition the tests save: the four fields the product asks a user for.
fn definition(
    name: &str,
    tags: &[&str],
    description: Option<&str>,
    aliases: &[&str],
) -> ProfileInput {
    ProfileInput {
        name: name.to_owned(),
        tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
        description: description.map(str::to_owned),
        aliases: aliases.iter().map(|alias| (*alias).to_owned()).collect(),
    }
}

#[tokio::test]
async fn a_profile_is_saved_once_read_by_its_owner_and_refused_elsewhere() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, "mind_defined").await;
    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_defined".to_owned())
            .await
            .expect("the handle opens"),
    );
    assert!(
        MindHandle::profile(handle.clone())
            .await
            .expect("a blank Mind answers")
            .is_none(),
        "an unfinished setup reads no definition"
    );

    // The module's own bounds refuse before the authority stores anything.
    let over = [
        ProfileInput {
            tags: (0..17).map(|index| format!("tag{index}")).collect(),
            ..definition("白湖科考站", &[], None, &[])
        },
        ProfileInput {
            aliases: (0..33).map(|index| format!("alias{index}")).collect(),
            ..definition("白湖科考站", &[], None, &[])
        },
        ProfileInput {
            tags: vec!["长".repeat(201)],
            ..definition("白湖科考站", &[], None, &[])
        },
        ProfileInput {
            description: Some("长".repeat(2_001)),
            ..definition("白湖科考站", &[], None, &[])
        },
    ];
    for input in over {
        let (code, _, details) = refusal(
            MindcoreClient::save_profile(client.clone(), "mind_defined".to_owned(), input)
                .await
                .expect_err("a definition past its bound is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");
        assert_eq!(details["reason"], "PROFILE_INPUT_INVALID");
    }
    assert!(
        MindHandle::profile(handle.clone())
            .await
            .expect("the refused saves left the setup unfinished")
            .is_none()
    );

    // The same bounds, at their inclusive edge, are accepted and read back.
    create(&client, "mind_bounds").await;
    let term = "长".repeat(200);
    let bounded = MindcoreClient::save_profile(
        client.clone(),
        "mind_bounds".to_owned(),
        ProfileInput {
            name: "限界".to_owned(),
            tags: vec![term.clone(); 16],
            description: Some("简".repeat(2_000)),
            aliases: vec![term; 32],
        },
    )
    .await
    .expect("a definition at every bound is accepted");
    assert_eq!(bounded.tags.len(), 16);
    assert_eq!(bounded.aliases.len(), 32);
    assert_eq!(bounded.tags[0].chars().count(), 200);
    assert_eq!(
        bounded
            .description
            .as_deref()
            .map(str::chars)
            .map(Iterator::count),
        Some(2_000)
    );
    let bounded_handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_bounds".to_owned())
            .await
            .expect("the bounded Mind opens"),
    );
    let bounded_read = MindHandle::profile(bounded_handle)
        .await
        .expect("the bounded definition reads")
        .expect("the bounded definition is there");
    assert_eq!(bounded_read.profile_digest, bounded.profile_digest);

    // The saved definition reads back through the handle exactly as the authority stored it.
    let saved = MindcoreClient::save_profile(
        client.clone(),
        "mind_defined".to_owned(),
        definition(
            "  白湖科考站  ",
            &["科考"],
            Some("一处冬季观测站"),
            &["白湖"],
        ),
    )
    .await
    .expect("the definition saves");
    assert_eq!(saved.name, "白湖科考站", "the authority trims the name");
    assert_eq!(saved.tags, ["科考"]);
    assert_eq!(saved.description.as_deref(), Some("一处冬季观测站"));
    assert_eq!(saved.aliases, ["白湖"]);
    assert_eq!(saved.profile_digest.len(), 64);
    assert!(
        saved
            .profile_digest
            .chars()
            .all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character)),
        "the digest is lowercase hex: {}",
        saved.profile_digest
    );
    assert!(!saved.saved_at.is_empty());
    let read = MindHandle::profile(handle.clone())
        .await
        .expect("the handle reads the definition")
        .expect("the definition is there");
    assert_eq!(read.name, saved.name);
    assert_eq!(read.profile_digest, saved.profile_digest);
    assert_eq!(read.saved_at, saved.saved_at);

    // The same content replays the stored definition, its timestamp included.
    let replay = MindcoreClient::save_profile(
        client.clone(),
        "mind_defined".to_owned(),
        definition("白湖科考站", &["科考"], Some("一处冬季观测站"), &["白湖"]),
    )
    .await
    .expect("the same content replays");
    assert_eq!(replay.saved_at, saved.saved_at);

    // Other content is the authority's conflict, and the stored definition does not move.
    let (code, _, details) = refusal(
        MindcoreClient::save_profile(
            client.clone(),
            "mind_defined".to_owned(),
            definition("白湖科考站", &["别的"], None, &[]),
        )
        .await
        .expect_err("another definition is refused"),
    );
    assert_eq!(code, "IDEMPOTENCY_CONFLICT");
    assert_eq!(details["reason"], "PROFILE_ALREADY_SAVED");
    let unchanged = MindHandle::profile(handle.clone())
        .await
        .expect("the refused save left the definition readable")
        .expect("the definition is still there");
    assert_eq!(unchanged.profile_digest, saved.profile_digest);

    // The client's close reaches every handle it opened, and a disposed handle refuses first.
    MindcoreClient::close(client.clone())
        .await
        .expect("the client closes");
    let (code, _, details) = refusal(
        MindHandle::profile(handle.clone())
            .await
            .expect_err("a closed handle refuses its definition"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "HANDLE_CLOSED");
    handle.dispose();
    let error = MindHandle::profile(handle.clone())
        .await
        .expect_err("a disposed handle refuses its definition");
    assert!(
        matches!(&error, JsError::Type(message) if message.contains("disposed")),
        "expected a disposal TypeError, got {error:?}"
    );

    // The definition outlives the close, and a caller without a live grant never writes it.
    let reopened = open(&root).await;
    let handle = Instance::new(
        MindcoreClient::open_mind(reopened.clone(), "mind_defined".to_owned())
            .await
            .expect("the handle reopens"),
    );
    let durable = MindHandle::profile(handle)
        .await
        .expect("the reopened handle reads")
        .expect("the definition survived the close");
    assert_eq!(durable.profile_digest, saved.profile_digest);
    assert_eq!(durable.saved_at, saved.saved_at);
    MindcoreClient::close(reopened)
        .await
        .expect("the client closes");

    let mut stranger_options = options(&root);
    stranger_options.principal_id = "caller_two".to_owned();
    let stranger = Instance::new(
        MindcoreClient::open(stranger_options)
            .await
            .expect("another caller opens its own client"),
    );
    let (code, _, _) = refusal(
        MindcoreClient::save_profile(
            stranger.clone(),
            "mind_defined".to_owned(),
            definition("白湖科考站", &["科考"], None, &[]),
        )
        .await
        .expect_err("an invisible Mind is refused before the write"),
    );
    assert_eq!(code, "NOT_FOUND");
    MindcoreClient::close(stranger)
        .await
        .expect("the stranger's client closes");
}

/// The station log every source test imports, its pathless companion and the declared path.
const PLAIN: &str = "# 站务记录\n\n10 月 22 日，白湖科考站在站务会议上记下了松树的结实情况。\n";
const WEATHER: &str = "观测记录 · 10 月 20 日：晴，-6℃。\n";
const SOURCE_PATH: &str = "notes/station.md";

/// One source as the host hands it over.
fn source(bytes: &str, path: Option<&str>) -> SourceDocumentInput {
    SourceDocumentInput {
        bytes: bytes.to_owned(),
        path: path.map(str::to_owned),
    }
}

#[tokio::test]
async fn source_identity_import_and_reads_follow_the_authority() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, "mind_sources").await;
    create(&client, "mind_bystander").await;
    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_sources".to_owned())
            .await
            .expect("the handle opens"),
    );
    let bystander = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_bystander".to_owned())
            .await
            .expect("the other handle opens"),
    );
    let batch = || SourceIdentityQuery {
        documents: vec![source(PLAIN, Some(SOURCE_PATH)), source(WEATHER, None)],
    };

    // Unseen: the identity comes from the bytes alone, and neither disposition is guessed.
    let unseen = MindHandle::source_identities(handle.clone(), batch())
        .await
        .expect("the identity query answers");
    assert_eq!(unseen.len(), 2);
    let main = &unseen[0];
    assert!(!main.present, "a new batch is not present yet");
    assert!(!main.analyzed, "nothing has analyzed it yet");
    assert!(main.entry_id.starts_with("spec."));
    assert_eq!(main.digest.len(), 64);
    assert_eq!(main.entry_id, format!("spec.{}", &main.digest[..32]));
    assert_ne!(unseen[1].digest, main.digest);

    // A fresh import commits both documents, and each path is the durable read, not an echo.
    let fresh = MindHandle::import_documents(
        handle.clone(),
        DocumentImportRequest {
            batch_id: "batch-one".to_owned(),
            documents: vec![source(PLAIN, Some(SOURCE_PATH)), source(WEATHER, None)],
        },
    )
    .await
    .expect("the batch imports");
    assert_eq!(fresh.receipt.state, WriteReceiptState::Committed);
    assert!(
        !fresh.receipt.replayed,
        "a first publication is not a replay"
    );
    assert_eq!(fresh.receipt.idempotency_key, "batch-one");
    assert_eq!(fresh.receipt.receipt_id, fresh.request_id);
    assert_eq!(
        fresh.receipt.request_digest.as_deref(),
        Some(fresh.request_digest.as_str())
    );
    assert_eq!(
        fresh.receipt.provenance.operation,
        WriteOperationKind::KnowledgeDocumentWrite
    );
    assert_eq!(
        fresh.receipt.provenance.artifact_ids,
        vec![main.entry_id.clone(), unseen[1].entry_id.clone()]
    );
    assert_eq!(fresh.receipt.outcomes.len(), 2);
    assert!(
        fresh
            .receipt
            .outcomes
            .iter()
            .all(|outcome| outcome.published)
    );
    assert_eq!(fresh.request_digest.len(), 64);
    assert_eq!(fresh.documents.len(), 2);
    assert_eq!(fresh.documents[0].entry_id, main.entry_id);
    assert_eq!(fresh.documents[0].digest, main.digest);
    assert_eq!(fresh.documents[0].version, 1);
    assert_eq!(
        fresh.documents[0].path.as_deref(),
        Some(SOURCE_PATH),
        "the declared path rides the durable read"
    );
    assert_eq!(
        fresh.documents[1].path, None,
        "a pathless document answers no path"
    );

    // Present but not analyzed: presence never stands in for analysis.
    let present = MindHandle::source_identities(handle.clone(), batch())
        .await
        .expect("the identity query answers again");
    assert!(present[0].present);
    assert!(!present[0].analyzed, "no finished run settled it");
    assert!(present[1].present);

    // Changing an alias does not change the signed declaration or the next document's path.
    let replay = MindHandle::import_documents(
        handle.clone(),
        DocumentImportRequest {
            batch_id: "batch-one".to_owned(),
            documents: vec![
                source(PLAIN, Some(SOURCE_PATH)),
                source(PLAIN, Some("notes/alias.md")),
                source(WEATHER, None),
            ],
        },
    )
    .await
    .expect("the same batch replays");
    assert!(replay.receipt.replayed, "the retained receipt replays");
    assert_eq!(replay.request_id, fresh.request_id);
    assert_eq!(replay.request_digest, fresh.request_digest);
    assert_eq!(replay.receipt.receipt_id, fresh.receipt.receipt_id);
    assert_eq!(replay.documents.len(), 2);
    assert_eq!(replay.documents[0].path, fresh.documents[0].path);
    assert_eq!(replay.documents[1].entry_id, unseen[1].entry_id);
    assert_eq!(replay.documents[1].path, None);

    // Changed content under the same key conflicts; another batch cannot replace the document.
    let (code, _, _) = refusal(
        MindHandle::import_documents(
            handle.clone(),
            DocumentImportRequest {
                batch_id: "batch-one".to_owned(),
                documents: vec![source("# 别的记录\n", Some(SOURCE_PATH))],
            },
        )
        .await
        .expect_err("a changed request under the key is refused"),
    );
    assert_eq!(code, "IDEMPOTENCY_CONFLICT");
    let (code, _, _) = refusal(
        MindHandle::import_documents(
            handle.clone(),
            DocumentImportRequest {
                batch_id: "batch-two".to_owned(),
                documents: vec![source(PLAIN, Some(SOURCE_PATH))],
            },
        )
        .await
        .expect_err("an occupied document is refused"),
    );
    assert_eq!(code, "KNOWLEDGE_ENTRY_ALREADY_EXISTS");

    // A named version and the current head answer the same first version.
    let named = MindHandle::read_source(handle.clone(), main.entry_id.clone(), Some(1))
        .await
        .expect("the named version reads");
    assert_eq!(named.version, 1);
    assert_eq!(named.bytes, PLAIN);
    assert_eq!(named.path.as_deref(), Some(SOURCE_PATH));
    let current = MindHandle::read_source(handle.clone(), main.entry_id.clone(), None)
        .await
        .expect("the current head reads");
    assert_eq!(current.version, 1);
    assert_eq!(current.bytes, PLAIN);
    assert_eq!(current.path.as_deref(), Some(SOURCE_PATH));

    // One passage is cut from the pinned bytes, with the document's own path.
    let head_end = PLAIN.find('\n').expect("the first line ends") as u64;
    let passage = MindHandle::source_passage(
        handle.clone(),
        PassageRequest {
            entry_id: main.entry_id.clone(),
            version: 1,
            byte_start: 0,
            byte_end: head_end,
        },
    )
    .await
    .expect("the passage cuts");
    assert_eq!(passage.text, "# 站务记录");
    assert_eq!(passage.path.as_deref(), Some(SOURCE_PATH));

    // Every span that is not inside the pinned bytes on character boundaries is refused.
    let inside = PLAIN.find('站').expect("the log names the station") as u64;
    for (byte_start, byte_end) in [
        (0, 0),
        (2, 1),
        (0, PLAIN.len() as u64 + 1),
        (inside + 1, inside + 3),
    ] {
        let (code, message, details) = refusal(
            MindHandle::source_passage(
                handle.clone(),
                PassageRequest {
                    entry_id: main.entry_id.clone(),
                    version: 1,
                    byte_start,
                    byte_end,
                },
            )
            .await
            .expect_err("a span outside the pinned characters is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");
        assert_eq!(details["reason"], "PASSAGE_INVALID", "{message}");
    }

    // Another Mind never sees this one's sources, and an absent document is one absence.
    let elsewhere = MindHandle::source_identities(bystander.clone(), batch())
        .await
        .expect("the other Mind answers its own view");
    assert!(
        elsewhere
            .iter()
            .all(|identity| !identity.present && !identity.analyzed)
    );
    let (code, _, _) = refusal(
        MindHandle::read_source(bystander.clone(), main.entry_id.clone(), None)
            .await
            .expect_err("another Mind cannot read the source"),
    );
    assert_eq!(code, "NOT_FOUND");
    let (code, _, _) = refusal(
        MindHandle::source_passage(
            bystander.clone(),
            PassageRequest {
                entry_id: main.entry_id.clone(),
                version: 1,
                byte_start: 0,
                byte_end: 1,
            },
        )
        .await
        .expect_err("another Mind cannot cut a passage"),
    );
    assert_eq!(code, "NOT_FOUND");
    let (code, _, _) = refusal(
        MindHandle::read_source(handle.clone(), "spec.absent".to_owned(), None)
            .await
            .expect_err("an absent document is refused"),
    );
    assert_eq!(code, "NOT_FOUND");

    // The bytes, the path and the retained receipt all survive a cold reopen.
    MindcoreClient::close(client.clone())
        .await
        .expect("the client closes");
    let reopened = open(&root).await;
    let handle = Instance::new(
        MindcoreClient::open_mind(reopened.clone(), "mind_sources".to_owned())
            .await
            .expect("the handle reopens"),
    );
    let durable = MindHandle::read_source(handle.clone(), main.entry_id.clone(), None)
        .await
        .expect("the reopened read answers");
    assert_eq!(durable.version, 1);
    assert_eq!(durable.bytes, PLAIN);
    assert_eq!(
        durable.path.as_deref(),
        Some(SOURCE_PATH),
        "the path is durable, not a request echo"
    );
    let after = MindHandle::import_documents(
        handle.clone(),
        DocumentImportRequest {
            batch_id: "batch-one".to_owned(),
            documents: vec![
                source(PLAIN, Some(SOURCE_PATH)),
                source(PLAIN, Some("relocated/other.md")),
                source(WEATHER, None),
            ],
        },
    )
    .await
    .expect("the batch re-reads after reopen");
    assert!(
        after.receipt.replayed,
        "the retained receipt still stands after a cold reopen"
    );
    assert_eq!(after.documents[0].path, durable.path);
    assert_eq!(after.documents[1].path, None);
    MindcoreClient::close(reopened)
        .await
        .expect("the client closes");
}

#[tokio::test]
async fn source_bounds_and_live_revocation_refuse_before_any_read() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, "mind_guard").await;
    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_guard".to_owned())
            .await
            .expect("the handle opens"),
    );

    // A batch over the module's own bound is refused before the authority reads a source.
    let too_many: Vec<SourceDocumentInput> = (0..2_001)
        .map(|index| source(&format!("note {index}\n"), None))
        .collect();
    let (code, _, details) = refusal(
        MindHandle::source_identities(
            handle.clone(),
            SourceIdentityQuery {
                documents: too_many,
            },
        )
        .await
        .expect_err("a batch over 2,000 is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "SOURCE_INPUT_INVALID");
    for path in [
        "/etc/passwd".to_owned(),
        "notes/../escape.md".to_owned(),
        "notes/\u{7}name.md".to_owned(),
        "a".repeat(1_025),
    ] {
        let (code, _, details) = refusal(
            MindHandle::source_identities(
                handle.clone(),
                SourceIdentityQuery {
                    documents: vec![source("a note\n", Some(&path))],
                },
            )
            .await
            .expect_err("a path outside the display bounds is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");
        assert_eq!(details["reason"], "SOURCE_PATH_INVALID");
    }

    // The inclusive path bound is accepted, and the document keeps that exact path.
    let longest = "a".repeat(1_024);
    let admitted = MindHandle::import_documents(
        handle.clone(),
        DocumentImportRequest {
            batch_id: "batch-longest".to_owned(),
            documents: vec![source("the long path\n", Some(&longest))],
        },
    )
    .await
    .expect("a 1,024-byte path is accepted");
    assert_eq!(
        admitted.documents[0].path.as_deref(),
        Some(longest.as_str())
    );

    // A malformed batch key refuses before any byte is staged.
    for key in [String::new(), "a".repeat(129), "batch\u{7}one".to_owned()] {
        let (code, _, details) = refusal(
            MindHandle::import_documents(
                handle.clone(),
                DocumentImportRequest {
                    batch_id: key,
                    documents: vec![source("a keyed note\n", None)],
                },
            )
            .await
            .expect_err("a malformed batch key is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");
        assert_eq!(details["reason"], "IDEMPOTENCY_KEY_INVALID");
    }

    // A caller with no grant cannot even open the Mind.
    let (code, _, _) = refusal(
        MindcoreClient::open_mind_as(
            client.clone(),
            "mind_guard".to_owned(),
            "caller_two".to_owned(),
        )
        .await
        .expect_err("a caller without a grant cannot open the Mind"),
    );
    assert_eq!(code, "NOT_FOUND");

    // A live grant reads and writes sources; its revocation refuses the next operation on the
    // already-open handle, and the same handle's profile read no longer sees the Mind at all.
    let issued = MindHandle::issue_grant(
        handle.clone(),
        GrantIssueInput {
            principal_id: "cell_one".to_owned(),
            capabilities: vec!["knowledge_read".to_owned(), "knowledge_write".to_owned()],
            context_ids: None,
            shared_access: None,
            subject_id: None,
            expires_at: None,
            idempotency_key: "g-source-cell".to_owned(),
        },
    )
    .await
    .expect("the owner issues the cell grant");
    let cell = Instance::new(
        MindcoreClient::open_mind_as(
            client.clone(),
            "mind_guard".to_owned(),
            "cell_one".to_owned(),
        )
        .await
        .expect("the granted cell opens"),
    );
    let cell_document = MindHandle::import_documents(
        cell.clone(),
        DocumentImportRequest {
            batch_id: "batch-cell".to_owned(),
            documents: vec![source("the cell note\n", None)],
        },
    )
    .await
    .expect("the cell imports while its grant is live");
    assert_eq!(cell_document.documents.len(), 1);
    let live = MindHandle::source_identities(
        cell.clone(),
        SourceIdentityQuery {
            documents: vec![source("the cell note\n", None)],
        },
    )
    .await
    .expect("the cell identifies while its grant is live");
    assert!(live[0].present);

    let revoked = MindHandle::revoke_grant(
        handle.clone(),
        GrantRevokeInput {
            grant_id: issued.grant_id,
            expected_revision: 1,
            idempotency_key: "g-source-revoke".to_owned(),
        },
    )
    .await
    .expect("the owner revokes the grant");
    assert!(revoked.revoked);
    let (code, _, _) = refusal(
        MindHandle::import_documents(
            cell.clone(),
            DocumentImportRequest {
                batch_id: "batch-cell-late".to_owned(),
                documents: vec![source("a late note\n", None)],
            },
        )
        .await
        .expect_err("a revoked grant refuses the import"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
    let (code, _, _) = refusal(
        MindHandle::source_identities(
            cell.clone(),
            SourceIdentityQuery {
                documents: vec![source("the cell note\n", None)],
            },
        )
        .await
        .expect_err("a revoked grant refuses identities"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
    let (code, _, _) = refusal(
        MindHandle::read_source(
            cell.clone(),
            cell_document.documents[0].entry_id.clone(),
            None,
        )
        .await
        .expect_err("a revoked grant refuses the current read"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
    let (code, _, _) = refusal(
        MindHandle::source_passage(
            cell.clone(),
            PassageRequest {
                entry_id: cell_document.documents[0].entry_id.clone(),
                version: 1,
                byte_start: 0,
                byte_end: 1,
            },
        )
        .await
        .expect_err("a revoked grant refuses a passage"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
    let (code, _, _) = refusal(
        MindHandle::profile(cell.clone())
            .await
            .expect_err("a revoked caller no longer sees the Mind"),
    );
    assert_eq!(code, "NOT_FOUND");
    let (code, _, _) = refusal(
        MindHandle::ingest_status(cell.clone(), "run-cell".to_owned())
            .await
            .expect_err("a revoked grant refuses a run status"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
    let (code, _, _) = refusal(
        MindHandle::list_ingest_runs(cell.clone())
            .await
            .expect_err("a revoked grant refuses the run listing"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
    let (code, _, _) = refusal(
        MindHandle::start_ingest(
            cell,
            StartIngestRequest {
                run_id: "run-cell".to_owned(),
                import: None,
                sources: Some(vec![SourcePin {
                    entry_id: "spec.missing".to_owned(),
                    version: 1,
                    digest: "0".repeat(64),
                }]),
                source_note: None,
            },
        )
        .await
        .expect_err("a revoked grant refuses a start"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
}

#[tokio::test]
async fn every_mind_info_carries_a_truthful_production_summary() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    let created = MindcoreClient::create_mind(
        client.clone(),
        Some(CreateMindOptions {
            mind_id: Some("mind_summary".to_owned()),
            display_name: None,
        }),
    )
    .await
    .expect("the Mind is created");
    assert_eq!(
        created.production.kind,
        ProductionKind::UnfinishedSetup,
        "a brand new Mind is an unfinished setup without a read"
    );
    assert_eq!(created.production.document_count, Some(0));
    assert!(created.production.run.is_none());

    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_summary".to_owned())
            .await
            .expect("the handle opens"),
    );
    let imported = MindHandle::import_documents(
        handle.clone(),
        DocumentImportRequest {
            batch_id: "batch-summary".to_owned(),
            documents: vec![source(PLAIN, Some(SOURCE_PATH))],
        },
    )
    .await
    .expect("the batch imports");
    let with_material = MindcoreClient::get_mind(client.clone(), "mind_summary".to_owned())
        .await
        .expect("the Mind reads");
    assert_eq!(
        with_material.production.kind,
        ProductionKind::UnfinishedSetup,
        "material without a saved definition is still an unfinished setup"
    );
    assert_eq!(
        with_material.production.document_count,
        Some(1),
        "the authorized count is real before any run"
    );
    let listed = MindcoreClient::list_minds(client.clone())
        .await
        .expect("the list answers");
    let row = listed
        .iter()
        .find(|info| info.id == "mind_summary")
        .expect("the Mind is listed");
    assert_eq!(row.production.document_count, Some(1));

    let saved = MindcoreClient::save_profile(
        client.clone(),
        "mind_summary".to_owned(),
        definition("白湖科考站", &["科考"], None, &[]),
    )
    .await
    .expect("the definition saves");
    let readable = MindcoreClient::get_mind(client.clone(), "mind_summary".to_owned())
        .await
        .expect("the Mind reads");
    assert_eq!(readable.production.kind, ProductionKind::Readable);
    assert_eq!(readable.production.document_count, Some(1));
    assert!(readable.production.run.is_none());

    // A saved definition with no material is its own state, not an error.
    create(&client, "mind_blank").await;
    MindcoreClient::save_profile(
        client.clone(),
        "mind_blank".to_owned(),
        definition("空站", &[], None, &[]),
    )
    .await
    .expect("the definition saves");
    let blank = MindcoreClient::get_mind(client.clone(), "mind_blank".to_owned())
        .await
        .expect("the blank Mind reads");
    assert_eq!(blank.production.kind, ProductionKind::Blank);
    assert_eq!(blank.production.document_count, Some(0));
    assert!(blank.production.run.is_none());

    // A started, unfinished run is the interrupted state and the listing names it.
    let step = MindHandle::start_ingest(
        handle.clone(),
        StartIngestRequest {
            run_id: "run-summary".to_owned(),
            import: Some(imported),
            sources: None,
            source_note: None,
        },
    )
    .await
    .expect("the run starts");
    assert_eq!(step.kind, IngestStepKind::Needs);
    let interrupted = MindcoreClient::get_mind(client.clone(), "mind_summary".to_owned())
        .await
        .expect("the Mind reads");
    assert_eq!(interrupted.production.kind, ProductionKind::Interrupted);
    assert_eq!(interrupted.production.document_count, Some(1));
    let run = interrupted.production.run.expect("the run is summarized");
    assert_eq!(run.run_id, "run-summary");
    assert_eq!(run.total_documents, 1);
    assert_eq!(run.settled_documents, 0);
    assert_eq!(run.methodology, "mindcore-perspective-v2");
    assert_eq!(
        run.profile_digest.as_deref(),
        Some(saved.profile_digest.as_str())
    );

    // The handle's own info is the open-time snapshot, and a capture-only cell still opens.
    let snapshot = handle
        .with(|handle| handle.info())
        .expect("the handle answers its snapshot");
    assert_eq!(
        snapshot.production.kind,
        ProductionKind::UnfinishedSetup,
        "info() answers the snapshot openMind read"
    );
    MindHandle::issue_grant(
        handle.clone(),
        GrantIssueInput {
            principal_id: "cell_one".to_owned(),
            capabilities: vec!["capture".to_owned()],
            context_ids: None,
            shared_access: None,
            subject_id: None,
            expires_at: None,
            idempotency_key: "g-summary-cell".to_owned(),
        },
    )
    .await
    .expect("the owner issues a capture grant");
    let cell = Instance::new(
        MindcoreClient::open_mind_as(
            client.clone(),
            "mind_summary".to_owned(),
            "cell_one".to_owned(),
        )
        .await
        .expect("a capture-only cell still opens"),
    );
    assert_eq!(cell.with(|handle| handle.principal_id()), "cell_one");
    let cell_info = cell
        .with(|handle| handle.info())
        .expect("the cell answers its snapshot");
    assert_eq!(
        cell_info.production.kind,
        ProductionKind::Unavailable,
        "a capture-only reader gets no summary, not the owning client's"
    );
    assert_eq!(
        cell_info.production.document_count, None,
        "no owner count is disclosed"
    );
    assert!(
        cell_info.production.run.is_none(),
        "no owner run is disclosed"
    );
    // The explicit reads still enforce that principal's live authority.
    let (code, _, _) = refusal(
        MindHandle::ingest_status(cell.clone(), "run-summary".to_owned())
            .await
            .expect_err("a capture-only cell has no run status"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");

    // A cell granted the supplemental read answers its own truthful summary, never the client's.
    MindHandle::issue_grant(
        handle.clone(),
        GrantIssueInput {
            principal_id: "cell_reader".to_owned(),
            capabilities: vec!["knowledge_read".to_owned()],
            context_ids: None,
            shared_access: None,
            subject_id: None,
            expires_at: None,
            idempotency_key: "g-summary-reader".to_owned(),
        },
    )
    .await
    .expect("the owner issues a read grant");
    let reader = Instance::new(
        MindcoreClient::open_mind_as(
            client.clone(),
            "mind_summary".to_owned(),
            "cell_reader".to_owned(),
        )
        .await
        .expect("the read cell opens"),
    );
    let reader_info = reader
        .with(|handle| handle.info())
        .expect("the reader answers its snapshot");
    assert_eq!(
        reader_info.production.kind,
        ProductionKind::Readable,
        "the reader sees the material but none of the client's runs"
    );
    assert_eq!(reader_info.production.document_count, Some(1));
    assert!(
        reader_info.production.run.is_none(),
        "the run listing is per requester, so the cell has none"
    );

    // The summary survives a cold reopen.
    MindcoreClient::close(client.clone())
        .await
        .expect("the client closes");
    let reopened = open(&root).await;
    let durable = MindcoreClient::get_mind(reopened.clone(), "mind_summary".to_owned())
        .await
        .expect("the reopened read answers");
    assert_eq!(durable.production.kind, ProductionKind::Interrupted);
    assert_eq!(
        durable.production.run.map(|run| run.run_id),
        Some("run-summary".to_owned())
    );
    MindcoreClient::close(reopened)
        .await
        .expect("the client closes");
}

#[tokio::test]
async fn an_import_start_answers_the_next_step_and_refuses_a_changed_identity() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, "mind_import").await;
    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_import".to_owned())
            .await
            .expect("the handle opens"),
    );
    MindcoreClient::save_profile(
        client.clone(),
        "mind_import".to_owned(),
        definition("白湖科考站", &["科考"], None, &[]),
    )
    .await
    .expect("the definition saves");
    let imported = MindHandle::import_documents(
        handle.clone(),
        DocumentImportRequest {
            batch_id: "batch-import".to_owned(),
            documents: vec![
                source(PLAIN, Some(SOURCE_PATH)),
                source(WEATHER, Some("notes/weather.md")),
            ],
        },
    )
    .await
    .expect("the batch imports");
    let first = imported.documents[0].entry_id.clone();
    let start = |run_id: &str,
                 import: Option<mindcore_nshm::DocumentImportResult>,
                 note: Option<&str>| StartIngestRequest {
        run_id: run_id.to_owned(),
        import,
        sources: None,
        source_note: note.map(str::to_owned),
    };

    let first_step = MindHandle::start_ingest(
        handle.clone(),
        start("run-import", Some(imported.clone()), Some("first batch")),
    )
    .await
    .expect("the run starts");
    assert_eq!(first_step.kind, IngestStepKind::Needs);
    let request = first_step.request.expect("the step names a call");
    assert_eq!(request.role, IngestRole::Access);
    assert_eq!(request.document_id.as_deref(), Some(first.as_str()));
    assert!(!request.system_prompt.is_empty());
    assert!(request.output_schema.is_object());
    let payload: JsonValue =
        serde_json::from_str(&request.payload).expect("the payload is one JSON document");
    assert_eq!(payload["methodology"], "mindcore-perspective-v2");
    assert_eq!(payload["source_note"], "first batch");

    // The exact same start answers the journaled run and its same call.
    let again = MindHandle::start_ingest(
        handle.clone(),
        start("run-import", Some(imported.clone()), Some("first batch")),
    )
    .await
    .expect("the same start is idempotent");
    assert_eq!(again.kind, IngestStepKind::Needs);
    assert_eq!(
        again.request.expect("the replay names a call").call_id,
        request.call_id
    );
    assert_eq!(
        MindHandle::list_ingest_runs(handle.clone())
            .await
            .expect("the listing answers")
            .len(),
        1,
        "the replay mints no second run"
    );

    // A changed import identity is still refused after the valid start.
    let mut altered = imported.clone();
    altered.request_digest = format!("0{}", &altered.request_digest[1..]);
    let (code, _, details) = refusal(
        MindHandle::start_ingest(handle.clone(), start("run-import", Some(altered), None))
            .await
            .expect_err("a changed identity is refused"),
    );
    assert_eq!(code, "IDEMPOTENCY_CONFLICT");
    assert_eq!(details["reason"], "REQUEST_DIGEST_MISMATCH");

    // A reordered selection is not the documents that receipt committed.
    let mut reordered = imported.clone();
    reordered.documents.reverse();
    let (code, _, _) = refusal(
        MindHandle::start_ingest(handle.clone(), start("run-import", Some(reordered), None))
            .await
            .expect_err("a reordered selection is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");

    // The run's status is the journal's, document by document.
    let status = MindHandle::ingest_status(handle.clone(), "run-import".to_owned())
        .await
        .expect("the status answers");
    assert_eq!(status.total_documents, 2);
    assert_eq!(status.settled_documents, 0);
    assert_eq!(status.documents.len(), 2);
    assert!(
        status
            .documents
            .iter()
            .all(|document| document.state == DocumentProgressState::Pending)
    );
    assert_eq!(status.documents[0].path.as_deref(), Some(SOURCE_PATH));

    // A failed reply writes no checkpoint, so the same call is asked again.
    let retried = MindHandle::ingest_answer(
        handle.clone(),
        IngestAnswerInput {
            run_id: "run-import".to_owned(),
            call_id: request.call_id.clone(),
            reply: RoleReply {
                kind: RoleReplyKind::Failed,
                value: None,
                detail: Some("the host did not answer".to_owned()),
            },
        },
    )
    .await
    .expect("a failed reply is accepted");
    assert_eq!(retried.kind, IngestStepKind::Needs);
    assert_eq!(
        retried.request.expect("the call is asked again").call_id,
        request.call_id
    );

    // Output the closed schema does not admit is refused and checkpoints nothing.
    let (code, _, _) = refusal(
        MindHandle::ingest_answer(
            handle.clone(),
            IngestAnswerInput {
                run_id: "run-import".to_owned(),
                call_id: request.call_id.clone(),
                reply: RoleReply {
                    kind: RoleReplyKind::Output,
                    value: Some(json!({})),
                    detail: None,
                },
            },
        )
        .await
        .expect_err("an output outside the schema is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");

    // A second run while one is unfinished is the authority's own refusal.
    let (code, _, details) = refusal(
        MindHandle::start_ingest(
            handle.clone(),
            start("run-second", Some(imported.clone()), None),
        )
        .await
        .expect_err("a second run is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "RUN_IN_PROGRESS");

    // Nothing settled yet: the contributions are empty, not invented.
    let contributions = MindHandle::run_contributions(handle.clone(), "run-import".to_owned())
        .await
        .expect("the contributions answer");
    assert!(contributions.memory_record_ids.is_empty());
    assert!(contributions.knowledge_entry_ids.is_empty());
    assert!(contributions.cognition_append_seqs.is_empty());
    assert!(contributions.revised_cognition_append_seqs.is_empty());
}

#[tokio::test]
async fn an_ordered_start_pins_existing_and_new_sources_and_requires_a_definition() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, "mind_pins").await;
    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_pins".to_owned())
            .await
            .expect("the handle opens"),
    );
    MindcoreClient::save_profile(
        client.clone(),
        "mind_pins".to_owned(),
        definition("白湖科考站", &["科考"], None, &[]),
    )
    .await
    .expect("the definition saves");
    let first = MindHandle::import_documents(
        handle.clone(),
        DocumentImportRequest {
            batch_id: "batch-a".to_owned(),
            documents: vec![source(PLAIN, Some(SOURCE_PATH))],
        },
    )
    .await
    .expect("the first batch imports");
    let second = MindHandle::import_documents(
        handle.clone(),
        DocumentImportRequest {
            batch_id: "batch-b".to_owned(),
            documents: vec![source(WEATHER, Some("notes/weather.md"))],
        },
    )
    .await
    .expect("the second batch imports");
    let pins = vec![
        SourcePin {
            entry_id: first.documents[0].entry_id.clone(),
            version: 1,
            digest: first.documents[0].digest.clone(),
        },
        SourcePin {
            entry_id: second.documents[0].entry_id.clone(),
            version: 1,
            digest: second.documents[0].digest.clone(),
        },
    ];
    let ordered = |run_id: &str, sources: Vec<SourcePin>, note: Option<&str>| StartIngestRequest {
        run_id: run_id.to_owned(),
        import: None,
        sources: Some(sources),
        source_note: note.map(str::to_owned),
    };

    let step = MindHandle::start_ingest(
        handle.clone(),
        ordered("run-pins", pins.clone(), Some("both batches")),
    )
    .await
    .expect("the ordered run starts");
    assert_eq!(step.kind, IngestStepKind::Needs);
    assert_eq!(
        step.request.expect("the first call").document_id.as_deref(),
        Some(first.documents[0].entry_id.as_str()),
        "the selection order is the run order"
    );
    let status = MindHandle::ingest_status(handle.clone(), "run-pins".to_owned())
        .await
        .expect("the status answers");
    assert_eq!(status.total_documents, 2);
    assert_eq!(status.documents[0].path.as_deref(), Some(SOURCE_PATH));
    assert_eq!(
        status.documents[1].path.as_deref(),
        Some("notes/weather.md")
    );

    // Exactly one branch starts a run.
    for request in [
        StartIngestRequest {
            run_id: "run-both".to_owned(),
            import: Some(first.clone()),
            sources: Some(pins.clone()),
            source_note: None,
        },
        StartIngestRequest {
            run_id: "run-neither".to_owned(),
            import: None,
            sources: None,
            source_note: None,
        },
    ] {
        let (code, _, details) = refusal(
            MindHandle::start_ingest(handle.clone(), request)
                .await
                .expect_err("an ambiguous start is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");
        assert_eq!(details["reason"], "INGEST_SELECTION_INVALID");
    }

    // The batch note is bounded here, before the authority.
    let (code, _, details) = refusal(
        MindHandle::start_ingest(
            handle.clone(),
            ordered("run-long-note", pins.clone(), Some(&"长".repeat(501))),
        )
        .await
        .expect_err("an oversized note is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "SOURCE_NOTE_INVALID");

    // A wrong pin is refused on the pin, before the run's single-run guard is reached.
    let mut wrong = pins.clone();
    wrong[0].digest = "0".repeat(64);
    let (code, _, _) = refusal(
        MindHandle::start_ingest(handle.clone(), ordered("run-wrong-digest", wrong, None))
            .await
            .expect_err("a mismatched digest is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    let (code, _, _) = refusal(
        MindHandle::start_ingest(
            handle.clone(),
            ordered(
                "run-wrong-version",
                vec![SourcePin {
                    entry_id: pins[0].entry_id.clone(),
                    version: 2,
                    digest: pins[0].digest.clone(),
                }],
                None,
            ),
        )
        .await
        .expect_err("an absent version is refused"),
    );
    assert_eq!(code, "NOT_FOUND");

    // The new contract refuses a run before a definition is saved, and nothing else.
    create(&client, "mind_unprofiled").await;
    let unprofiled = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_unprofiled".to_owned())
            .await
            .expect("the handle opens"),
    );
    let imported = MindHandle::import_documents(
        unprofiled.clone(),
        DocumentImportRequest {
            batch_id: "batch-unprofiled".to_owned(),
            documents: vec![source(PLAIN, Some(SOURCE_PATH))],
        },
    )
    .await
    .expect("the import stays available without a definition");
    let (code, _, details) = refusal(
        MindHandle::start_ingest(
            unprofiled,
            StartIngestRequest {
                run_id: "run-unprofiled".to_owned(),
                import: None,
                sources: Some(vec![SourcePin {
                    entry_id: imported.documents[0].entry_id.clone(),
                    version: 1,
                    digest: imported.documents[0].digest.clone(),
                }]),
                source_note: None,
            },
        )
        .await
        .expect_err("a run needs a saved definition"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "PROFILE_ABSENT");

    MindcoreClient::close(client)
        .await
        .expect("the client closes");
}

#[tokio::test]
async fn a_run_continuation_refuses_what_the_authority_never_journaled() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, "mind_runs").await;
    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_runs".to_owned())
            .await
            .expect("the handle opens"),
    );

    // A fresh Mind journals no run.
    assert!(
        MindHandle::list_ingest_runs(handle.clone())
            .await
            .expect("the listing answers")
            .is_empty(),
        "no run is invented for a Mind that never started one"
    );
    for error in [
        MindHandle::ingest_step(handle.clone(), "run-missing".to_owned())
            .await
            .expect_err("an unseen run has no step"),
        MindHandle::ingest_status(handle.clone(), "run-missing".to_owned())
            .await
            .expect_err("an unseen run has no status"),
        MindHandle::run_contributions(handle.clone(), "run-missing".to_owned())
            .await
            .expect_err("an unseen run contributed nothing"),
    ] {
        assert_eq!(refusal(error).0, "NOT_FOUND");
    }

    // An answer names a journaled run before its reply is interpreted.
    let (code, _, _) = refusal(
        MindHandle::ingest_answer(
            handle.clone(),
            IngestAnswerInput {
                run_id: "run-missing".to_owned(),
                call_id: "call-one".to_owned(),
                reply: RoleReply {
                    kind: RoleReplyKind::Output,
                    value: Some(json!({"claims": []})),
                    detail: None,
                },
            },
        )
        .await
        .expect_err("an unseen run answers no call"),
    );
    assert_eq!(code, "NOT_FOUND");

    // A reply that does not carry exactly the one member its kind names is this module's refusal.
    for reply in [
        RoleReply {
            kind: RoleReplyKind::Output,
            value: None,
            detail: None,
        },
        RoleReply {
            kind: RoleReplyKind::Output,
            value: Some(json!({})),
            detail: Some("why".to_owned()),
        },
        RoleReply {
            kind: RoleReplyKind::Failed,
            value: Some(json!({})),
            detail: Some("why".to_owned()),
        },
        RoleReply {
            kind: RoleReplyKind::Failed,
            value: None,
            detail: None,
        },
    ] {
        let (code, _, details) = refusal(
            MindHandle::ingest_answer(
                handle.clone(),
                IngestAnswerInput {
                    run_id: "run-missing".to_owned(),
                    call_id: "call-one".to_owned(),
                    reply,
                },
            )
            .await
            .expect_err("a malformed reply is refused"),
        );
        assert_eq!(code, "INVALID_INPUT");
        assert_eq!(details["reason"], "ROLE_REPLY_INVALID");
    }

    // The closed and disposed checks precede any authority read.
    handle.with_mut(|handle| handle.close());
    let (code, _, details) = refusal(
        MindHandle::ingest_step(handle.clone(), "run-missing".to_owned())
            .await
            .expect_err("a closed handle refuses the step"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "HANDLE_CLOSED");
    handle.dispose();
    let error = MindHandle::ingest_status(handle.clone(), "run-missing".to_owned())
        .await
        .expect_err("a disposed handle refuses the status");
    assert!(
        matches!(&error, JsError::Type(message) if message.contains("disposed")),
        "expected a disposal TypeError, got {error:?}"
    );
}

#[tokio::test]
async fn created_minds_outlive_a_close_and_a_cold_reopen() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;

    let created = MindcoreClient::create_mind(
        client.clone(),
        Some(CreateMindOptions {
            mind_id: Some("mind_one".to_owned()),
            display_name: Some("First".to_owned()),
        }),
    )
    .await
    .expect("the Mind is created");
    assert_eq!(created.id, "mind_one");
    assert_eq!(created.display_name.as_deref(), Some("First"));
    assert_eq!(created.status, MindStatusKind::Active);
    assert_eq!(created.knowledge_collection, "mind:mind_one");
    assert!(!created.carrier_entry_id.is_empty());
    assert!(!created.created_at.is_empty());

    let listed = MindcoreClient::list_minds(client.clone())
        .await
        .expect("the Mind is listed");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "mind_one");

    let fetched = MindcoreClient::get_mind(client.clone(), "mind_one".to_owned())
        .await
        .expect("the Mind reads back");
    assert_eq!(fetched.knowledge_collection, created.knowledge_collection);

    MindcoreClient::close(client.clone())
        .await
        .expect("the client closes");
    assert!(client.with(|client| client.is_closed()));
    MindcoreClient::close(client.clone())
        .await
        .expect("closing twice is a no-op");

    // The same process reopens the same file: nothing kept it claimed.
    let reopened = open(&root).await;
    let listed = MindcoreClient::list_minds(reopened.clone())
        .await
        .expect("the Mind is listed after the reopen");
    assert_eq!(
        listed
            .iter()
            .map(|mind| mind.id.as_str())
            .collect::<Vec<_>>(),
        ["mind_one"]
    );
    MindcoreClient::close(reopened)
        .await
        .expect("the reopened client closes");
}

#[tokio::test]
async fn one_handle_closing_leaves_its_sibling_and_the_client_usable() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, "mind_one").await;
    create(&client, "mind_two").await;

    let first = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_one".to_owned())
            .await
            .expect("the first handle opens"),
    );
    let second = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_two".to_owned())
            .await
            .expect("the second handle opens"),
    );
    assert_eq!(first.with(|handle| handle.mind_id()), "mind_one");
    assert_eq!(
        first.with(|handle| handle.principal_id()),
        "caller_one",
        "the handle keeps the client's principal"
    );
    assert_eq!(
        second
            .with(|handle| handle.info())
            .expect("the second handle answers")
            .id,
        "mind_two"
    );

    first.with_mut(|handle| handle.close());
    assert!(first.with(|handle| handle.is_closed()));
    let (code, _, details) = refusal(
        first
            .with(|handle| handle.info())
            .expect_err("a closed handle refuses its Mind"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "HANDLE_CLOSED");
    assert!(!second.with(|handle| handle.is_closed()));
    assert!(second.with(|handle| handle.info()).is_ok());
    assert_eq!(
        MindcoreClient::list_minds(client.clone())
            .await
            .expect("the client still answers")
            .len(),
        2
    );

    // Disposing a handle drops only that handle.
    first.dispose();
    assert!(first.is_disposed());
    assert!(second.with(|handle| handle.info()).is_ok());

    // Closing the client closes the handles it opened.
    MindcoreClient::close(client)
        .await
        .expect("the client closes");
    assert!(second.with(|handle| handle.is_closed()));
    let (_, _, details) = refusal(
        second
            .with(|handle| handle.info())
            .expect_err("the client's close reaches its handles"),
    );
    assert_eq!(details["reason"], "HANDLE_CLOSED");
}

#[tokio::test]
async fn a_second_owner_of_the_same_database_is_refused_until_the_first_closes() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;

    // The claim is taken before any tenant work, so a refused second open leaves the file as it
    // found it: no connection, no activation write, no WAL frame.
    let tenant = root.join("tenants").join("tenant_one");
    let snapshot = || {
        (
            std::fs::read(tenant.join("authority.sqlite3")).ok(),
            std::fs::read(tenant.join("authority.sqlite3-wal")).ok(),
        )
    };
    let before = snapshot();

    let (code, _, details) = refusal(
        MindcoreClient::open(options(&root))
            .await
            .expect_err("a second owner is refused"),
    );
    assert_eq!(code, "INTERNAL_ERROR");
    assert_eq!(details["reason"], "STORE_ALREADY_OPEN");
    assert_eq!(details["retry_class"], "terminal");
    assert_eq!(
        snapshot(),
        before,
        "a refused second open wrote to the authority"
    );

    // The refusal left the owner untouched: it still writes and reads through its own connection.
    create(&client, "mind_one").await;
    assert_eq!(
        MindcoreClient::list_minds(client.clone())
            .await
            .expect("the owner still answers")
            .len(),
        1
    );

    MindcoreClient::close(client)
        .await
        .expect("the first client closes");
    let reopened = open(&root).await;
    assert!(!reopened.with(|client| client.is_closed()));
    MindcoreClient::close(reopened)
        .await
        .expect("the reopened client closes");
}

#[tokio::test]
async fn a_close_with_a_live_handle_stops_every_connection_the_client_opened() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, "mind_one").await;
    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_one".to_owned())
            .await
            .expect("the handle opens"),
    );

    let database = root
        .join("tenants")
        .join("tenant_one")
        .join("authority.sqlite3");
    assert!(
        database.is_file(),
        "the open created the tenant's authority"
    );

    MindcoreClient::close(client.clone())
        .await
        .expect("the client closes");
    // The handle keeps its composition alive, yet it serves nothing and the released claim lets
    // this process read the same file back at once.
    assert!(handle.with(|handle| handle.is_closed()));
    assert!(
        handle.with(|handle| handle.info()).is_err(),
        "a handle of a closed client still answers"
    );

    let reopened = open(&root).await;
    assert_eq!(
        MindcoreClient::list_minds(reopened.clone())
            .await
            .expect("the Mind survives the close")
            .len(),
        1
    );
    MindcoreClient::close(reopened)
        .await
        .expect("the reopened client closes");
}

#[tokio::test]
async fn an_overlapping_close_is_served_the_same_release() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;

    // The first caller takes its first poll: it clones the state and starts waiting for the two
    // worker exits, which cannot have answered before that poll sent the close.
    let first = MindcoreClient::close(client.clone());
    tokio::pin!(first);
    tokio::select! {
        biased;
        outcome = &mut first => {
            // The workers answered inside the first poll: nothing overlapped, and the release is
            // complete, which the reopen below still proves.
            outcome.expect("the first close answers");
        }
        _ = tokio::task::yield_now() => {
            // A caller arriving while that wait is pending must observe the release, not the empty
            // state the first caller already took.
            MindcoreClient::close(client.clone())
                .await
                .expect("the overlapping close answers");
            first.as_mut().await.expect("the first close answers too");
        }
    }

    // The claim is free at every answer: this process reopens the file at once.
    let reopened = open(&root).await;
    assert!(!reopened.with(|client| client.is_closed()));
    MindcoreClient::close(reopened)
        .await
        .expect("the reopened client closes");
}

#[tokio::test]
async fn a_dispose_during_close_answers_without_touching_the_dropped_client() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;

    // Hold the close at its worker wait: its first poll takes the state and cannot finish there.
    let closing = MindcoreClient::close(client.clone());
    tokio::pin!(closing);
    tokio::select! {
        biased;
        outcome = &mut closing => {
            outcome.expect("the close answers");
            return;
        }
        _ = tokio::task::yield_now() => {}
    }

    // Disposing mid-wait drops the client's value and the state it held; the wait must still answer
    // instead of borrowing the dropped instance.
    client.dispose();
    closing
        .as_mut()
        .await
        .expect("a close whose client is disposed mid-wait still answers");

    // The claim is gone: this process reopens the file at once.
    let reopened = open(&root).await;
    assert!(!reopened.with(|client| client.is_closed()));
    MindcoreClient::close(reopened)
        .await
        .expect("the reopened client closes");
}

#[tokio::test]
async fn a_disposed_client_releases_the_claim_a_live_handle_would_keep() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, "mind_one").await;
    // The handle keeps a clone of the store's connection, so a release that waited for the last
    // holder would outlive the dispose.
    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), "mind_one".to_owned())
            .await
            .expect("the handle opens"),
    );

    // The host tears down with dispose and never awaits close.
    client.dispose();
    assert!(client.is_disposed());
    assert!(handle.with(|handle| handle.is_closed()));

    // The claim is free for this process: the same file opens again, and the Mind is still there.
    // Dispose cannot wait (it runs no async work), so the release is the two workers' own exit:
    // the loop yields to them and fails if they never free the claim.
    let reopened = reopen(&root).await;
    let listed = MindcoreClient::list_minds(reopened.clone())
        .await
        .expect("the Mind is listed after the dispose");
    assert_eq!(
        listed
            .iter()
            .map(|mind| mind.id.as_str())
            .collect::<Vec<_>>(),
        ["mind_one"]
    );
    MindcoreClient::close(reopened)
        .await
        .expect("the reopened client closes");
}

/// Opens `root` again once the disposed client's workers released it, up to a bound that only an
/// unreleased claim reaches.
async fn reopen(root: &Path) -> Instance<MindcoreClient> {
    for _ in 0..1_000 {
        match MindcoreClient::open(options(root)).await {
            Ok(client) => return Instance::new(client),
            Err(error) => {
                // Only the claim of the client the test just disposed is acceptable here.
                let (code, _, details) = refusal(error);
                assert_eq!(code, "INTERNAL_ERROR");
                assert_eq!(details["reason"], "STORE_ALREADY_OPEN");
            }
        }
        tokio::task::yield_now().await;
    }
    panic!("a disposed client kept the authority claimed");
}

#[cfg(unix)]
#[tokio::test]
async fn an_authority_leaf_that_escapes_the_tenant_is_refused_before_the_store_opens() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let tenant = root.join("tenants").join("tenant_one");
    std::fs::create_dir_all(&tenant).expect("the tenant directory");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&outside).expect("the outside directory");
    let target = outside.join("authority.sqlite3");
    std::fs::write(&target, b"another tenant's authority").expect("the outside file");
    std::os::unix::fs::symlink(&target, tenant.join("authority.sqlite3"))
        .expect("the escaping leaf");

    let (code, message, _) = refusal(
        MindcoreClient::open(options(&root))
            .await
            .expect_err("an escaping authority leaf is refused"),
    );
    assert_eq!(code, "INTERNAL_ERROR");
    assert!(
        message.contains("outside the tenant directory"),
        "the storage's own containment refusal, got {message}"
    );
    // Nothing opened the file: the target keeps its bytes, and no WAL, shared memory, journal or
    // open lock appeared beside it.
    assert_eq!(
        std::fs::read(&target).expect("the target is still readable"),
        b"another tenant's authority",
        "a refused leaf was written through"
    );
    let mut beside: Vec<_> = std::fs::read_dir(&outside)
        .expect("the outside directory")
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    beside.sort();
    assert_eq!(
        beside,
        [std::ffi::OsString::from("authority.sqlite3")],
        "a refused leaf left a companion beside its target"
    );
    assert!(
        !tenant.join(".mindcore-open.lock").exists(),
        "a refused leaf took the store's open lock"
    );
}

#[test]
fn a_non_token_tenant_creates_nothing() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    for tenant in ["../escape", "Tenant", "", "."] {
        let mindcore_runtime::SpokeResult::Reject(reject) =
            mindcore_runtime::tenant_database(&root, tenant)
        else {
            panic!("{tenant:?} is not a tenant token");
        };
        // The caller's own input, refused as input rather than as a storage fault.
        assert_eq!(reject.code.as_str(), "INVALID_INPUT", "{tenant:?}");
        let details = reject.details.expect("the fixed details");
        assert_eq!(details["reason"], "TENANT_INVALID", "{tenant:?}");
        assert_eq!(details["retry_class"], "terminal", "{tenant:?}");
    }
    assert!(
        !root.exists(),
        "a refused tenant never created the authority root"
    );
}

#[tokio::test]
async fn a_disposed_client_refuses_instead_of_panicking() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    client.dispose();

    let error = MindcoreClient::list_minds(client.clone())
        .await
        .expect_err("a disposed client refuses its methods");
    assert!(
        matches!(&error, JsError::Type(message) if message.contains("disposed")),
        "expected a disposal TypeError, got {error:?}"
    );
    let error = MindcoreClient::close(client.clone())
        .await
        .expect_err("a disposed client cannot close");
    assert!(matches!(error, JsError::Type(_)));
}

#[tokio::test]
async fn authority_refusals_round_trip_through_the_probe() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    let request = Some(CreateMindOptions {
        mind_id: Some("mind_dup".to_owned()),
        display_name: None,
    });
    MindcoreClient::create_mind(client.clone(), request.clone())
        .await
        .expect("the first write succeeds");

    let (code, message, details) = refusal(
        MindcoreClient::create_mind(client.clone(), request)
            .await
            .expect_err("the taken id is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "MIND_ALREADY_EXISTS");

    let probe = RefusalProbe(serde_json::json!({
        "code": code,
        "message": message.clone(),
        "details": details.clone(),
    }));
    let parsed = MindcoreClient::parse_refusal(probe).expect("the refusal parses back");
    assert_eq!(parsed.code, SpokeRejectCode::InvalidInput);
    assert_eq!(parsed.message, message);
    assert_eq!(parsed.details, Some(details));

    let unknown = RefusalProbe(serde_json::json!({"code": "NOT_A_REJECTION_CODE"}));
    assert!(MindcoreClient::parse_refusal(unknown).is_none());
    let unrelated = RefusalProbe(serde_json::json!("just a string"));
    assert!(MindcoreClient::parse_refusal(unrelated).is_none());

    // A refusal the authority raised without details throws without that property at all.
    let missing = MindcoreClient::get_mind(client.clone(), "no_such_mind".to_owned())
        .await
        .expect_err("a missing Mind is refused");
    let JsError::Fields(fields) = &missing else {
        panic!("expected a structured refusal, got {missing:?}");
    };
    assert_eq!(
        fields.field("code").and_then(JsonValue::as_str),
        Some("NOT_FOUND")
    );
    assert!(
        fields.field("details").is_none(),
        "a refusal without details must not carry the property"
    );

    MindcoreClient::close(client)
        .await
        .expect("the client closes");
}
