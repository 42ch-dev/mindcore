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

use std::process::Command;

/// Q04-AC1's three trees: the runtime, the spoke adapter, and this consumer's whole closure. The
/// consumer's edges are `normal,dev` because every dependency it has is a dev-dependency.
const DEFAULT_TREES: [(&str, &str); 3] = [
    ("mindcore-runtime", "normal"),
    ("mindcore-spoke", "normal"),
    ("mindcore-consumer-tests", "normal,dev"),
];

/// The crates that only the opt-in feature may pull in.
const TRANSPORT: [&str; 2] = ["spoke-connect", "libp2p"];

fn tree(package: &str, edges: &str, features: &[&str]) -> String {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let mut command = Command::new(cargo);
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

/// What the tree above cannot show: the manifest's own default set, its optional deliberation
/// feature, and the absence of the Native Shell metadata section Q05 forbids.
#[test]
fn the_nshm_manifest_stays_persistence_only() {
    let manifest = include_str!("../../../crates/mindcore-nshm/Cargo.toml");
    for expected in [
        "default = []",
        "deliberation = [\"mindcore-runtime/deliberation\"]",
        "default-features = false",
    ] {
        assert!(
            manifest.contains(expected),
            "crates/mindcore-nshm/Cargo.toml lost `{expected}`:\n{manifest}"
        );
    }
    for forbidden in [
        "package.metadata",
        "serving",
        "spoke-connect",
        "libp2p",
        "mindcore-sqlite",
        "mindcore-spoke",
        "mindcore-spi",
    ] {
        assert!(
            !manifest.contains(forbidden),
            "crates/mindcore-nshm/Cargo.toml names `{forbidden}`:\n{manifest}"
        );
    }
}

/// The fixture is a consumer: it imports the one specifier the generated declarations publish, and
/// it carries no direct internal-crate path and no hand-written `.d.ts` to compile against.
#[test]
fn the_native_shell_fixture_imports_only_the_module() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/native-shell-consumer");
    let config = std::fs::read_to_string(fixture.join("nsh.json")).expect("nsh.json is committed");
    let config: serde_json::Value = serde_json::from_str(&config).expect("nsh.json is JSON");
    assert_eq!(
        config["dependencies"]["mindcore-nshm"]["path"],
        "../../crates/mindcore-nshm"
    );
    let lock = std::fs::read_to_string(fixture.join("nsh.lock")).expect("nsh.lock is committed");
    let lock: serde_json::Value = serde_json::from_str(&lock).expect("nsh.lock is JSON");
    let packages = lock["packages"]
        .as_array()
        .expect("nsh.lock lists packages");
    assert_eq!(packages.len(), 1, "nsh.lock pins one package: {lock}");
    assert_eq!(packages[0]["name"], "mindcore-nshm");
    assert_eq!(packages[0]["module"], "mindcore");

    let mut sources = 0;
    for entry in std::fs::read_dir(&fixture).expect("the fixture exists") {
        let path = entry.expect("a fixture entry").path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        assert!(
            !name.ends_with(".d.ts"),
            "{} is a hand-written declaration",
            path.display()
        );
        if !(name.ends_with(".ts") || name.ends_with(".tsx")) {
            continue;
        }
        sources += 1;
        let source = std::fs::read_to_string(&path).expect("a fixture source");
        for specifier in imports(&source) {
            assert!(
                specifier == "mindcore" || specifier == "nsh" || specifier.starts_with("nsh/"),
                "{} imports `{specifier}`",
                path.display()
            );
        }
    }
    assert!(sources >= 2, "the fixture keeps its entry and its suite");
}

/// Every `from "…"` specifier in one TypeScript source.
fn imports(source: &str) -> Vec<&str> {
    source
        .match_indices("from \"")
        .filter_map(|(start, marker)| {
            let rest = &source[start + marker.len()..];
            rest.find('"').map(|end| &rest[..end])
        })
        .collect()
}

/// The other half of the boundary: the absence above is the feature's doing, not a surface that
/// stopped existing. Activation is what puts the transport back in the same tree.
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
