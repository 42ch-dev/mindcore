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

fn unexpected_public_functions(source: &str, allowed: &[&str]) -> Vec<String> {
    let code = source
        .lines()
        .map(|line| line.split("//").next().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    let tokens: Vec<_> = identifiers(&code).collect();
    tokens
        .windows(4)
        .filter_map(|tokens| {
            let name = match tokens {
                ["pub", "fn", name, ..] | ["pub", "async", "fn", name] => *name,
                _ => return None,
            };
            (!allowed.contains(&name)).then(|| name.to_owned())
        })
        .collect()
}

#[test]
fn seeded_violation_is_detected() {
    assert!(
        !unexpected_public_functions("pub async fn forbidden_write() {}", &["write"]).is_empty()
    );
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
        "L0Card",
        "L1Outline",
        "HydrationHandle",
        "ContainerView",
        "AdmittedReadSet",
        "CollectionQualifiedRead",
        "EgressPolicy",
        "QuarantineRestore",
        "CompositeWatermarkCache",
        "ExternalForgettingList",
        "LongContextEngine",
        "BatchIdentity",
        "BatchFallback",
        "ShadowBus",
        "SoftProcedure",
        "ModLoader",
        "SemanticConflictDetector",
        "MultiRoundRework",
        "HostProfile",
        "ShortIdCodec",
        "DecisionValidator",
        "LinkedEvidenceResolver",
        "ReverseEdge",
        "DualSpeedTrigger",
        "RoutingTrajectorySink",
        "ActionOrientedRenderer",
        "RouterModelSelection",
        "RouterBenchmark",
    ];
    for name in CRATES {
        let mut files = Vec::new();
        rust_files(&root.join(name).join("src"), &mut files);
        for path in files {
            let source = fs::read_to_string(&path).unwrap();
            let violations = forbidden(&source, &banned);
            assert!(violations.is_empty(), "{}: {violations:?}", path.display());
            let code = source
                .lines()
                .map(|line| line.split("//").next().unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            let tokens: Vec<_> = identifiers(&code).collect();
            for pair in tokens.windows(2) {
                let normalized = pair[1].to_ascii_lowercase().replace('_', "");
                assert!(
                    pair[0] != "fn"
                        || !(normalized.starts_with("learn") || normalized.contains("reinforce")),
                    "{}: {}",
                    path.display(),
                    pair[1]
                );
            }
            for token in tokens {
                let normalized = token.to_ascii_lowercase().replace('_', "");
                assert!(
                    !(normalized.contains("frame") && normalized.contains("cache"))
                        && !(normalized.contains("watermark") && normalized.contains("cache")),
                    "{}: {token}",
                    path.display()
                );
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
    let workflows = include_str!("../../mindcore-spi/src/workflows.rs");
    let ranking = workflows
        .split("async fn rank(")
        .nth(1)
        .unwrap()
        .split("#[cfg(test)]")
        .next()
        .unwrap();
    let frame = include_str!("../../mindcore-spi/src/frame.rs");
    for source in [ranking, frame] {
        assert!(!identifiers(source).any(|name| name.to_ascii_lowercase().contains("outcome")));
    }
}

#[test]
fn four_write_boundaries_are_present() {
    let modules: &[(&str, &str, &[&str])] = &[
        (
            "documents",
            include_str!("../src/entry/gate.rs"),
            &["write"],
        ),
        (
            "memory",
            include_str!("../src/content.rs"),
            &[
                "capture",
                "capture_with_replay",
                "list_candidates",
                "get_candidate",
                "review_candidate",
                "dismiss_candidate",
                "create_record",
                "get_record",
                "list_records",
                "update_record",
                "promote_record",
                "delete_record",
                "recall",
                "get_profile",
                "update_profile",
                "get_receipt",
                "settle_journal",
            ],
        ),
        (
            "knowledge and cognition",
            include_str!("../../mindcore-sqlite/src/knowledge.rs"),
            &[
                "bind_caller",
                "bound_caller",
                "bound_tenant",
                "principal_tenant",
                "validate_admission_scope",
                "new",
                "scope",
                "list_entries",
                "get_entry_at_revision",
                "supersede_entry",
                "write_carrier_entry",
                "revoke_entry",
                "prune_history",
                "get_entry_including_superseded",
                "resolve_adoption_anchor",
                "list_entries_in",
                "knowledge",
                "read_entry",
                "retirement_successors_of",
                "load_retirement_entry",
                "prune_entry_history",
                "read_entry_at_revision",
                "read_carrier_header",
                "write_entry",
                "append_cognition",
            ],
        ),
        (
            "workflows",
            include_str!("../../mindcore-spi/src/workflows.rs"),
            &[
                "new",
                "with_frame_session",
                "retire_identity",
                "recall_context",
                "absorb",
                "deliberate",
                "page_fact",
                "snapshot_fact",
            ],
        ),
    ];
    for (name, source, allowed) in modules {
        let unexpected = unexpected_public_functions(source, allowed);
        assert!(unexpected.is_empty(), "{name}: {unexpected:?}");
    }
}
