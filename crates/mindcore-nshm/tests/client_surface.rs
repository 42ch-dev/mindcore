//! The authenticated client and its Mind handles, driven as a host drives them.
//!
//! Every journey here runs the real composition: one tenant authority root under a temporary
//! directory, one owning client, and the handles it opens. Nothing is mocked, so a teardown that
//! kept the file claimed would fail the reopen the same way it would for a host.

use std::path::Path;

use mindcore_nshm::{
    CreateMindOptions, MindHandle, MindStatusKind, MindcoreClient, OpenClientOptions, ProfileInput,
    RefusalProbe, SpokeRejectCode,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use tempfile::TempDir;

fn options(root: &Path) -> OpenClientOptions {
    OpenClientOptions {
        authority_root: root.display().to_string(),
        tenant: "tenant_one".to_owned(),
        principal_id: "caller_one".to_owned(),
        journal_dir: None,
        adoption_route: None,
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
