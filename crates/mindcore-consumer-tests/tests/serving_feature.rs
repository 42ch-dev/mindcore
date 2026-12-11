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

/// The fixture is a consumer: it imports the one specifier the generated declarations publish, and
/// it carries no direct internal-crate path and no hand-written `.d.ts` to compile against.
#[test]
fn the_native_shell_fixture_imports_only_the_module() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/native-shell-consumer");
    let config = std::fs::read_to_string(fixture.join("nsh.json")).expect("nsh.json is committed");
    let config: Value = serde_json::from_str(&config).expect("nsh.json is JSON");
    assert_eq!(
        config["dependencies"]["mindcore-nshm"]["path"],
        "../../crates/mindcore-nshm"
    );
    let lock = std::fs::read_to_string(fixture.join("nsh.lock")).expect("nsh.lock is committed");
    let lock: Value = serde_json::from_str(&lock).expect("nsh.lock is JSON");
    let packages = lock["packages"]
        .as_array()
        .expect("nsh.lock lists packages");
    assert_eq!(packages.len(), 1, "nsh.lock pins one package: {lock}");
    assert_eq!(packages[0]["name"], "mindcore-nshm");
    assert_eq!(packages[0]["module"], "mindcore");

    let scan = scan_fixture(&fixture);
    assert!(
        scan.violations.is_empty(),
        "the fixture crosses its import boundary: {:?}",
        scan.violations
    );
    assert!(
        scan.sources >= 2,
        "the fixture keeps its entry and its suite"
    );
}

/// The guard's own coverage: a nested authoring path, a single-quoted specifier, a side-effect
/// import, a dynamic import and a hand-written declaration are all findings, while the toolchain's
/// generated output under `.nsh` is not. A flat, double-quote-only scan passes the fixture above
/// and misses every one of them.
#[test]
fn the_fixture_import_guard_refuses_nested_authored_sources() {
    let root = tempfile::tempdir().expect("a temporary fixture root");
    let nested = root.path().join("src/deep");
    std::fs::create_dir_all(&nested).expect("a nested source directory");
    std::fs::write(
        nested.join("App.tsx"),
        "import { client } from 'mindcore';\n\
         import 'mindcore-runtime';\n\
         const internal = await import(\"@42ch/core\");\n",
    )
    .expect("a nested source");
    std::fs::write(root.path().join("src/types.d.ts"), "export {};\n").expect("a declaration");
    let generated = root.path().join(".nsh/types");
    std::fs::create_dir_all(&generated).expect("generated output");
    std::fs::write(generated.join("mindcore.d.ts"), "export {};\n")
        .expect("a generated declaration");

    let scan = scan_fixture(root.path());
    assert_eq!(scan.sources, 1, "the nested source is read");
    assert_eq!(scan.violations.len(), 3, "{:?}", scan.violations);
    assert!(
        scan.violations
            .iter()
            .any(|violation| violation.contains("hand-written declaration")),
        "{:?}",
        scan.violations
    );
    for specifier in ["mindcore-runtime", "@42ch/core"] {
        assert!(
            scan.violations
                .iter()
                .any(|violation| violation.contains(specifier)),
            "{:?}",
            scan.violations
        );
    }
}

/// The specifiers one source reaches, in every spelling: `from "…"`, `import "…"`, `import(…)` and
/// `require(…)`, either quote style, with a block comment between the keyword and its literal. Text
/// that only looks like an import — in a line or block comment, a quoted literal, a template or a
/// property access — is not one.
#[test]
fn the_fixture_import_guard_reads_every_spelling() {
    let source = "import { a } from \"mindcore\";\n\
                  import { b } from 'nsh';\n\
                  import 'nsh/side-effect';\n\
                  export { c } from /* the module under test */ 'nsh/test';\n\
                  const d = await import(\"mindcore\");\n\
                  const e = require('mindcore');\n\
                  // import \"mindcore-runtime\";\n\
                  /* require('mindcore-sqlite')\n                     import \"libp2p\" */\n\
                  const quoted = \"import 'not-a-module'\";\n\
                  const template = `require(\"also-not-a-module\")`;\n\
                  const meta = import.meta;\n\
                  const accessor = rows.from(\"not-a-module\");";
    assert_eq!(
        imports(source),
        [
            "mindcore",
            "nsh",
            "nsh/side-effect",
            "nsh/test",
            "mindcore",
            "mindcore"
        ]
    );
}

/// A template literal's own text is inert, but its `${…}` interpolations are executable: a dynamic
/// import there is a real specifier, and interpolations nest.
#[test]
fn the_fixture_import_guard_enters_template_interpolations() {
    let source = "const label = `Loaded ${(await import(\"./helper\")).label}`;\n\
                  const deep = `${`x ${await import(\"./deep\")}`}`;";
    assert_eq!(imports(source), ["./helper", "./deep"]);
}

/// `from` closes a declaration only: an identifier binding or a member call never names a module,
/// while `export … from` still does.
#[test]
fn the_fixture_import_guard_reads_from_only_in_declarations() {
    let source = "const from = \"local\";\n\
                  const accessor = rows.from(\"not-a-module\");\n\
                  export { wire } from \"nsh/test\";\n\
                  import thing from 'mindcore';";
    assert_eq!(imports(source), ["nsh/test", "mindcore"]);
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

/// What one fixture scan found: the authored sources it read and every boundary it saw crossed.
struct FixtureScan {
    sources: usize,
    violations: Vec<String>,
}

/// Read every authored source under `root`. `tsconfig.json` includes `**/*.ts`/`**/*.tsx`, so the
/// walk does too; generated output (`.nsh`, `node_modules`, hidden directories) is not authored,
/// and a declaration the toolchain writes there is not a handwritten one.
fn scan_fixture(root: &Path) -> FixtureScan {
    let mut scan = FixtureScan {
        sources: 0,
        violations: Vec::new(),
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
            scan.violations
                .push(format!("{} is a hand-written declaration", path.display()));
            continue;
        }
        if !(name.ends_with(".ts") || name.ends_with(".tsx")) {
            continue;
        }
        scan.sources += 1;
        let source = std::fs::read_to_string(&path).expect("a fixture source reads");
        for specifier in imports(&source) {
            if !allowed_specifier(specifier) {
                scan.violations
                    .push(format!("{} imports `{specifier}`", path.display()));
            }
        }
    }
}

/// The specifiers a fixture source may import: the generated module and Native Shell itself. Never
/// a relative path, a lower crate or a scope package.
fn allowed_specifier(specifier: &str) -> bool {
    specifier == "mindcore" || specifier == "nsh" || specifier.starts_with("nsh/")
}

/// Every module specifier one source reaches: static `import`/`export … from`, side-effect
/// `import "x"`, dynamic `import(…)` and `require(…)`, in either quote style.
///
/// Resolution runs over tokens: comments are dropped, string contents never become identifiers,
/// a template literal's own text is inert while its `${…}` interpolations are scanned, and `from`
/// counts only as the tail of an import/export declaration — `const from = "local"` and
/// `rows.from("x")` name no module.
fn imports(source: &str) -> Vec<&str> {
    let tokens = tokens(source);
    let mut specifiers = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let Token::Identifier(keyword) = token else {
            continue;
        };
        let declares = match *keyword {
            "from" => from_declares_a_module(&tokens, index),
            "import" | "require" => true,
            _ => false,
        };
        if !declares {
            continue;
        }
        // A member or meta access (`rows.from(…)`, `import.meta`) never names a module.
        if matches!(token_before(&tokens, index), Some(Token::Punctuation(b'.')))
            || matches!(tokens.get(index + 1), Some(Token::Punctuation(b'.')))
        {
            continue;
        }
        let mut cursor = index + 1;
        while matches!(tokens.get(cursor), Some(Token::Punctuation(b'('))) {
            cursor += 1;
        }
        if let Some(Token::Text(specifier)) = tokens.get(cursor) {
            specifiers.push(*specifier);
        }
    }
    specifiers
}

fn token_before<'a, 'b>(tokens: &'b [Token<'a>], index: usize) -> Option<&'b Token<'a>> {
    index
        .checked_sub(1)
        .and_then(|previous| tokens.get(previous))
}

/// Whether the `from` at `index` closes an `import`/`export` declaration: walking back over that
/// declaration's names, braces and commas must reach the keyword before anything else ends it.
fn from_declares_a_module(tokens: &[Token<'_>], index: usize) -> bool {
    let mut cursor = index;
    while let Some(previous) = cursor.checked_sub(1) {
        cursor = previous;
        match tokens.get(cursor) {
            Some(Token::Identifier(keyword)) if *keyword == "import" || *keyword == "export" => {
                // A member named `import`/`export` is not the declaration keyword.
                return !matches!(token_before(tokens, cursor), Some(Token::Punctuation(b'.')));
            }
            Some(Token::Identifier(_)) => {}
            Some(Token::Punctuation(b'{' | b'}' | b',' | b'*')) => {}
            Some(Token::Punctuation(b';')) => return false,
            _ => return false,
        }
    }
    false
}

/// One token the import guard reads: an identifier, a string literal's text, or punctuation.
enum Token<'a> {
    Identifier(&'a str),
    Text(&'a str),
    Punctuation(u8),
}

/// The token stream of one TypeScript source.
fn tokens(source: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    scan(source, 0, false, &mut tokens);
    tokens
}

/// Scan one source, or one template interpolation when `interpolation` is set. Returns the index
/// scanning stopped at: the `}` closing an interpolation, or the end of the source.
///
/// Line and block comments are skipped entirely; a quoted literal is one text token; a template
/// literal's own text is skipped while each `${…}` interpolation is scanned recursively, so an
/// executable `import(…)` inside one is still a specifier.
fn scan<'a>(
    source: &'a str,
    mut index: usize,
    interpolation: bool,
    tokens: &mut Vec<Token<'a>>,
) -> usize {
    let bytes = source.as_bytes();
    // Object literals and blocks inside an interpolation nest their braces; only the unmatched
    // `}` closes it.
    let mut braces = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'}' if interpolation && braces == 0 => return index,
            b'{' if interpolation => {
                braces += 1;
                tokens.push(Token::Punctuation(b'{'));
                index += 1;
            }
            b'}' if interpolation => {
                braces = braces.saturating_sub(1);
                tokens.push(Token::Punctuation(b'}'));
                index += 1;
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/')
                {
                    index += 1;
                }
                index = (index + 2).min(bytes.len());
            }
            quote @ (b'"' | b'\'') => {
                let start = index + 1;
                index = start;
                while index < bytes.len() && bytes[index] != quote {
                    index += if bytes[index] == b'\\' { 2 } else { 1 };
                }
                let end = index.min(bytes.len());
                tokens.push(Token::Text(&source[start..end]));
                index = (end + 1).min(bytes.len());
            }
            b'`' => {
                index += 1;
                loop {
                    if index >= bytes.len() {
                        return bytes.len();
                    }
                    match bytes[index] {
                        b'\\' => index += 2,
                        b'`' => {
                            index += 1;
                            break;
                        }
                        b'$' if bytes.get(index + 1) == Some(&b'{') => {
                            index += 2;
                            index = scan(source, index, true, tokens);
                            if index < bytes.len() {
                                index += 1;
                            }
                        }
                        _ => index += 1,
                    }
                }
            }
            byte if is_identifier(byte) => {
                let start = index;
                while index < bytes.len() && is_identifier(bytes[index]) {
                    index += 1;
                }
                tokens.push(Token::Identifier(&source[start..index]));
            }
            b'(' | b')' | b'.' | b';' | b',' | b'*' | b'{' | b'}' => {
                tokens.push(Token::Punctuation(bytes[index]));
                index += 1;
            }
            _ => index += 1,
        }
    }
    index
}

fn is_identifier(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}
