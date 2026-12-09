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
