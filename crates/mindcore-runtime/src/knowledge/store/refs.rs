//! Ref encoding and the six namespaces the store writes.
//!
//! [`enc`] maps an arbitrary non-empty **byte** string onto one legal ref
//! component. Its output has two token classes:
//!
//! - **Literal bytes** — `a-z`, `0-9`, `-` and `_`, emitted as themselves.
//! - **Escape tokens** — `%` plus two uppercase hex digits, for every other byte.
//!
//! `%` is itself escaped to `%25`, so a `%` in the output always opens a token and
//! [`dec`] reverses the map byte for byte. The only uppercase letters in a ref
//! name are the hex digits inside an escape token.
//!
//! Uppercase `A-Z` is escaped rather than emitted, which departs from the spec's
//! literal allowlist. A ref name is a filesystem path, and on a case-insensitive
//! volume — macOS APFS, this project's primary target — `Doc` and `doc` would be
//! two SPI identities sharing one loose ref. Case folding cannot merge two
//! encodings whose literal bytes are all lowercase and whose only uppercase bytes
//! are hex digits in delimited tokens, so the map stays injective on that medium,
//! which is the spec's stated invariant and the stronger of its two statements.
//! The amended layout spec authorizes this alphabet; the report records the
//! reading.
//!
//! Every constructor below builds one full ref name and asserts its length.

use gix::hash::ObjectId;
use mindcore_spi::knowledge::{DocumentRef, KnowledgeError};

/// Longest accepted component, in bytes; one byte encodes to at most three.
pub const MAX_COMPONENT: usize = 64;

/// Every constructed ref is asserted at or below this length. The arithmetic
/// bound is far lower — the widest namespace holds two components of at most
/// `MAX_COMPONENT * 3` bytes — so this is a guarantee, not a refusal branch.
pub const MAX_REF: usize = 512;

pub const ROOT: &str = "refs/mindcore";

/// The staging namespace every candidate ref lives under.
pub const STAGING_ROOT: &str = "refs/mindcore/staging";

/// The one byte map: `a-z`, `0-9`, `-` and `_` literal; every other byte `%` plus two
/// uppercase hex digits.
///
/// The storage-ref encoder ([`enc`]) and the standard-id codec both call this; neither
/// carries a second map. The caller owns the length rule: the ref name's 64-byte component
/// bound is a filesystem rule and does not apply to a wire identity.
pub(crate) fn encode_bytes(value: &[u8]) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => out.push(char::from(*byte)),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Encode one component of `value`, naming `field` when it is refused.
pub fn enc(field: &str, value: &[u8]) -> Result<String, KnowledgeError> {
    if value.is_empty() || value.len() > MAX_COMPONENT {
        return Err(KnowledgeError::InvalidDocument(format!(
            "{field} must be 1 to {MAX_COMPONENT} bytes"
        )));
    }
    let out = encode_bytes(value);
    assert!(out.len() <= MAX_COMPONENT * 3);
    Ok(out)
}

/// Reverse one encoded component, byte for byte.
///
/// Total: a `%` that is not followed by two hex digits passes through unchanged.
/// Only this store's encoder writes the names [`dec`] is given, and its image is
/// a subset of the parseable inputs, so the fallback is unreachable in practice.
pub fn dec(value: &str) -> Vec<u8> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// `refs/mindcore/docs/<enc collection>/<enc entry_id>/head` — the document's
/// current version commit. Its existence means the id is occupied.
pub fn document_head(document: &DocumentRef) -> Result<String, KnowledgeError> {
    let collection = enc("collection", document.collection.as_bytes())?;
    let entry_id = enc("entry id", document.entry_id.as_bytes())?;
    checked(format!("{ROOT}/docs/{collection}/{entry_id}/head"))
}

/// `refs/mindcore/staging/<enc attempt>/<commit>` — one staged candidate. The
/// trailing component is the candidate's object id, rendered from the typed id in
/// its one canonical lowercase spelling, so two candidates of one document under
/// one attempt never collide.
pub fn staging(attempt: &str, commit: ObjectId) -> Result<String, KnowledgeError> {
    checked(format!(
        "{ROOT}/staging/{}/{}",
        enc("attempt", attempt.as_bytes())?,
        commit
    ))
}

/// Split a staging credential `"<attempt>/<commit>"` into the attempt id and the
/// candidate's object id.
///
/// The credential is a bare string in the seam, so its syntax is checked here,
/// once, before any ref is resolved: a malformed value answers `None` and the
/// caller turns that into the seam's refusal instead of panicking. Hex case is
/// irrelevant — the typed id renders in one lowercase spelling, so an uppercase
/// credential resolves to the same ref the writer created.
pub fn parse_staging_credential(value: &str) -> Option<(&str, ObjectId)> {
    let (attempt, commit) = value.rsplit_once('/')?;
    if attempt.is_empty() || attempt.len() > MAX_COMPONENT {
        return None;
    }
    let commit = ObjectId::from_hex(commit.as_bytes()).ok()?;
    Some((attempt, commit))
}

/// `refs/mindcore/attempts/<enc attempt>` — the attempt marker, never deleted.
pub fn attempt(attempt: &str) -> Result<String, KnowledgeError> {
    checked(format!(
        "{ROOT}/attempts/{}",
        enc("attempt", attempt.as_bytes())?
    ))
}

/// The principal-qualified operation id: `enc(principal_id)` + `/` + `hex(BLAKE3-128(request_id))`.
///
/// Two principals may choose the same request id, so the operation id carries the principal; `enc`
/// never emits `/`, so the separator is the only one in the value. The request segment is a fixed
/// 32-character digest rather than an escaped id because `enc` refuses a component over 64 bytes
/// while a request id admits 128 — the digest makes the operation id independent of that limit
/// (`write-entry-orchestration.md` §2.5). The gate passes this value to `publish_batch` /
/// `settle_pending`.
///
/// **A qualified id is constructed only from `(principal_id, request_id)`.** Every other carrier of
/// an operation id — a `LineageRecord.operation_id`, the frozen `DocumentStore` string methods — is
/// the 018 one-segment layout and is built as [`OperationId::Bare`]; nothing infers a qualified id
/// from such a string, because a bare id may itself contain `/` or end in 32 hex characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperationId {
    /// One ref segment: an operation a caller named before the principal became part of the id.
    /// The value is decoded, and it may itself contain a `/`.
    Bare(String),
    /// Two ref segments: `enc(principal_id)` and the fixed-width request digest, as written.
    Qualified {
        principal: String,
        request_digest: String,
    },
}

impl OperationId {
    /// Build the qualified id for one principal's request.
    pub fn qualified(principal_id: &str, request_id: &str) -> Result<Self, KnowledgeError> {
        Ok(Self::Qualified {
            principal: enc("principal id", principal_id.as_bytes())?,
            request_digest: crate::knowledge::digest::digest(request_id.as_bytes()),
        })
    }

    /// Build a bare id, refusing one that cannot be a ref component.
    pub fn bare(value: &str) -> Result<Self, KnowledgeError> {
        enc("operation id", value.as_bytes())?;
        Ok(Self::Bare(value.to_owned()))
    }

    /// The canonical spelling for logs, reports and the operation fence key.
    pub fn key(&self) -> String {
        match self {
            Self::Bare(value) => value.clone(),
            Self::Qualified {
                principal,
                request_digest,
            } => format!("{principal}/{request_digest}"),
        }
    }

    /// The value the ref constructors append after their namespace, validated by shape.
    fn ref_suffix(&self) -> Result<String, KnowledgeError> {
        match self {
            Self::Bare(value) => enc("operation id", value.as_bytes()),
            Self::Qualified {
                principal,
                request_digest,
            } => {
                if enc("principal id", &dec(principal))? != *principal
                    || !is_request_digest(request_digest)
                {
                    return Err(KnowledgeError::InvalidDocument(
                        "the operation id is not the canonical principal-qualified form".to_owned(),
                    ));
                }
                Ok(format!("{principal}/{request_digest}"))
            }
        }
    }
}

/// The qualified operation id for one principal's request (§2.5).
pub fn operation_id(principal_id: &str, request_id: &str) -> Result<OperationId, KnowledgeError> {
    OperationId::qualified(principal_id, request_id)
}

/// Whether `value` is the request segment of a qualified operation id: 32 lowercase hex digits.
fn is_request_digest(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// One operation ref from a shape-carrying id.
///
/// The segments of a qualified id are already `enc`/digest output, so they are inserted verbatim —
/// re-encoding the principal would escape every `%` a second time, and the digest is not an escaped
/// value. A bare id is encoded once, as one component. The assembled ref is checked against
/// [`MAX_REF`]; the joined id is never compared with the component limit, which its escaped
/// principal may legitimately exceed.
fn operation_ref(namespace: &str, operation: &OperationId) -> Result<String, KnowledgeError> {
    let name = format!("{ROOT}/{namespace}/{}", operation.ref_suffix()?);
    if name.len() > MAX_REF {
        return Err(KnowledgeError::InvalidDocument(format!(
            "the {namespace} ref would exceed {MAX_REF} bytes"
        )));
    }
    checked(name)
}

/// The operation id a `batch/`, `lineage/` or `settled/` ref name carries.
///
/// The shape comes from the **segment count**, never from the decoded text: one segment is a bare id
/// (decoded once), two are a qualified id whose segments are taken as written. A bare id can decode
/// to a string containing `/` (a legacy `p/h`), so re-inferring the shape from the value would turn
/// it into a different operation. `None` for a name outside the namespace, an empty segment, more
/// than two segments, or segments that are not a canonical qualified spelling.
pub fn operation_of(name: &str, namespace: &str) -> Option<OperationId> {
    let suffix = name.strip_prefix(&format!("{ROOT}/{namespace}/"))?;
    let mut segments = suffix.split('/');
    let first = segments.next().filter(|segment| !segment.is_empty())?;
    match segments.next() {
        Some(second) if !second.is_empty() => {
            // Both segments must be spelled the way the store writes them. A principal that is not
            // its own canonical encoding would build a different ref on every later use, which is
            // the refusal `ref_suffix` raises at the write — raised here too, so a listing never
            // hands a caller an id the store would then reject.
            if segments.next().is_some()
                || !is_request_digest(second)
                || enc("principal id", &dec(first)).ok()? != first
            {
                return None;
            }
            Some(OperationId::Qualified {
                principal: first.to_owned(),
                request_digest: second.to_owned(),
            })
        }
        Some(_) => None,
        // One segment is a bare id, and its spelling must be the one `enc` writes. `dec` is total
        // and `from_utf8_lossy` replaces invalid bytes, so without this check two different refs —
        // one canonical, one a non-canonical escape or an invalid byte sequence — would decode to
        // one operation id, and a settlement lookup for the id would rebuild the canonical ref and
        // miss the record actually stored here.
        None => {
            let decoded = dec(first);
            let id = std::str::from_utf8(&decoded).ok()?;
            (enc("operation id", decoded.as_slice()).ok()? == first)
                .then(|| OperationId::Bare(id.to_owned()))
        }
    }
}

/// `refs/mindcore/batch/<op>` — the decision ref, deleted at settlement.
pub fn batch_of(operation: &OperationId) -> Result<String, KnowledgeError> {
    operation_ref("batch", operation)
}

/// `refs/mindcore/lineage/<op>` — the retained lineage record.
pub fn lineage_of(operation: &OperationId) -> Result<String, KnowledgeError> {
    operation_ref("lineage", operation)
}

/// `refs/mindcore/settled/<op>` — the retained settlement record.
pub fn settled_of(operation: &OperationId) -> Result<String, KnowledgeError> {
    operation_ref("settled", operation)
}

/// The caller-spelling forms of the three constructors: a string is **always** a bare id (the 018
/// seam contract), so it is encoded as one component. A consumer of a listing must use
/// [`operation_of`] and the `*_of` constructors instead.
#[cfg(test)]
pub fn batch(operation_id: &str) -> Result<String, KnowledgeError> {
    batch_of(&OperationId::bare(operation_id)?)
}

#[cfg(test)]
pub fn lineage(operation_id: &str) -> Result<String, KnowledgeError> {
    lineage_of(&OperationId::bare(operation_id)?)
}

#[cfg(test)]
pub fn settled(operation_id: &str) -> Result<String, KnowledgeError> {
    settled_of(&OperationId::bare(operation_id)?)
}

fn checked(name: String) -> Result<String, KnowledgeError> {
    assert!(name.len() <= MAX_REF, "constructed ref exceeds {MAX_REF}");
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(collection: &str, entry_id: &str) -> DocumentRef {
        DocumentRef {
            collection: collection.to_owned(),
            entry_id: entry_id.to_owned(),
        }
    }

    #[test]
    fn adversarial_identities_keep_distinct_refs() {
        // Both print as `a/b/c`; only the structured identity may decide the ref.
        let split_entry = document_head(&document("a/b", "c")).expect("head");
        let split_collection = document_head(&document("a", "b/c")).expect("head");
        assert_ne!(split_entry, split_collection);
        assert_eq!(split_entry, "refs/mindcore/docs/a%2Fb/c/head");
        assert_eq!(split_collection, "refs/mindcore/docs/a/b%2Fc/head");
    }

    #[test]
    fn case_variant_identities_never_fold_onto_one_ref() {
        // Uppercase is escaped, so the whole name is lowercase-only and a
        // case-insensitive volume cannot alias the two identities.
        let upper = document_head(&document("mind", "Doc")).expect("head");
        let lower = document_head(&document("mind", "doc")).expect("head");
        assert_ne!(upper, lower);
        assert_eq!(upper, "refs/mindcore/docs/mind/%44oc/head");
        assert_eq!(lower, "refs/mindcore/docs/mind/doc/head");
        assert!(
            upper.bytes().all(|byte| !byte.is_ascii_uppercase()),
            "no uppercase byte may reach a ref name: {upper}"
        );
    }

    #[test]
    fn a_colon_in_a_collection_is_escaped() {
        let head = document_head(&document("mind:contract", "doc")).expect("head");
        assert_eq!(head, "refs/mindcore/docs/mind%3Acontract/doc/head");
        assert!(head.bytes().all(|byte| byte != b':'));
    }

    #[test]
    fn non_ascii_bytes_are_escaped_per_byte() {
        let head = document_head(&document("mind", "知识")).expect("head");
        assert_eq!(head, "refs/mindcore/docs/mind/%E7%9F%A5%E8%AF%86/head");
        assert!(head.is_ascii());
    }

    #[test]
    fn an_empty_component_is_refused_naming_its_field() {
        assert_eq!(
            enc("collection", b""),
            Err(KnowledgeError::InvalidDocument(
                "collection must be 1 to 64 bytes".to_owned()
            ))
        );
        assert_eq!(
            document_head(&document("mind", "")),
            Err(KnowledgeError::InvalidDocument(
                "entry id must be 1 to 64 bytes".to_owned()
            ))
        );
    }

    #[test]
    fn the_component_cap_counts_bytes_not_characters() {
        // 32 two-byte characters are 64 bytes, which is accepted; one more
        // character is 66 and refused. A character-count cap would accept both.
        let at_cap = "é".repeat(32);
        let over = "é".repeat(33);
        assert_eq!(at_cap.len(), MAX_COMPONENT);
        assert!(enc("collection", at_cap.as_bytes()).is_ok());
        assert_eq!(
            enc("collection", over.as_bytes()),
            Err(KnowledgeError::InvalidDocument(
                "collection must be 1 to 64 bytes".to_owned()
            ))
        );
    }

    #[test]
    fn an_overlong_component_is_refused_naming_its_field() {
        let overlong = vec![b'a'; MAX_COMPONENT + 1];
        assert_eq!(
            enc("entry id", &overlong),
            Err(KnowledgeError::InvalidDocument(
                "entry id must be 1 to 64 bytes".to_owned()
            ))
        );
    }

    #[test]
    fn every_byte_value_round_trips_individually() {
        for byte in 0u8..=255 {
            let encoded = enc("collection", &[byte]).expect("one byte encodes");
            assert_eq!(dec(&encoded), vec![byte], "byte {byte:#04x}");
        }
    }

    #[test]
    fn invalid_utf8_bytes_round_trip_as_bytes() {
        // A standalone continuation byte and a lone high byte are not UTF-8; the
        // codec is defined over bytes, so both must survive unchanged.
        let raw: &[u8] = &[0xFF, 0xFE, 0x80, 0xC3, 0x28];
        let encoded = enc("collection", raw).expect("encodable");
        assert_eq!(dec(&encoded), raw);
        assert_eq!(dec("%FF"), vec![0xFF]);
        assert_ne!(dec("%FF"), "\u{FFFD}".as_bytes());
    }

    #[test]
    fn decode_reverses_encode_for_representative_values() {
        for value in [
            "mind:contract".as_bytes(),
            b"a/b",
            b"%25",
            "知识".as_bytes(),
            b"a.b..c.lock",
            b"a%2Fb",
        ] {
            let encoded = enc("collection", value).expect("encodable");
            assert_eq!(dec(&encoded), value);
            // A component boundary survives the round trip, so the ref layout
            // cannot be spoofed by a `%2F` that decodes to a separator.
            assert!(!encoded.contains('/'));
        }
    }

    #[test]
    fn every_byte_value_makes_a_legal_ref_component() {
        // A collection may hold any byte, including NUL and 0xFF. `enc` must turn
        // each of them into a name gix accepts, so the check runs on the encoded
        // component rather than on a `String` that could not carry the byte.
        for byte in 0u8..=255 {
            let component = enc("collection", &[byte]).expect("one byte encodes");
            let head = format!("refs/mindcore/docs/{component}/{component}/head");
            assert!(
                gix::refs::FullName::try_from(head.as_str()).is_ok(),
                "byte {byte:#04x} produced an illegal ref: {head}"
            );
        }
    }

    #[test]
    fn each_namespace_has_its_documented_shape() {
        assert_eq!(
            document_head(&document("mind", "doc")).expect("head"),
            "refs/mindcore/docs/mind/doc/head"
        );
        assert_eq!(
            attempt("a-1").expect("attempt"),
            "refs/mindcore/attempts/a-1"
        );
        let commit =
            ObjectId::from_hex(b"0123456789abcdef0123456789abcdef01234567").expect("object id");
        assert_eq!(
            staging("a-1", commit).expect("staging"),
            "refs/mindcore/staging/a-1/0123456789abcdef0123456789abcdef01234567"
        );
        assert_eq!(batch("op 1").expect("batch"), "refs/mindcore/batch/op%201");
        assert_eq!(
            lineage("op 1").expect("lineage"),
            "refs/mindcore/lineage/op%201"
        );
        // A principal-qualified operation id is two segments (§2.5): the escaped principal and the
        // fixed-width request digest, so the `/` between them is the only literal separator.
        let qualified = operation_id("peer.acme", "req/1").expect("operation id");
        let digest = crate::knowledge::digest::digest(b"req/1");
        assert_eq!(qualified.key(), format!("peer%2Eacme/{digest}"));
        let expected_ref = format!("refs/mindcore/settled/peer%2Eacme/{digest}");
        assert_eq!(settled_of(&qualified).expect("settled"), expected_ref);
        assert_eq!(
            operation_of(&expected_ref, "settled"),
            Some(qualified.clone())
        );
        assert_eq!(
            operation_of("refs/mindcore/settled/op%201", "settled"),
            Some(OperationId::Bare("op 1".to_owned()))
        );
        // A bare segment must be spelled the way `enc` writes it. A non-canonical escape and an
        // invalid byte sequence both decode to a plausible id, and accepting either would resolve a
        // settlement lookup to the canonical ref and miss the record actually stored here. A bare id
        // may also contain `/` once escaped, which is what keeps the segment count the shape.
        for name in [
            "refs/mindcore/settled/op%2f1",
            "refs/mindcore/settled/op%FF",
            "refs/mindcore/settled/op\u{0}",
        ] {
            assert_eq!(
                operation_of(name, "settled"),
                None,
                "{name} is not canonical"
            );
        }
        assert_eq!(
            operation_of("refs/mindcore/settled/p%2Fh", "settled"),
            Some(OperationId::Bare("p/h".to_owned())),
            "an escaped `/` is a bare id, not two segments"
        );
        assert_eq!(
            operation_of("refs/mindcore/settled/op%20%201", "settled"),
            Some(OperationId::Bare("op  1".to_owned())),
            "an escape in uppercase hex is the canonical spelling"
        );
        // A qualified principal must be its own canonical encoding, as the write enforces. A
        // non-canonical escape would enter a listing and fail only when a caller rebuilt its ref.
        let digest = crate::knowledge::digest::digest(b"req/1");
        assert_eq!(
            operation_of(
                &format!("refs/mindcore/settled/peer%2eacme/{digest}"),
                "settled"
            ),
            None,
            "a non-canonical principal is not a qualified id"
        );
        assert_eq!(
            operation_of(
                &format!("refs/mindcore/settled/peer%2Facme/{digest}"),
                "settled"
            ),
            Some(OperationId::Qualified {
                principal: "peer%2Facme".to_owned(),
                request_digest: digest.clone(),
            }),
            "a canonical escaped principal is admitted"
        );
        // Three segments are never an operation id.
        assert_eq!(
            operation_of(&format!("refs/mindcore/settled/a/b/{digest}"), "settled"),
            None
        );
        // Two candidates of one document under one attempt never collide.
        let other =
            ObjectId::from_hex(b"0123456789abcdef0123456789abcdef01234568").expect("object id");
        assert_ne!(
            staging("a-1", commit).expect("first"),
            staging("a-1", other).expect("second")
        );
    }

    #[test]
    fn a_long_request_id_still_forms_an_operation_ref() {
        // The schema's 128-byte maximum, and 40 non-ASCII characters whose escaped spelling would
        // take 240 bytes — both longer than one ref component may hold. The digest segment keeps
        // the operation id short and injective.
        let ascii = "a".repeat(128);
        let escaped_too_long = "é".repeat(40);
        assert!(
            enc("request id", escaped_too_long.as_bytes()).is_err(),
            "the escaped request id does not fit one ref component"
        );
        for request in [ascii, escaped_too_long] {
            let operation = operation_id("peer.acme", &request).expect("operation id");
            let key = operation.key();
            let digest = key.rsplit_once('/').expect("two segments").1;
            assert_eq!(digest.len(), 32);
            assert!(
                digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')),
                "the request segment is lowercase hex: {digest}"
            );
            let name = settled_of(&operation).expect("settled ref");
            assert_eq!(
                operation_of(&name, "settled"),
                Some(operation.clone()),
                "the ref answers the operation id it was built from"
            );
        }
    }

    #[test]
    fn a_long_principal_forms_a_valid_operation_id() {
        // 32 bytes escaping to 96 characters, and the 63-byte component maximum: in both cases the
        // qualified id is longer than one ref component, which the whole-id check refused.
        for principal in ["é".repeat(16), "a".repeat(MAX_COMPONENT - 1)] {
            let operation = operation_id(&principal, "req").expect("operation id");
            let key = operation.key();
            assert!(
                key.len() > MAX_COMPONENT,
                "the qualified id exceeds one component: {key}"
            );
            assert_eq!(key.split('/').count(), 2);
            let batch = batch_of(&operation).expect("batch ref");
            assert!(batch.len() <= MAX_REF);
            assert_eq!(operation_of(&batch, "batch"), Some(operation.clone()));
        }
    }

    #[test]
    fn a_staging_credential_round_trips_and_refuses_malformed_input() {
        let commit =
            ObjectId::from_hex(b"0123456789abcdef0123456789abcdef01234567").expect("object id");
        let credential = format!("a-1/{commit}");
        assert_eq!(parse_staging_credential(&credential), Some(("a-1", commit)));
        // Uppercase hex names the same object, so it must resolve to the same ref.
        let uppercase = format!("a-1/{}", "0123456789ABCDEF0123456789ABCDEF01234567");
        assert_eq!(parse_staging_credential(&uppercase), Some(("a-1", commit)));
        // Malformed values answer `None`; none of them may panic.
        for malformed in [
            "",
            "a-1",
            "/0123456789abcdef0123456789abcdef01234567",
            "a-1/0123456789abcdef0123456789abcdef0123456",
            "a-1/0123456789abcdef0123456789abcdef012345678",
            "a-1/zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        ] {
            assert_eq!(parse_staging_credential(malformed), None, "{malformed:?}");
        }
        let at_cap = format!("{}/{}", "a".repeat(MAX_COMPONENT), commit);
        assert!(parse_staging_credential(&at_cap).is_some());
        let over = format!("{}/{}", "a".repeat(MAX_COMPONENT + 1), commit);
        assert_eq!(parse_staging_credential(&over), None);
    }

    #[test]
    fn the_widest_ref_stays_under_the_length_cap() {
        let widest = "?";
        let component =
            enc("collection", widest.repeat(MAX_COMPONENT).as_bytes()).expect("encodable");
        assert_eq!(component.len(), MAX_COMPONENT * 3);
        let head = document_head(&document(
            &widest.repeat(MAX_COMPONENT),
            &widest.repeat(MAX_COMPONENT),
        ))
        .expect("head");
        assert!(head.len() <= MAX_REF);
        assert_eq!(
            head.len(),
            "refs/mindcore/docs/".len() + component.len() + 1 + component.len() + "/head".len()
        );
    }
}
