//! The frozen `mindcore` declaration surface: what every TSX consumer compiles against.

use nsh_core::element::description::{ExportKind, SetDescription};

fn declarations() -> SetDescription {
    SetDescription::of(&mindcore_nshm::registry()).expect("the module registers one specifier")
}

#[test]
fn the_module_exports_only_documented_types() {
    let set = declarations();
    assert_eq!(set.specifier, "mindcore");
    assert_eq!(set.undocumented, Vec::<String>::new());
    let classes: Vec<&str> = set.exports_of(ExportKind::Class).collect();
    assert_eq!(classes, ["MindHandle", "MindcoreClient"]);
}

#[test]
fn every_public_method_is_declared() {
    let set = declarations();
    let dts = &set.declarations;
    for expected in [
        "export declare class MindcoreClient",
        "export declare class MindHandle",
        "export interface OpenClientOptions",
        "export interface CreateMindOptions",
        "export interface MindInfo",
        "export interface MindcoreRefusal",
        "export type MindStatusKind = \"active\" | \"frozen\";",
        "static open(options: OpenClientOptions): Promise<MindcoreClient>;",
        "static parseRefusal(error: unknown): MindcoreRefusal | null;",
        "get tenant(): string;",
        "get isClosed(): boolean;",
        "createMind(options?: CreateMindOptions | null): Promise<MindInfo>;",
        "listMinds(): Promise<(MindInfo)[]>;",
        "getMind(mindId: string): Promise<MindInfo>;",
        "openMind(mindId: string): Promise<MindHandle>;",
        "get mindId(): string;",
        "get carrierEntryId(): string;",
        "info(): MindInfo;",
        "close(): void;",
        "close(): Promise<void>;",
        "dispose(): void;",
        "[Symbol.dispose](): void;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
    assert_eq!(dts.matches("get principalId(): string;").count(), 2);
}

#[test]
fn every_rejection_code_is_a_wire_string() {
    let dts = declarations().declarations;
    assert!(
        dts.contains("export type SpokeRejectCode = \"INVALID_INPUT\""),
        "{dts}"
    );
    for code in [
        "NOT_AUTHORIZED",
        "GRANT_REVOKED",
        "SPACE_FROZEN",
        "SUBJECT_FENCED",
        "CURSOR_INVALID",
        "IDEMPOTENCY_CONFLICT",
        "OUTCOME_UNCERTAIN",
        "REVISION_CONFLICT",
        "STORED_REVISION_STALE",
        "ADOPTION_ANCHOR_IMMUTABLE",
        "RECEIPT_EXPIRED",
    ] {
        assert!(
            dts.contains(&format!("\"{code}\"")),
            "missing rejection code `{code}` in:\n{dts}"
        );
    }
}
