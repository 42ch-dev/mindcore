use std::fs;
use std::path::{Path, PathBuf};

const CRATES: &[&str] = &[
    "mindcore-base",
    "mindcore-spi",
    "mindcore-runtime",
    "mindcore-sqlite",
    "mindcore-knowledge",
    "mindcore-spoke",
    "mindcore-binding",
    "mindcore-daemon",
];

fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

fn identifiers(source: &str) -> impl Iterator<Item = &str> {
    source
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|token| !token.is_empty())
}

fn forbidden(source: &str, banned: &[&str]) -> Vec<String> {
    identifiers(source)
        .filter(|token| banned.iter().any(|name| token.eq_ignore_ascii_case(name)))
        .map(str::to_owned)
        .collect()
}

#[test]
fn seeded_violation_is_detected() {
    assert_eq!(
        forbidden("struct ActiveRecallRouter;", &["ActiveRecallRouter"]),
        ["ActiveRecallRouter"]
    );
}

#[test]
fn kernel_identifiers_and_phase_1a_exclusions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let banned = [
        "work_order",
        "workorder",
        "workorder_id",
        "MERGED_ACCEPTED",
        "HUMAN_ACCEPTED",
        "ACCEPTANCE_REVOKED",
        "ROLLED_BACK",
        "acceptance_settlement_id",
        "WAITING_HUMAN",
        "OUTCOME_UNKNOWN",
        "state_pin",
        "action_guard",
        "terminal_ledger",
        "PreExecutionGuard",
        "egress_policy",
        "QuarantinedRestore",
        "external_forgetting_list",
        "ActiveRecallRouter",
        "route_recall",
        "RouteRecall",
        "dual_speed",
        "trajectory_sink",
        "linked_evidence",
        "CognitiveMod",
        "DistillationMod",
        "LearningRuleMod",
        "BatchReceipt",
        "mod_state",
        "egress_rev",
        "DeltaSensor",
    ];
    for name in CRATES {
        let mut files = Vec::new();
        rust_files(&root.join(name).join("src"), &mut files);
        for path in files {
            let source = fs::read_to_string(&path).unwrap();
            let violations = forbidden(&source, &banned);
            assert!(violations.is_empty(), "{}: {violations:?}", path.display());
            for line in source.lines() {
                let line = line.trim();
                assert!(
                    !line.contains("fn learn(") && !line.contains("fn reinforce("),
                    "{}: {line}",
                    path.display()
                );
                assert!(!line.contains("frame_cache"), "{}: {line}", path.display());
            }
            if ["mindcore-spoke", "mindcore-binding", "mindcore-daemon"].contains(name) {
                let violations = forbidden(
                    &source,
                    &["MindFrame", "FrameRequest", "assemble_mind_frame"],
                );
                assert!(violations.is_empty(), "{}: {violations:?}", path.display());
            }
        }
    }
}

#[test]
fn workflow_signature_has_one_mod_and_no_capability_bundle() {
    let source = include_str!("../../mindcore-spi/src/lib.rs");
    let signature = source
        .split("async fn assemble_mind_frame(")
        .nth(1)
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let mods: Vec<_> = identifiers(signature)
        .filter(|name| name.ends_with("Mod"))
        .collect();
    assert_eq!(mods, ["RetrievalMod"]);
    assert!(!identifiers(signature).any(|name| name == "MindCapabilities"));
}

#[test]
fn ranking_does_not_read_outcomes() {
    let source = include_str!("../../mindcore-spi/src/workflows.rs");
    let score = source
        .split("pub(crate) fn score(")
        .nth(1)
        .unwrap()
        .split("\n}")
        .next()
        .unwrap();
    assert!(!identifiers(score).any(|name| name.to_ascii_lowercase().contains("outcome")));
}

#[test]
fn four_write_boundaries_are_present() {
    let documents = include_str!("../src/entry/gate.rs");
    let memory = include_str!("../src/content.rs");
    let knowledge = include_str!("../../mindcore-sqlite/src/knowledge.rs");
    let workflows = include_str!("../../mindcore-spi/src/workflows.rs");
    assert!(documents.contains("pub async fn write("));
    assert!(knowledge.contains("pub async fn write_entry("));
    assert!(memory.contains("pub async fn capture("));
    assert!(memory.contains("pub async fn review_candidate("));
    assert!(knowledge.contains("pub async fn append_cognition("));
    assert!(workflows.contains("pub async fn deliberate("));
}
