//! The dependency boundary an ordinary host inherits: linking `mindcore-runtime` must link no
//! transport, and only the host that activates `serving` may reach the Connect surface.
//!
//! This crate is the default host — it declares `mindcore-runtime` with no features — so the
//! resolved closure printed here is what a real consumer links. Cargo resolves each `-p`
//! selection as its own root, which is why these trees are not feature-unified with the daemon's
//! build.
//!
//! Verification on a cold cache is two steps: `cargo fetch --locked` prepares the lockfile's
//! archives, including the optional serving packages the frozen positive probe resolves, then the
//! focused suite runs offline. The default build alone does not fetch them.
//!
//! ```text
//! cargo fetch --locked
//! cargo test --locked -p mindcore-consumer-tests --test consumer_mvp --test serving_feature
//! ```

use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

/// Q04-AC1's three trees: the runtime, the spoke adapter, and this consumer's whole closure. The
/// consumer's edges are `normal,dev` because every dependency it has is a dev-dependency.
const DEFAULT_TREES: [(&str, &str); 3] = [
    ("mindcore-runtime", "normal"),
    ("mindcore-spoke", "normal"),
    ("mindcore-consumer-tests", "normal,dev"),
];

/// The crates that only the opt-in feature may pull in.
const TRANSPORT: [&str; 2] = ["spoke-connect", "libp2p"];

fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

fn tree(package: &str, edges: &str, features: &[&str]) -> String {
    let mut command = Command::new(cargo());
    // `--frozen` is `--locked --offline`: this assertion must never reach the network.
    command
        .args(["tree", "--frozen", "-p", package, "-e", edges])
        .current_dir(env!("CARGO_MANIFEST_DIR"));
    if !features.is_empty() {
        command.arg("--features").args(features);
    }
    let output = command.output().expect("cargo tree runs");
    assert!(
        output.status.success(),
        "cargo tree -p {package} failed (prepare the cache with `cargo fetch --locked` first): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("the tree is UTF-8")
}

/// The workspace as Cargo resolved it. The manifest is read as structure, never as source text:
/// a substring matches a comment just as well as a dependency, and an equivalent layout can move
/// it without changing what the graph enables.
fn metadata() -> Value {
    let output = Command::new(cargo())
        .args(["metadata", "--frozen", "--no-deps", "--format-version", "1"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo metadata runs");
    assert!(
        output.status.success(),
        "cargo metadata failed (prepare the cache with `cargo fetch --locked` first): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("cargo metadata is JSON")
}

#[test]
fn the_default_closure_links_no_transport() {
    for (package, edges) in DEFAULT_TREES {
        let tree = tree(package, edges, &[]);
        for transport in TRANSPORT {
            assert!(
                !tree.contains(transport),
                "{package} links {transport} without the serving feature:\n{tree}"
            );
        }
    }
}

/// The Native Shell module a host links into an app: persistence only. Its default closure must
/// reach the runtime with the reasoner-driven leg off and no transport in sight.
#[test]
fn the_nshm_default_closure_links_no_transport() {
    let tree = tree("mindcore-nshm", "normal", &[]);
    assert!(
        tree.lines().any(|line| line.contains("mindcore-runtime")),
        "mindcore-nshm no longer links the runtime:\n{tree}"
    );
    for transport in TRANSPORT {
        assert!(
            !tree.contains(transport),
            "mindcore-nshm links {transport} by default:\n{tree}"
        );
    }
}

/// Cargo unifies features, so only the expanded tree proves no `deliberation` feature is active in
/// the module's default graph: a transitive crate switching a default back on is invisible to any
/// one manifest's own text.
#[test]
fn the_nshm_default_graph_keeps_deliberation_off() {
    let tree = tree("mindcore-nshm", "normal,features", &[]);
    assert!(
        !tree.contains("deliberation"),
        "mindcore-nshm's default graph enables deliberation:\n{tree}"
    );
}

/// The module's own manifest as resolved structure: no Native Shell metadata section, no direct
/// lower-crate or transport dependency, and no default feature that turns the reasoner leg on.
#[test]
fn the_nshm_manifest_stays_persistence_only() {
    let metadata = metadata();
    let packages = metadata["packages"]
        .as_array()
        .expect("cargo metadata lists packages");
    let nshm = packages
        .iter()
        .find(|package| package["name"] == "mindcore-nshm")
        .expect("mindcore-nshm is a workspace member");
    assert!(
        nshm["metadata"].get("nsh").is_none(),
        "mindcore-nshm declares Native Shell package metadata: {}",
        nshm["metadata"]
    );
    for dependency in nshm["dependencies"]
        .as_array()
        .expect("the dependencies are a list")
    {
        if !dependency["kind"].is_null() {
            continue;
        }
        let name = dependency["name"].as_str().unwrap_or_default();
        assert!(
            ![
                "mindcore-spi",
                "mindcore-spoke",
                "mindcore-sqlite",
                "spoke-connect",
                "libp2p"
            ]
            .contains(&name),
            "mindcore-nshm depends directly on `{name}`"
        );
    }
    assert_eq!(
        nshm["features"]["default"],
        json!([]),
        "mindcore-nshm's default feature set is no longer empty"
    );
    assert!(
        nshm["features"].get("serving").is_none(),
        "mindcore-nshm declares a serving feature"
    );
    // Reserved for the provider-backed layer (Q09): the one leg it opts into is the runtime's.
    assert_eq!(
        nshm["features"]["deliberation"],
        json!(["mindcore-runtime/deliberation"]),
        "mindcore-nshm's reserved deliberation feature no longer opts into the runtime's"
    );
}

/// The fixture's machine-readable dependency policy: one path dependency on the nshm under test,
/// and a lock that pins that package to the `mindcore` module. What the sources may *import* is
/// proven by the fixture's own `nsh check && nsh test` lane — the TypeScript compiler and the real
/// resolver — never by a second grammar in this test.
#[test]
fn the_native_shell_fixture_declares_only_the_module() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/native-shell-consumer");
    let config = std::fs::read_to_string(fixture.join("nsh.json")).expect("nsh.json is committed");
    let config: Value = serde_json::from_str(&config).expect("nsh.json is JSON");
    let dependencies = config["dependencies"]
        .as_object()
        .expect("nsh.json declares dependencies");
    assert_eq!(
        dependencies.len(),
        1,
        "the fixture declares one package dependency: {config}"
    );
    let nshm = dependencies["mindcore-nshm"]
        .as_object()
        .expect("nsh.json declares mindcore-nshm");
    assert!(
        nshm.keys().all(|key| key == "path" || key == "version"),
        "mindcore-nshm is a path dependency and nothing else: {config}"
    );
    assert_eq!(nshm["path"], "../../crates/mindcore-nshm");

    let lock = std::fs::read_to_string(fixture.join("nsh.lock")).expect("nsh.lock is committed");
    let lock: Value = serde_json::from_str(&lock).expect("nsh.lock is JSON");
    let packages = lock["packages"]
        .as_array()
        .expect("nsh.lock lists packages");
    assert_eq!(packages.len(), 1, "nsh.lock pins one package: {lock}");
    assert_eq!(packages[0]["name"], "mindcore-nshm");
    assert_eq!(packages[0]["module"], "mindcore");
}

/// The fixture's authored set: every TS/TSX source under it, and no declaration the toolchain did
/// not generate. A hand-written `.d.ts` would shadow the generated one, so it stays this guard's
/// business; imports are the compiler's.
#[test]
fn the_fixture_authors_no_declarations() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/native-shell-consumer");
    let scan = scan_fixture(&fixture);
    assert!(
        scan.declarations.is_empty(),
        "the fixture carries hand-written declarations: {:?}",
        scan.declarations
    );
    assert!(
        scan.sources >= 2,
        "the fixture keeps its entry and its suite"
    );
}

/// The scan's own coverage: authored sources nest under subdirectories, a declaration there is a
/// finding, and the toolchain's generated output under `.nsh` is not.
#[test]
fn the_fixture_scan_reads_nested_sources_and_refuses_declarations() {
    let root = tempfile::tempdir().expect("a temporary fixture root");
    let nested = root.path().join("src/deep");
    std::fs::create_dir_all(&nested).expect("a nested source directory");
    std::fs::write(nested.join("App.tsx"), "export {};\n").expect("a nested source");
    std::fs::write(root.path().join("src/types.d.ts"), "export {};\n").expect("a declaration");
    let generated = root.path().join(".nsh/types");
    std::fs::create_dir_all(&generated).expect("generated output");
    std::fs::write(generated.join("mindcore.d.ts"), "export {};\n")
        .expect("a generated declaration");

    let scan = scan_fixture(root.path());
    assert_eq!(scan.sources, 1, "the nested source is read");
    assert_eq!(scan.declarations.len(), 1, "{:?}", scan.declarations);
    assert!(
        scan.declarations[0].ends_with("types.d.ts"),
        "{:?}",
        scan.declarations
    );
}

/// The other half of the boundary: the absence above is the feature's doing, not a surface that
/// stopped existing. Activation is what puts the transport back in the same tree, and it carries
/// the deliberation leg the served dispatch runs.
#[test]
fn the_serving_feature_is_what_links_the_transport() {
    let serving = tree("mindcore-runtime", "normal", &["serving"]);
    for transport in TRANSPORT {
        assert!(
            serving.contains(transport),
            "the serving feature does not link {transport}:\n{serving}"
        );
    }
}

/// The served dispatch registers and runs the deliberation route, so the pre-Q05 host
/// configuration — `default-features = false, features = ["serving"]` — must still reach that
/// route's items: `serving` carries `deliberation`. Read from the resolved manifest structure, so
/// a comment or an equivalent layout cannot satisfy it.
#[test]
fn the_serving_feature_carries_the_leg_it_dispatches() {
    let metadata = metadata();
    let runtime = metadata["packages"]
        .as_array()
        .expect("cargo metadata lists packages")
        .iter()
        .find(|package| package["name"] == "mindcore-runtime")
        .expect("mindcore-runtime is a workspace member");
    assert!(
        runtime["features"]["serving"]
            .as_array()
            .is_some_and(|serving| serving.iter().any(|feature| feature == "deliberation")),
        "serving no longer implies deliberation: {}",
        runtime["features"]["serving"]
    );
}

/// Additive features: a dependency's default features must never leave another crate's trait impl
/// incomplete. `mindcore-spoke` without its own deliberation, against a `mindcore-spi` that has it
/// on, is the resolution a host gets from `mindcore-runtime` with defaults off and `mindcore-spi`
/// with defaults on.
#[test]
fn the_mixed_feature_graph_compiles() {
    let output = Command::new(cargo())
        .args([
            "check",
            "--frozen",
            "-p",
            "mindcore-spoke",
            "--no-default-features",
            "--features",
            "mindcore-spi/deliberation",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo check runs");
    assert!(
        output.status.success(),
        "the mixed feature graph no longer compiles (prepare the cache with `cargo fetch --locked` first): {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// What one fixture scan found: how many authored sources it read, and every authored declaration
/// (`*.d.ts`) the toolchain did not generate.
struct FixtureScan {
    sources: usize,
    declarations: Vec<String>,
}

/// Read every authored source under `root`. `tsconfig.json` includes `**/*.ts`/`**/*.tsx`, so the
/// walk does too; generated output (`.nsh`, `node_modules`, hidden directories) is not authored,
/// and a declaration the toolchain writes there is not a hand-written one.
fn scan_fixture(root: &Path) -> FixtureScan {
    let mut scan = FixtureScan {
        sources: 0,
        declarations: Vec::new(),
    };
    scan_dir(root, &mut scan);
    scan
}

fn scan_dir(directory: &Path, scan: &mut FixtureScan) {
    for entry in std::fs::read_dir(directory).expect("a fixture directory reads") {
        let path = entry.expect("a fixture entry").path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if path.is_dir() {
            if !name.starts_with('.') && name != "node_modules" {
                scan_dir(&path, scan);
            }
            continue;
        }
        if name.ends_with(".d.ts") {
            scan.declarations.push(path.display().to_string());
            continue;
        }
        if name.ends_with(".ts") || name.ends_with(".tsx") {
            scan.sources += 1;
        }
    }
}
