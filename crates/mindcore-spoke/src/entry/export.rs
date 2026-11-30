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

use std::path::Path;

use mindcore_knowledge::store::{ExportedVersion, ReadOnlyStore};
use mindcore_knowledge::{CanonicalCompiler, VERSION};
use mindcore_spi::knowledge::{Compiler, DocumentRef};
use mindcore_sqlite::is_tenant_token;
use serde::Serialize;

/// The two files an export writes into `--out`.
const DOCUMENT_FILE: &str = "document.md";
const MANIFEST_FILE: &str = "manifest.json";

/// The authority layout's two names (tenant-authority.md §1.5). They live here because export
/// must not open a tenant — [`mindcore_sqlite::TenantAuthorities`] would create the directory
/// and migrate a fresh database — and the path is read-only composed from the root instead.
const TENANTS: &str = "tenants";
const REPOSITORY: &str = "knowledge.git";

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

    // Both targets are refused before anything is written, so a refused export leaves no half
    // output.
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

    // Both bytes land in temporaries beside their targets first, so a failed manifest write
    // cannot leave a live `document.md` behind: the renames run only after both writes
    // succeeded, and the failure path removes every temporary and every target this call
    // renamed. The targets are re-checked immediately before the renames, so a target that
    // appeared meanwhile is still refused rather than renamed over.
    let document_temp = out.join(format!("{DOCUMENT_FILE}{TEMP_SUFFIX}"));
    let manifest_temp = out.join(format!("{MANIFEST_FILE}{TEMP_SUFFIX}"));
    write_temp(&document_temp, &exported.bytes)?;
    if let Err(error) = write_temp(&manifest_temp, &manifest_bytes) {
        let _ = std::fs::remove_file(&document_temp);
        return Err(error);
    }
    for path in [&document_path, &manifest_path] {
        if path.symlink_metadata().is_ok() {
            let _ = std::fs::remove_file(&document_temp);
            let _ = std::fs::remove_file(&manifest_temp);
            return Err(format!("{} already exists", path.display()));
        }
    }
    rename_both([
        (&document_temp, &document_path),
        (&manifest_temp, &manifest_path),
    ])
}

/// The temporaries' suffix beside their targets. Only the targets carry the no-overwrite
/// guarantee: a temporary a crashed export left behind is replaced, never refused.
const TEMP_SUFFIX: &str = ".export-tmp";

/// Write `bytes` to a temporary beside the targets.
fn write_temp(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|error| format!("{}: {error}", path.display()))
}

/// Rename both temporaries onto their targets, or undo the renames already done.
///
/// Only this call's own renames are undone: a target that appeared under a racing export is
/// never this call's to remove.
fn rename_both(renames: [(&Path, &Path); 2]) -> Result<(), String> {
    let mut done = Vec::new();
    for (temp, target) in renames {
        if let Err(error) = std::fs::rename(temp, target) {
            for path in done {
                let _ = std::fs::remove_file(path);
            }
            let _ = std::fs::remove_file(temp);
            return Err(format!("{}: {error}", target.display()));
        }
        done.push(target);
    }
    Ok(())
}

/// The tenant's repository, opened read-only.
///
/// A name outside the token grammar never reaches a path: it cannot be a directory under
/// `<root>/tenants`, so both an invalid token and an absent directory answer the same
/// "unknown tenant". The directory is judged on its resolved form, the way the serving open
/// is: a tenant directory that is itself a link, or a repository that is a link or not a
/// directory, is refused naming the path instead of silently followed — an export must not
/// read another tenant's store through an alias the daemon itself refuses.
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
    let repository = canonical.join(REPOSITORY);
    match std::fs::symlink_metadata(&repository) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "{} is a link, which an export never follows",
            repository.display()
        )),
        Ok(metadata) if !metadata.is_dir() => {
            Err(format!("{} is not a directory", repository.display()))
        }
        _ => ReadOnlyStore::open_read_only(&repository)
            .map_err(|error| format!("{}: {error}", repository.display())),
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
    async fn a_failed_manifest_write_leaves_no_document() {
        let dir = tempfile::tempdir().expect("temp dir");
        fixture(dir.path()).await;
        let out = dir.path().join("export");
        std::fs::create_dir_all(&out).expect("the out directory");
        // The manifest temporary cannot be created, which fails the manifest write after the
        // document temporary has already landed.
        let blocker = out.join(format!("{MANIFEST_FILE}{TEMP_SUFFIX}"));
        std::fs::create_dir_all(&blocker).expect("the manifest temporary's blocker");

        let refused = export(dir.path(), TENANT, COLLECTION, ENTRY, 1, &out)
            .expect_err("the blocked manifest write");

        assert!(refused.contains(MANIFEST_FILE), "{refused} names the file");
        assert!(
            !out.join(DOCUMENT_FILE).exists(),
            "no document.md survives the failed manifest write"
        );
        assert!(
            !out.join(format!("{DOCUMENT_FILE}{TEMP_SUFFIX}")).exists(),
            "the document temporary was removed with it"
        );

        // A directory at the target itself is refused before anything is written.
        std::fs::create_dir_all(out.join(MANIFEST_FILE)).expect("the manifest blocker");
        let refused = export(dir.path(), TENANT, COLLECTION, ENTRY, 1, &out)
            .expect_err("the blocked manifest target");
        assert!(refused.contains(MANIFEST_FILE), "{refused} names the file");
        assert!(
            !out.join(DOCUMENT_FILE).exists(),
            "no document.md survives the refused target"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_linked_repository_is_refused_not_followed() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("temp dir");
        fixture(dir.path()).await;
        let out = dir.path().join("export");

        // Tenant `ally`'s repository is a link to `acme`'s store: an alias the serving open
        // refuses, so the export refuses it too instead of reading through it.
        let ally = dir.path().join(TENANTS).join("ally");
        std::fs::create_dir_all(&ally).expect("the aliased tenant directory");
        symlink(
            dir.path().join(TENANTS).join(TENANT).join(REPOSITORY),
            ally.join(REPOSITORY),
        )
        .expect("the repository link");
        let refused = export(dir.path(), "ally", COLLECTION, ENTRY, 1, &out)
            .expect_err("the linked repository");
        assert!(
            refused.contains("ally/knowledge.git is a link"),
            "{refused} names the path"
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
}
