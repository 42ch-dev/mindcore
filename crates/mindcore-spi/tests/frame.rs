#[path = "support/frame.rs"]
mod frame_support;

#[tokio::test]
async fn public_frame_entry_refuses_before_dependencies() {
    frame_support::assert_refusal(None).await;
}

#[test]
fn workflow_signature_has_one_mod_no_capabilities_and_explicit_time() {
    let source = include_str!("../src/lib.rs");
    let signature = source
        .split("async fn assemble_mind_frame(")
        .nth(1)
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let mod_types: Vec<_> = signature
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| s.ends_with("Mod"))
        .collect();
    assert_eq!(mod_types, ["RetrievalMod"]);
    assert!(signature.contains("FrameDeps"));
    assert!(signature.contains("now:"));
    assert!(!signature.contains("MindCapabilities"));
}
