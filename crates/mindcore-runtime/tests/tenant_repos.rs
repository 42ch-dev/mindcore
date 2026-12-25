//! The per-tenant document store cache: one handle per tenant for the process's life, opened with
//! recovery, and never shared across tenants.
//!
//! The repository lives beside the tenant's authority database, so these proofs assert the layout
//! as well as the cache: two tenants' stores name different repositories, and a store opened for
//! one tenant holds no ref the other wrote.

use std::sync::Arc;

use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_sqlite::{TenantAuthorities, TenantDb};
use spoke_operations::SpokeResult;
use tempfile::TempDir;

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

async fn authorities(temp: &TempDir) -> Arc<TenantAuthorities> {
    Arc::new(expect_ok(
        TenantAuthorities::open(temp.path().join("root")).await,
        "authority root",
    ))
}

async fn db(authorities: &TenantAuthorities, tenant: &str) -> Arc<TenantDb> {
    expect_ok(authorities.for_tenant(tenant).await, tenant)
}

#[tokio::test]
async fn opening_one_tenant_twice_yields_one_store_handle() {
    let temp = TempDir::new().expect("temporary root");
    let authorities = authorities(&temp).await;
    let repos = TenantRepos::new(Arc::clone(&authorities));

    let first = expect_ok(repos.for_tenant("acme").await, "first open");
    let second = expect_ok(repos.for_tenant("acme").await, "second open");
    assert!(
        Arc::ptr_eq(&first, &second),
        "the second open answers the cached store, so recovery ran once"
    );

    let (left, right) = tokio::join!(repos.for_tenant("globex"), repos.for_tenant("globex"));
    let left = expect_ok(left, "concurrent open left");
    let right = expect_ok(right, "concurrent open right");
    assert!(
        Arc::ptr_eq(&left, &right),
        "two concurrent opens build one store, so two recoveries never race"
    );
}

#[tokio::test]
async fn each_tenant_gets_its_own_repository_beside_its_authority() {
    let temp = TempDir::new().expect("temporary root");
    let authorities = authorities(&temp).await;
    let repos = TenantRepos::new(Arc::clone(&authorities));

    let acme = db(&authorities, "acme").await;
    let globex = db(&authorities, "globex").await;
    expect_ok(repos.for_tenant("acme").await, "open acme's store");
    expect_ok(repos.for_tenant("globex").await, "open globex's store");

    let root = std::fs::canonicalize(temp.path().join("root").join("tenants"))
        .expect("the tenant root exists");
    assert_eq!(
        acme.repo_path,
        root.join("acme").join("knowledge.git"),
        "the repository sits beside the authority database"
    );
    assert_eq!(
        globex.repo_path,
        root.join("globex").join("knowledge.git"),
        "no two tenants share a repository"
    );
    assert!(
        acme.repo_path.join("HEAD").is_file() && globex.repo_path.join("HEAD").is_file(),
        "each open created its bare repository"
    );
    assert!(
        root.join("acme").join("authority.sqlite3").is_file(),
        "the authority database sits in the tenant directory"
    );
}

#[tokio::test]
async fn opening_one_tenant_creates_only_that_tenants_repository() {
    let temp = TempDir::new().expect("temporary root");
    let authorities = authorities(&temp).await;
    let repos = TenantRepos::new(Arc::clone(&authorities));
    let acme = db(&authorities, "acme").await;
    let globex = db(&authorities, "globex").await;

    expect_ok(repos.for_tenant("acme").await, "open acme's store");
    assert!(
        acme.repo_path.join("HEAD").is_file(),
        "acme's repository exists"
    );
    assert!(
        !globex.repo_path.join("HEAD").exists(),
        "a store opened for one tenant never creates another tenant's repository"
    );
}

#[tokio::test]
async fn open_all_warms_every_tenant_directory_on_disk() {
    let temp = TempDir::new().expect("temporary root");
    let authorities = authorities(&temp).await;
    let repos = TenantRepos::new(Arc::clone(&authorities));
    let tenants = temp.path().join("root").join("tenants");
    std::fs::create_dir_all(tenants.join("acme")).expect("acme's directory");
    std::fs::create_dir_all(tenants.join("globex")).expect("globex's directory");
    std::fs::write(tenants.join("not-a-tenant"), b"a file is not a tenant")
        .expect("a plain file beside the tenant directories");

    let warmed = expect_ok(repos.open_all().await, "warm every tenant");
    assert_eq!(
        warmed,
        vec!["acme".to_string(), "globex".to_string()],
        "every directory under tenants/ is opened, in path order — a plain file is not a tenant"
    );
    for tenant in ["acme", "globex"] {
        assert!(
            tenants
                .join(tenant)
                .join("knowledge.git")
                .join("HEAD")
                .is_file(),
            "{tenant}'s repository is created by the warm"
        );
        assert!(
            tenants.join(tenant).join("authority.sqlite3").is_file(),
            "{tenant}'s authority database is migrated by the warm"
        );
    }
}

#[tokio::test]
async fn an_invalid_tenant_never_reaches_the_repository_cache() {
    let temp = TempDir::new().expect("temporary root");
    let authorities = authorities(&temp).await;
    let repos = TenantRepos::new(Arc::clone(&authorities));

    match repos.for_tenant("../escape").await {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                spoke_operations::SpokeRejectCode::InternalError
            );
        }
        SpokeResult::Ok(_) => panic!("a name that leaves the root must be refused"),
    }
    assert!(
        !temp.path().join("root").join("escape").exists(),
        "no directory outside the tenant root is created"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_opened_repository_registers_its_identity_for_other_tenants() {
    let temp = TempDir::new().expect("temporary root");
    let authorities = authorities(&temp).await;
    let repos = TenantRepos::new(Arc::clone(&authorities));

    // The repository did not exist before this open, so its identity can only be taken after the
    // init created it — and it must be taken then, or a later tenant naming the same directory
    // would be admitted by a registry that never learned about it.
    let acme = db(&authorities, "acme").await;
    expect_ok(repos.for_tenant("acme").await, "open acme's store");
    assert!(
        acme.repo_path.join("HEAD").is_file(),
        "the open created the repository"
    );

    match authorities.claim_leaf("initech", &acme.repo_path) {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                spoke_operations::SpokeRejectCode::InternalError
            );
            assert!(
                reject.message.contains("acme"),
                "the refusal names the holder: {}",
                reject.message
            );
        }
        SpokeResult::Ok(_) => panic!("an opened repository's identity must be held by its tenant"),
    };
}

#[cfg(unix)]
#[tokio::test]
async fn a_repository_identity_held_elsewhere_refuses_the_store_open() {
    let temp = TempDir::new().expect("temporary root");
    let authorities = authorities(&temp).await;
    let repos = TenantRepos::new(Arc::clone(&authorities));

    // The registry is process-wide, so a repository already held under another tenant is refused
    // when this tenant's open consults it — the same answer a hard link would get, without needing
    // a filesystem that can link a directory.
    let acme = db(&authorities, "acme").await;
    std::fs::create_dir_all(&acme.repo_path).expect("the repository directory");
    // The guard holds the claim: dropping it would release the identity before the open consults
    // the registry.
    let _held = expect_ok(
        authorities.claim_leaf("initech", &acme.repo_path),
        "hold it elsewhere",
    );

    match repos.for_tenant("acme").await {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                spoke_operations::SpokeRejectCode::InternalError
            );
            assert!(
                reject.message.contains("initech"),
                "the refusal names the holder: {}",
                reject.message
            );
        }
        SpokeResult::Ok(_) => panic!("the repository open must consult the identity registry"),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_aliased_repository_is_refused_before_it_opens() {
    let temp = TempDir::new().expect("temporary root");
    let authorities = authorities(&temp).await;
    let repos = TenantRepos::new(Arc::clone(&authorities));
    let acme = db(&authorities, "acme").await;
    expect_ok(repos.for_tenant("acme").await, "open acme's store");

    // The second tenant's authority is cached first, then its repository leaf is swapped for a
    // link at acme's: the directory guard already ran, so only the check at this open boundary
    // can stop the store from opening (and recovering) another tenant's refs under its own name.
    let initech = db(&authorities, "initech").await;
    std::os::unix::fs::symlink(&acme.repo_path, &initech.repo_path)
        .expect("link the repository at another tenant's");

    match repos.for_tenant("initech").await {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                spoke_operations::SpokeRejectCode::InternalError
            )
        }
        SpokeResult::Ok(_) => {
            panic!("a repository leaf that aliases another tenant's must be refused")
        }
    }
}
