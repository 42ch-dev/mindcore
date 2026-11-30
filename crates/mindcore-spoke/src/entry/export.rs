//! The operator's export: one version's exact bytes plus its manifest, written into a
//! directory the operator names.
//!
//! Export is a daemon subcommand, not a wire operation (tenant-authority.md §5): the protocol
//! has no knowledge export operation, and an export over the wire would need an authorization
//! rule the ADR does not ask for. The operator already holds the files, so OS permissions are
//! the authority. The store is opened through [`ReadOnlyStore`], which takes no store lock,
//! runs no recovery and never writes a ref, and nothing here reads an export's output back —
//! the only writers of `document.md` and `manifest.json` are the two calls below, so no source
//! can mistake an export for a store.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mindcore_knowledge::store::{open_contained, ExportedVersion, ReadOnlyStore};
use mindcore_knowledge::{CanonicalCompiler, VERSION};
use mindcore_spi::knowledge::{Compiler, DocumentRef};
use mindcore_sqlite::is_tenant_token;
use serde::Serialize;

use super::authority::REPOSITORY;

/// The two files an export writes into `--out`.
const DOCUMENT_FILE: &str = "document.md";
const MANIFEST_FILE: &str = "manifest.json";

/// The tenants directory under the authority root (tenant-authority.md §1.5). It lives here
/// because export must not open a tenant — [`mindcore_sqlite::TenantAuthorities`] would create the
/// directory and migrate a fresh database — and the path is read-only composed from the root
/// instead. The repository leaf's name is the one the writing side resolves, imported rather than
/// repeated, so a served write and an export cannot disagree about which leaf they read.
const TENANTS: &str = "tenants";

/// Export `collection/entry_id` at `version` from tenant `tenant` under the authority `root`,
/// writing `document.md` and `manifest.json` into `out`.
///
/// The exported bytes are the blob's exact bytes, the manifest names the version, its commit
/// and every section digest, and a second export over an existing file refuses without
/// overwriting. The refusal set and its answers are §5.3's.
pub fn export(
    root: &Path,
    tenant: &str,
    collection: &str,
    entry_id: &str,
    version: u64,
    out: &Path,
) -> Result<(), String> {
    let document = DocumentRef {
        collection: collection.to_owned(),
        entry_id: entry_id.to_owned(),
    };
    let store = open_tenant(root, tenant)?;
    let exported = store
        .version(&document, version)
        .map_err(|error| format!("{}: {error}", store.path().display()))?
        .ok_or_else(|| format!("document {collection}/{entry_id} has no version {version}"))?;
    let manifest = Manifest::of(&document, &exported);
    let mut manifest_bytes =
        serde_json::to_vec_pretty(&manifest).map_err(|error| format!("manifest.json: {error}"))?;
    manifest_bytes.push(b'\n');

    // Both targets are refused before anything is written; the check is the cheap pre-filter,
    // and the publish's hard link below is the no-overwrite guarantee.
    let document_path = out.join(DOCUMENT_FILE);
    let manifest_path = out.join(MANIFEST_FILE);
    for path in [&document_path, &manifest_path] {
        if path.symlink_metadata().is_ok() {
            return Err(format!("{} already exists", path.display()));
        }
    }
    if let Err(error) = std::fs::create_dir_all(out) {
        return Err(format!(
            "--out {} could not be created: {error}",
            out.display()
        ));
    }

    let document_temp = create_temporary(out, DOCUMENT_FILE)?;
    let manifest_temp = match create_temporary(out, MANIFEST_FILE) {
        Ok(path) => path,
        Err(error) => {
            // The document temporary this call already created is unlinked with the rest.
            let _ = std::fs::remove_file(&document_temp);
            return Err(error);
        }
    };
    let mut published = Vec::new();
    let result = write_and_link(
        &[
            (document_temp.as_path(), exported.bytes.as_slice()),
            (manifest_temp.as_path(), manifest_bytes.as_slice()),
        ],
        [document_path.as_path(), manifest_path.as_path()],
        &mut published,
    );
    // Every temporary is unlinked on every exit path, and on a failed publish the targets
    // linked so far are undone, so no exit leaves half output behind.
    for temp in [&document_temp, &manifest_temp] {
        let _ = std::fs::remove_file(temp);
    }
    if let Err(error) = result {
        for target in &published {
            let _ = std::fs::remove_file(target);
        }
        return Err(error);
    }
    Ok(())
}

/// The temporaries' suffix beside their targets.
const TEMP_SUFFIX: &str = ".export-tmp";

/// The next export's identity in its temporaries' names.
static EXPORT_ORDINAL: AtomicU64 = AtomicU64::new(0);

/// The largest number of ordinals one temporary creation tries, the attempt mint's bound: each
/// try is an exclusive create, so a name already held is skipped, never truncated.
const MAX_ORDINAL_TRIES: u64 = 8;

/// Create one export temporary with an exclusive create, answering the name this call made.
///
/// The name carries the process id and the next ordinal, and `create_new` makes the creation
/// itself the uniqueness proof: a reused pid cannot land on a temporary an interrupted export
/// left behind, because that name's create refuses with `AlreadyExists` and the next ordinal
/// is tried instead. Only the name this call created is answered, so cleanup unlinks exactly
/// what this call made and never a leftover.
fn create_temporary(out: &Path, file: &str) -> Result<PathBuf, String> {
    for _ in 0..MAX_ORDINAL_TRIES {
        let path = out.join(format!(
            "{file}.{}-{}{TEMP_SUFFIX}",
            std::process::id(),
            EXPORT_ORDINAL.fetch_add(1, Ordering::Relaxed),
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
    }
    Err(format!(
        "every temporary name this export tried under {} already exists",
        out.display()
    ))
}

/// Write both temporaries, then link them onto their targets.
///
/// The link, not the preceding check, is the no-overwrite guarantee: `hard_link` fails
/// atomically with `AlreadyExists` when a target appeared, and nothing is ever renamed or
/// truncated over. On failure the caller undoes the targets linked so far (`published`) and
/// unlinks the temporaries; the temporaries are always the caller's to remove, because a
/// published target and its temporary share one inode until it is.
fn write_and_link(
    temporaries: &[(&Path, &[u8]); 2],
    targets: [&Path; 2],
    published: &mut Vec<PathBuf>,
) -> Result<(), String> {
    for (temp, bytes) in temporaries {
        std::fs::write(temp, bytes).map_err(|error| format!("{}: {error}", temp.display()))?;
    }
    for (temp, target) in temporaries.iter().map(|(temp, _)| *temp).zip(targets) {
        if let Err(error) = std::fs::hard_link(temp, target) {
            return Err(match error.kind() {
                std::io::ErrorKind::AlreadyExists => {
                    format!("{} already exists", target.display())
                }
                _ => format!("{}: {error}", target.display()),
            });
        }
        published.push(target.to_path_buf());
    }
    Ok(())
}

/// The tenant's repository, opened read-only.
///
/// A name outside the token grammar never reaches a path: it cannot be a directory under
/// `<root>/tenants`, so both an invalid token and an absent directory answer the same
/// "unknown tenant". The directory is judged on its resolved form: a tenant directory that is
/// itself a link is refused naming the path instead of silently followed. The repository itself is
/// judged by [`open_contained`], the policy the served read shares, so a layout that is served is
/// exported and one that is refused is refused by both — and an export never reads another
/// tenant's store through an alias.
fn open_tenant(root: &Path, tenant: &str) -> Result<ReadOnlyStore, String> {
    if !is_tenant_token(tenant) {
        return Err(format!("unknown tenant {tenant}"));
    }
    // The tenants root is resolved once, like `TenantAuthorities::open` resolves it, so the
    // comparison below is between paths built on the same resolved form.
    let tenants = match std::fs::canonicalize(root.join(TENANTS)) {
        Ok(tenants) => tenants,
        Err(_) => return Err(format!("unknown tenant {tenant}")),
    };
    let directory = tenants.join(tenant);
    let canonical = match std::fs::canonicalize(&directory) {
        Ok(canonical) => canonical,
        Err(_) => return Err(format!("unknown tenant {tenant}")),
    };
    if canonical != directory {
        return Err(format!(
            "{} is a link or resolves outside the tenant root",
            directory.display()
        ));
    }
    // Anything that is not a directory at the tenant path is not a tenant: the kind is judged
    // here, before the repository path is composed, so a plain file answers the spec's
    // "unknown tenant" and not a repository-open error.
    if !canonical.is_dir() {
        return Err(format!("unknown tenant {tenant}"));
    }
    let repository = canonical.join(REPOSITORY);
    match open_contained(&repository, &canonical) {
        Ok(Some(store)) => Ok(store),
        // The containment policy's own absence answer is a leaf that was never created; an export
        // names it as a repository it cannot read rather than inventing one.
        Ok(None) => Err(format!(
            "{} is not usable as a store: no such repository",
            repository.display()
        )),
        Err(error) => Err(format!("{}: {error}", repository.display())),
    }
}

/// The export's manifest: what was exported, how to prove the bytes, and who wrote them.
///
/// `sections` are the compiled sections of the exported bytes, so a reader can prove it holds
/// the bytes the digests name; `attribution` and `dependencies` come from the version commit's
/// `Write-*` trailers, and a version staged without attribution omits both rather than
/// inventing one (§5.2).
#[derive(Serialize)]
struct Manifest<'a> {
    document: ManifestDocument<'a>,
    version: u64,
    commit: &'a str,
    deleted: bool,
    compiler_version: &'a str,
    sections: Vec<ManifestSection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attribution: Option<ManifestAttribution>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dependencies: Vec<ManifestDependency>,
}

#[derive(Serialize)]
struct ManifestDocument<'a> {
    collection: &'a str,
    entry_id: &'a str,
}

#[derive(Serialize)]
struct ManifestSection {
    id: String,
    /// The compiled section's byte range, as the `[start, end]` pair §5.2 shows.
    span: [usize; 2],
    span_digest: String,
    fingerprint: String,
}

#[derive(Serialize)]
struct ManifestAttribution {
    principal: String,
    session: String,
    request_id: String,
    digest: String,
    tool: String,
    compiler: String,
}

#[derive(Serialize)]
struct ManifestDependency {
    collection: String,
    entry_id: String,
    version: u64,
}

impl<'a> Manifest<'a> {
    /// Compile the exported bytes with the current canonical compiler and read the commit's
    /// attribution into the manifest's shape.
    fn of(document: &'a DocumentRef, exported: &'a ExportedVersion) -> Self {
        let compilation = CanonicalCompiler
            .compile(&exported.bytes)
            .expect("the canonical compiler never refuses bytes");
        let attribution = exported
            .attribution
            .as_ref()
            .map(|attribution| ManifestAttribution {
                principal: attribution.principal.clone(),
                session: attribution.session.clone(),
                request_id: attribution.request_id.clone(),
                digest: attribution.digest.clone(),
                tool: attribution.tool.clone(),
                compiler: attribution.compiler.clone(),
            });
        let declared = exported
            .attribution
            .as_ref()
            .map(|attribution| attribution.dependencies.as_slice())
            .unwrap_or(&[]);
        let dependencies = declared
            .iter()
            .map(|dependency| ManifestDependency {
                collection: dependency.collection.clone(),
                entry_id: dependency.entry_id.clone(),
                version: dependency.version,
            })
            .collect();
        Self {
            document: ManifestDocument {
                collection: &document.collection,
                entry_id: &document.entry_id,
            },
            version: exported.version,
            commit: &exported.commit,
            deleted: exported.deleted,
            compiler_version: VERSION,
            sections: compilation
                .sections
                .iter()
                .map(|section| ManifestSection {
                    id: section.id.clone(),
                    span: [section.span.start, section.span.end],
                    span_digest: section.span_digest.clone(),
                    fingerprint: section.fingerprint.clone(),
                })
                .collect(),
            attribution,
            dependencies,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use mindcore_knowledge::store::{Attribution, Dependency, GitDocumentStore};
    use mindcore_spi::knowledge::{DocumentStore, StageRequest};

    use super::*;

    const TENANT: &str = "acme";
    const COLLECTION: &str = "mind_wren";
    const ENTRY: &str = "spec.policy";
    const BODY: &str = "# Policy\n\nKeep the record.\n\n## Retention\n\nSeven days.\n";

    /// One tenant's repository holding `spec.policy` at version 1, published with attribution.
    ///
    /// The store lives at the authority layout's own path, so `export` can be called with the
    /// fixture root exactly as the daemon calls it with `store_path`.
    async fn fixture(root: &Path) -> (PathBuf, String) {
        let repository = root.join(TENANTS).join(TENANT).join(REPOSITORY);
        let store = GitDocumentStore::init(&repository).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = DocumentRef {
            collection: COLLECTION.to_owned(),
            entry_id: ENTRY.to_owned(),
        };
        let attribution = Attribution {
            principal: "p_wren".to_owned(),
            session: "1733020800000000000-4".to_owned(),
            request_id: "6b0f0d1e-4a3c-4f6e-9a52-0d7f2c1b8e44".to_owned(),
            digest: "3f9a1c07d8b2e45f60a1c3d95e7b284f0a6c1d3e9b42f7a8c05d61e2b9f04a37".to_owned(),
            tool: "knowledge-port".to_owned(),
            compiler: VERSION.to_owned(),
            dependencies: vec![Dependency {
                collection: COLLECTION.to_owned(),
                entry_id: "spec.escalation".to_owned(),
                version: 7,
            }],
        };
        let candidate = store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: "spec/policy",
                    bytes: BODY.as_bytes(),
                    expected_base: None,
                    attempt: &attempt,
                },
                &attribution,
            )
            .await
            .expect("stage");
        let commit = candidate.commit.0.clone();
        store.publish(&attempt, &candidate).await.expect("publish");
        (repository, commit)
    }

    /// Export into a fresh directory under `root` and answer the two files' bytes.
    fn run(root: &Path, version: u64, out: &Path) -> Result<(Vec<u8>, serde_json::Value), String> {
        export(root, TENANT, COLLECTION, ENTRY, version, out)?;
        let bytes = std::fs::read(out.join(DOCUMENT_FILE)).expect("document.md");
        let manifest =
            serde_json::from_slice(&std::fs::read(out.join(MANIFEST_FILE)).expect("manifest.json"))
                .expect("manifest json");
        Ok((bytes, manifest))
    }

    #[tokio::test]
    async fn the_exported_bytes_are_the_blob_and_the_manifest_names_the_digests() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (repository, commit) = fixture(dir.path()).await;
        let out = dir.path().join("export");

        let (bytes, manifest) = run(dir.path(), 1, &out).expect("the export");

        assert_eq!(bytes, BODY.as_bytes(), "the blob's exact bytes");
        assert_eq!(manifest["document"]["collection"], COLLECTION);
        assert_eq!(manifest["document"]["entry_id"], ENTRY);
        assert_eq!(manifest["version"], 1);
        assert_eq!(manifest["commit"], commit);
        assert_eq!(manifest["deleted"], false);
        assert_eq!(manifest["compiler_version"], VERSION);
        let compiled = CanonicalCompiler
            .compile(BODY.as_bytes())
            .expect("the canonical compiler never refuses bytes");
        let sections = manifest["sections"].as_array().expect("sections");
        assert_eq!(sections.len(), compiled.sections.len());
        for (exported, section) in sections.iter().zip(&compiled.sections) {
            assert_eq!(exported["id"], section.id);
            assert_eq!(
                exported["span"].as_array().expect("span pair"),
                &vec![
                    serde_json::json!(section.span.start),
                    serde_json::json!(section.span.end)
                ],
            );
            assert_eq!(exported["span_digest"], section.span_digest);
            assert_eq!(exported["fingerprint"], section.fingerprint);
        }
        assert_eq!(manifest["attribution"]["principal"], "p_wren");
        assert_eq!(manifest["attribution"]["session"], "1733020800000000000-4");
        assert_eq!(
            manifest["attribution"]["request_id"],
            "6b0f0d1e-4a3c-4f6e-9a52-0d7f2c1b8e44"
        );
        assert_eq!(manifest["dependencies"][0]["entry_id"], "spec.escalation");
        assert_eq!(manifest["dependencies"][0]["version"], 7);
        assert!(
            repository.is_dir(),
            "the export never created or moved the repository"
        );
    }

    #[tokio::test]
    async fn a_version_without_attribution_omits_the_block() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repository = dir.path().join(TENANTS).join(TENANT).join(REPOSITORY);
        let store = GitDocumentStore::init(&repository).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = DocumentRef {
            collection: COLLECTION.to_owned(),
            entry_id: ENTRY.to_owned(),
        };
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "spec/policy",
                bytes: BODY.as_bytes(),
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");
        store.publish(&attempt, &candidate).await.expect("publish");

        let out = dir.path().join("export");
        let (_, manifest) = run(dir.path(), 1, &out).expect("the export");

        assert!(manifest.get("attribution").is_none(), "{manifest}");
        assert!(manifest.get("dependencies").is_none(), "{manifest}");
    }

    #[tokio::test]
    async fn a_re_export_refuses_without_overwriting() {
        let dir = tempfile::tempdir().expect("temp dir");
        fixture(dir.path()).await;
        let out = dir.path().join("export");
        run(dir.path(), 1, &out).expect("the first export");
        let first = std::fs::read(out.join(DOCUMENT_FILE)).expect("document.md");

        let refused =
            export(dir.path(), TENANT, COLLECTION, ENTRY, 1, &out).expect_err("the second export");

        assert!(refused.contains("already exists"), "{refused}");
        assert!(
            refused.contains(out.join(DOCUMENT_FILE).display().to_string().as_str()),
            "{refused} names the file"
        );
        assert_eq!(
            std::fs::read(out.join(DOCUMENT_FILE)).expect("document.md"),
            first,
            "nothing was overwritten"
        );
    }

    #[tokio::test]
    async fn the_refusals_name_their_object() {
        let dir = tempfile::tempdir().expect("temp dir");
        fixture(dir.path()).await;
        let out = dir.path().join("export");

        let unknown = export(dir.path(), "nobody", COLLECTION, ENTRY, 1, &out)
            .expect_err("an unknown tenant");
        assert_eq!(unknown, "unknown tenant nobody", "{unknown}");

        let missing = run(dir.path(), 9, &out).expect_err("a version outside the chain");
        assert_eq!(
            missing,
            format!("document {COLLECTION}/{ENTRY} has no version 9"),
            "{missing}"
        );

        let plain = dir.path().join("not-a-directory");
        std::fs::write(&plain, b"").expect("a plain file");
        let unwritable = export(dir.path(), TENANT, COLLECTION, ENTRY, 1, &plain)
            .expect_err("an --out that is a file");
        assert!(
            unwritable.contains(&plain.display().to_string()),
            "{unwritable} names the path"
        );
    }

    #[tokio::test]
    async fn a_failed_write_leaves_no_output() {
        let dir = tempfile::tempdir().expect("temp dir");
        fixture(dir.path()).await;
        let out = dir.path().join("export");
        std::fs::create_dir_all(&out).expect("the out directory");
        // An unwritable `--out` fails the first temporary's write, before either target is
        // touched.
        #[cfg(unix)]
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o500))
            .expect("the read-only out directory");

        let refused = export(dir.path(), TENANT, COLLECTION, ENTRY, 1, &out)
            .expect_err("the blocked temporary write");

        assert!(
            refused.contains(DOCUMENT_FILE),
            "{refused} names the temporary"
        );
        assert!(
            !out.join(DOCUMENT_FILE).exists(),
            "no document.md survives the failed write"
        );
        assert!(
            !out.join(MANIFEST_FILE).exists(),
            "no manifest.json survives the failed write"
        );
        assert!(
            std::fs::read_dir(&out).expect("the out directory").count() == 0,
            "no temporary survives either"
        );

        // Restore, so the temp dir can be dropped.
        #[cfg(unix)]
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o700))
            .expect("the restored out directory");
    }

    #[tokio::test]
    async fn a_blocked_target_refuses_before_anything_is_written() {
        let dir = tempfile::tempdir().expect("temp dir");
        fixture(dir.path()).await;
        let out = dir.path().join("export");
        std::fs::create_dir_all(&out).expect("the out directory");
        std::fs::create_dir_all(out.join(MANIFEST_FILE)).expect("the manifest blocker");

        let refused = export(dir.path(), TENANT, COLLECTION, ENTRY, 1, &out)
            .expect_err("the blocked manifest target");

        assert!(refused.contains(MANIFEST_FILE), "{refused} names the file");
        assert!(
            !out.join(DOCUMENT_FILE).exists(),
            "no document.md survives the refused target"
        );
    }

    #[test]
    fn a_failed_link_is_refused_and_its_half_publish_is_undone() {
        let dir = tempfile::tempdir().expect("temp dir");
        let document_temp = dir.path().join("document.export-tmp");
        let manifest_temp = dir.path().join("manifest.export-tmp");
        std::fs::write(&document_temp, b"document bytes").expect("the first temporary");
        std::fs::write(&manifest_temp, b"manifest bytes").expect("the second temporary");
        let document_path = dir.path().join(DOCUMENT_FILE);
        let manifest_path = dir.path().join(MANIFEST_FILE);
        // The second target appeared before the link: `hard_link` refuses it atomically, even
        // though the pre-filter ran before it.
        std::fs::write(&manifest_path, b"a competing export's manifest")
            .expect("the target in the way");

        let mut published = Vec::new();
        let refused = write_and_link(
            &[
                (document_temp.as_path(), b"document bytes".as_slice()),
                (manifest_temp.as_path(), b"manifest bytes".as_slice()),
            ],
            [document_path.as_path(), manifest_path.as_path()],
            &mut published,
        )
        .expect_err("the link that cannot publish");

        assert!(refused.contains("already exists"), "{refused}");
        assert!(
            refused.contains(MANIFEST_FILE),
            "{refused} names the target"
        );
        assert_eq!(
            published,
            vec![document_path.clone()],
            "only the first target was linked"
        );

        // The caller's undo, exactly what `export` runs on any failure.
        for target in &published {
            let _ = std::fs::remove_file(target);
        }
        assert!(!document_path.exists(), "the half publish is undone");
        assert_eq!(
            std::fs::read(&manifest_path).expect("the competitor's manifest"),
            b"a competing export's manifest",
            "the target in the way was never overwritten"
        );
    }

    #[tokio::test]
    async fn a_leftover_temporary_is_untouched_and_the_export_still_succeeds() {
        let dir = tempfile::tempdir().expect("temp dir");
        fixture(dir.path()).await;
        let out = dir.path();
        // A temporary an interrupted export left behind, carrying this process's pid and
        // ordinal zero: the next export must refuse that name and take another ordinal, not
        // truncate it.
        let leftover = out.join(format!(
            "{DOCUMENT_FILE}.{}-0{TEMP_SUFFIX}",
            std::process::id()
        ));
        std::fs::write(&leftover, b"an interrupted export's bytes")
            .expect("the leftover temporary");

        let (bytes, manifest) = run(dir.path(), 1, out).expect("the export");

        assert_eq!(bytes, BODY.as_bytes(), "the export still succeeds");
        assert_eq!(manifest["version"], 1);
        assert_eq!(
            std::fs::read(&leftover).expect("the leftover temporary"),
            b"an interrupted export's bytes",
            "the pre-existing file is untouched"
        );
    }

    #[test]
    fn an_occupied_ordinal_is_skipped_not_truncated() {
        let dir = tempfile::tempdir().expect("temp dir");
        // Whatever ordinal the process is at now, occupy the next few names, the way an
        // interrupted export's leftovers would.
        let next = EXPORT_ORDINAL.load(Ordering::Relaxed);
        let occupied: Vec<PathBuf> = (0..MAX_ORDINAL_TRIES - 1)
            .map(|step| {
                let path = dir.path().join(format!(
                    "{DOCUMENT_FILE}.{}-{}{TEMP_SUFFIX}",
                    std::process::id(),
                    next + step,
                ));
                std::fs::write(&path, b"an interrupted export's bytes").expect("the occupied name");
                path
            })
            .collect();

        let created = create_temporary(dir.path(), DOCUMENT_FILE).expect("the temporary");

        assert!(
            !occupied.contains(&created),
            "the exclusive create refused every occupied name"
        );
        for path in &occupied {
            assert_eq!(
                std::fs::read(path).expect("the occupied name"),
                b"an interrupted export's bytes",
                "{} was never truncated",
                path.display()
            );
        }
    }

    #[tokio::test]
    async fn a_plain_file_at_the_tenant_path_is_an_unknown_tenant() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(dir.path().join(TENANTS)).expect("the tenants root");
        std::fs::write(dir.path().join(TENANTS).join("plain"), b"not a tenant")
            .expect("the plain file");

        let refused = export(
            dir.path(),
            "plain",
            COLLECTION,
            ENTRY,
            1,
            &dir.path().join("export"),
        )
        .expect_err("a plain file at the tenant path");

        assert_eq!(
            refused, "unknown tenant plain",
            "the tenant path's kind is judged before the repository path is composed"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_repository_link_out_of_the_tenant_is_refused_not_followed() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("temp dir");
        fixture(dir.path()).await;
        let out = dir.path().join("export");

        // Tenant `ally`'s repository is a link to `acme`'s store. It is refused by its type: a
        // repository leaf is never followed, which is the rule that also keeps a re-pointed leaf
        // from moving one reader to a store the other never opened (QC1-R2-02).
        let ally = dir.path().join(TENANTS).join("ally");
        std::fs::create_dir_all(&ally).expect("the aliased tenant directory");
        symlink(
            dir.path().join(TENANTS).join(TENANT).join(REPOSITORY),
            ally.join(REPOSITORY),
        )
        .expect("the repository link");
        let refused = export(dir.path(), "ally", COLLECTION, ENTRY, 1, &out)
            .expect_err("the cross-tenant repository link");
        assert!(
            refused.contains("ally/knowledge.git") && refused.contains("is a link"),
            "{refused} names the path and the rule"
        );

        // The same alias one level up: a tenant directory that is itself a link.
        std::fs::create_dir_all(dir.path().join(TENANTS).join("echo"))
            .expect("the tenant directory link's target");
        symlink(
            dir.path().join(TENANTS).join(TENANT),
            dir.path().join(TENANTS).join("alias"),
        )
        .expect("the tenant directory link");
        let refused = export(dir.path(), "alias", COLLECTION, ENTRY, 1, &out)
            .expect_err("the linked tenant directory");
        assert!(
            refused.contains("alias is a link"),
            "{refused} names the link"
        );

        // The real tenant still exports: nothing was followed.
        let (_, manifest) = run(dir.path(), 1, &out).expect("the real tenant's export");
        assert_eq!(manifest["version"], 1);
    }

    /// A repository leaf is never a link — the one lifecycle that keeps a running server and an
    /// export on one repository (QC1-R2-02). A contained link would otherwise let export resolve a
    /// different repository from the one the writing side opened at startup, and re-pointing the
    /// link under a bound socket would silently split the two. So export refuses a linked leaf by
    /// its type, naming the leaf, rather than reading a store the daemon never opened.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_repository_link_is_refused_by_its_type() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("temp dir");
        let tenant = dir.path().join(TENANTS).join(TENANT);
        std::fs::create_dir_all(&tenant).expect("the tenant directory");
        let store = GitDocumentStore::init(tenant.join("store")).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = DocumentRef {
            collection: COLLECTION.to_owned(),
            entry_id: ENTRY.to_owned(),
        };
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "spec/policy",
                bytes: BODY.as_bytes(),
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");
        store.publish(&attempt, &candidate).await.expect("publish");
        symlink("store", tenant.join(REPOSITORY)).expect("the contained repository link");

        let out = dir.path().join("export");
        let refused = run(dir.path(), 1, &out).expect_err("the linked repository leaf");

        assert!(
            refused.contains("knowledge.git") && refused.contains("is a link"),
            "{refused} names the leaf and the rule"
        );
        assert!(
            !out.join(DOCUMENT_FILE).exists(),
            "a refused export writes nothing"
        );
    }

    /// A dangling link is refused rather than answered as an unknown tenant or an absent
    /// repository: the leaf exists as configuration, and its target decides nothing about absence.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dangling_repository_link_is_refused() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("temp dir");
        let tenant = dir.path().join(TENANTS).join(TENANT);
        std::fs::create_dir_all(&tenant).expect("the tenant directory");
        symlink("nowhere", tenant.join(REPOSITORY)).expect("the dangling repository link");

        let refused = export(
            dir.path(),
            TENANT,
            COLLECTION,
            ENTRY,
            1,
            &dir.path().join("export"),
        )
        .expect_err("the dangling repository link");

        assert!(
            refused.contains("knowledge.git"),
            "{refused} names the repository path"
        );
        assert!(
            !refused.contains("unknown tenant"),
            "{refused} is not the absent-tenant answer"
        );
    }
}
