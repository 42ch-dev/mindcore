use quote::ToTokens;
use std::{fs, path::Path};
use syn::visit::{self, Visit};

#[derive(Default)]
struct Signatures(Vec<String>);
impl<'ast> Visit<'ast> for Signatures {
    fn visit_signature(&mut self, signature: &'ast syn::Signature) {
        let args = signature.inputs.to_token_stream().to_string();
        let output = signature.output.to_token_stream().to_string();
        let name = signature.ident.to_string().to_ascii_lowercase();
        if output
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|s| s == "String" || s == "str")
            && ((args.contains("MindFrame") || args.contains("RoutedPack"))
                || (name.contains("render") && (name.contains("frame") || name.contains("pack"))))
        {
            self.0.push(signature.ident.to_string());
        }
        visit::visit_signature(self, signature);
    }
}

fn violations(source: &str) -> Vec<String> {
    let file = syn::parse_file(source).unwrap();
    let mut visitor = Signatures::default();
    visitor.visit_file(&file);
    visitor.0
}

fn visit_sources(dir: &Path, f: &mut impl FnMut(&Path, &str)) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            visit_sources(&path, f);
        } else if path.extension().is_some_and(|e| e == "rs") {
            f(&path, &fs::read_to_string(&path).unwrap());
        }
    }
}

const KERNEL_CRATES: [&str; 8] = [
    "mindcore-base",
    "mindcore-spi",
    "mindcore-runtime",
    "mindcore-sqlite",
    "mindcore-knowledge",
    "mindcore-spoke",
    "mindcore-binding",
    "mindcore-daemon",
];

fn kernel_sources(f: &mut impl FnMut(&Path, &str)) {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for name in KERNEL_CRATES {
        visit_sources(&crates.join(name).join("src"), f);
    }
}

#[test]
fn kernel_does_not_render_frames_or_packs() {
    assert_eq!(
        violations("pub fn render(f: &MindFrame) -> String { todo!() }"),
        ["render"]
    );
    assert!(violations("pub fn label(frame: &MindFrame) -> usize { 0 }").is_empty());
    kernel_sources(&mut |path, source| {
        let found = violations(source);
        assert!(found.is_empty(), "{}: {found:?}", path.display());
    });
}

#[test]
fn kernel_exposes_no_dual_speed_trigger_mode_or_key() {
    fn named(source: &str) -> Option<&'static str> {
        let lower = source.to_ascii_lowercase();
        ["dualspeed", "dual_speed", "force_deep", "forcedeep"]
            .into_iter()
            .find(|banned| lower.contains(banned))
    }
    assert_eq!(named("pub struct DualSpeedTrigger;"), Some("dualspeed"));
    assert_eq!(named("pub fn assemble(frame: &MindFrame) {}"), None);
    kernel_sources(&mut |path, source| match named(source) {
        Some(banned) => panic!("{}: {banned}", path.display()),
        None => assert!(!source.contains("always_active"), "{}", path.display()),
    });
}

#[test]
fn reference_has_no_io_state_time_or_store_terms() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    visit_sources(&root, &mut |path, source| {
        let file = syn::parse_file(source).unwrap();
        let tokens = file.to_token_stream().to_string().to_ascii_lowercase();
        let words: Vec<_> = tokens
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .collect();
        for banned in [
            "fs",
            "net",
            "process",
            "provider",
            "mod_state",
            "work_order",
            "workorder",
            "narrative",
            "relationship",
            "clock",
            "chrono",
            "instant",
            "systime",
            "systemtime",
            "utc",
            "store",
            "model",
            "sqlite",
            "sqlx",
            "database",
            "env",
            "thread",
            "ureq",
            "reqwest",
            "hyper",
            "isahc",
            "curl",
            "tokio",
        ] {
            assert!(!words.contains(&banned), "{}: {banned}", path.display());
        }
    });
}

#[test]
fn crate_dependencies_are_the_two_declared_ones() {
    let manifest =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    let mut section = "";
    let mut dependencies = Vec::new();
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
        } else if section == "[dependencies]" && !line.is_empty() && !line.starts_with('#') {
            dependencies.push(
                line.split(|c: char| c == '=' || c == '.' || c.is_whitespace())
                    .next()
                    .unwrap()
                    .to_owned(),
            );
        }
    }
    dependencies.sort();
    assert_eq!(dependencies, ["mindcore-spi", "serde_json"]);
}
