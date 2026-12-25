//! The v1 standard entry identity: `v1:<enc(scope_id)>:<enc(entry_id)>`.
//!
//! This module is a supported opaque identity helper for the v1 standard entry id. The id is
//! authority-local: it is unique only within one serving runtime, because `scope_id` is the
//! Mind id that runtime's registry names and nothing makes it unique across deployments. It is
//! not an authorization credential — decoding selects a Mind and proves nothing about the
//! caller; the admission and the principal's live grant still decide every read.
//!
//! The grammar has three components and two literal colons. [`encode`] applies the store's one
//! byte map under this wire identity's bounds (`scope_id` 1–255 bytes, local `entry_id` 1–64
//! bytes); the store's 64-byte ref-name bound is a filesystem rule and does not apply here.
//! [`decode`] is strict: it accepts exactly the strings [`encode`] produces, rejects every other
//! shape by name, and never repairs or partially matches a value.

use crate::knowledge::store::{dec, encode_bytes};

/// Prefix of every v1 standard id.
const PREFIX: &str = "v1:";
/// Longest accepted `scope_id`, in bytes.
const MAX_SCOPE_ID: usize = 255;
/// Longest accepted local `entry_id`, in bytes.
const MAX_ENTRY_ID: usize = 64;
/// Longest value [`encode`] can produce: the prefix, both components at their wire width, and
/// the delimiter. A longer prefixed value cannot decode, so it is refused before any component
/// work.
const MAX_ENCODED: usize = PREFIX.len() + MAX_SCOPE_ID * 3 + 1 + MAX_ENTRY_ID * 3;

/// The decoded identity a v1 standard id names.
///
/// This type is a supported opaque identity helper for the v1 standard entry id. The id is
/// authority-local: it is unique only within one serving runtime. It is not an authorization
/// credential — decoding a value selects a Mind and proves nothing about the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandardId {
    /// The Mind id the request's scope names.
    pub scope_id: String,
    /// The entry's local id, as the old cohort spells it.
    pub entry_id: String,
}

/// Why a v1 standard id could not be encoded or decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a v1 id: a bare id, another version prefix, or any other shape.
    Bare,
    /// Starts like a v1 id and fails the component, bound, UTF-8 or canonical-form rule.
    Malformed,
    /// The input has no v1 id: an empty or overlong `scope_id` or local `entry_id`.
    Unencodable,
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Bare => "not a v1 standard entry id",
            Self::Malformed => "malformed v1 standard entry id",
            Self::Unencodable => "the identity cannot be encoded as a v1 standard entry id",
        })
    }
}

impl std::error::Error for Error {}

/// Encode one `(scope_id, entry_id)` pair as its v1 standard id.
///
/// The `scope_id` must be 1 to 255 UTF-8 bytes and the local `entry_id` 1 to 64; every other
/// input answers [`Error::Unencodable`]. The result is 6 bytes at the shortest and 961 at the
/// longest, and it contains no literal `:` beyond the two delimiters.
pub fn encode(scope_id: &str, entry_id: &str) -> Result<String, Error> {
    if scope_id.is_empty()
        || scope_id.len() > MAX_SCOPE_ID
        || entry_id.is_empty()
        || entry_id.len() > MAX_ENTRY_ID
    {
        return Err(Error::Unencodable);
    }
    let mut id = String::with_capacity(PREFIX.len() + scope_id.len() * 3 + 1 + entry_id.len() * 3);
    id.push_str(PREFIX);
    id.push_str(&encode_bytes(scope_id.as_bytes()));
    id.push(':');
    id.push_str(&encode_bytes(entry_id.as_bytes()));
    Ok(id)
}

/// Decode a v1 standard id into its `(scope_id, local entry_id)` pair.
///
/// Strict: the value is accepted if and only if it is [`encode`]'s output for some pair. A value
/// without the `v1:` prefix is [`Error::Bare`]; a value that starts like a v1 id and fails a
/// component, bound, UTF-8 or canonical-form rule is [`Error::Malformed`].
pub fn decode(value: &str) -> Result<StandardId, Error> {
    let Some(rest) = value.strip_prefix(PREFIX) else {
        return Err(Error::Bare);
    };
    if value.len() > MAX_ENCODED {
        return Err(Error::Malformed);
    }
    let mut components = rest.split(':');
    let (Some(scope), Some(entry), None) =
        (components.next(), components.next(), components.next())
    else {
        return Err(Error::Malformed);
    };
    let scope_bytes = decode_component(scope, MAX_SCOPE_ID)?;
    let entry_bytes = decode_component(entry, MAX_ENTRY_ID)?;
    let scope_id = String::from_utf8(scope_bytes).map_err(|_| Error::Malformed)?;
    let entry_id = String::from_utf8(entry_bytes).map_err(|_| Error::Malformed)?;
    // Rule 4: re-encoding must reproduce each component byte for byte. `dec` is total, so this
    // check — not `dec` — is what rejects lowercase hex, a non-shortest escape and every other
    // non-canonical spelling.
    if encode_bytes(scope_id.as_bytes()) != scope || encode_bytes(entry_id.as_bytes()) != entry {
        return Err(Error::Malformed);
    }
    Ok(StandardId { scope_id, entry_id })
}

/// Decode one component after checking its alphabet, escape grammar and wire bound.
fn decode_component(value: &str, max: usize) -> Result<Vec<u8>, Error> {
    if value.is_empty() {
        return Err(Error::Malformed);
    }
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => index += 1,
            b'%' => {
                if index + 2 >= bytes.len()
                    || !is_upper_hex(bytes[index + 1])
                    || !is_upper_hex(bytes[index + 2])
                {
                    return Err(Error::Malformed);
                }
                index += 3;
            }
            _ => return Err(Error::Malformed),
        }
    }
    let decoded = dec(value);
    if decoded.is_empty() || decoded.len() > max {
        return Err(Error::Malformed);
    }
    Ok(decoded)
}

fn is_upper_hex(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'A'..=b'F')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// V25's examples.
    #[test]
    fn the_v25_examples_encode_and_decode() {
        assert_eq!(encode("m", "d").expect("encodable"), "v1:m:d");
        assert_eq!(
            encode("mind:contract", "Doc").expect("encodable"),
            "v1:mind%3Acontract:%44oc"
        );
        assert_eq!(
            encode("a", "知识").expect("encodable"),
            "v1:a:%E7%9F%A5%E8%AF%86"
        );
        assert_eq!(
            decode("v1:mind%3Acontract:%44oc").expect("canonical"),
            StandardId {
                scope_id: "mind:contract".to_owned(),
                entry_id: "Doc".to_owned(),
            }
        );
        assert_eq!(
            decode("v1:a:%E7%9F%A5%E8%AF%86").expect("canonical"),
            StandardId {
                scope_id: "a".to_owned(),
                entry_id: "知识".to_owned(),
            }
        );
    }

    /// Every byte value has exactly one map spelling, and the map is reversible byte for byte.
    #[test]
    fn every_byte_value_uses_one_reversible_spelling() {
        for byte in 0u8..=255 {
            let encoded = encode_bytes(&[byte]);
            let expected = match byte {
                b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => (byte as char).to_string(),
                _ => format!("%{byte:02X}"),
            };
            assert_eq!(encoded, expected, "byte {byte:#04x}");
            assert_eq!(dec(&encoded), vec![byte], "byte {byte:#04x} decodes");
        }
    }

    /// The shortest and longest ids, with their exact lengths and canonical round trips.
    #[test]
    fn the_id_span_is_six_to_961_bytes() {
        let shortest = encode("a", "b").expect("encodable");
        assert_eq!(shortest, "v1:a:b");
        assert_eq!(shortest.len(), 6);

        let scope = "!".repeat(MAX_SCOPE_ID);
        let entry = "!".repeat(MAX_ENTRY_ID);
        let longest = encode(&scope, &entry).expect("encodable");
        assert_eq!(longest.len(), 3 + 3 * MAX_SCOPE_ID + 1 + 3 * MAX_ENTRY_ID);
        assert_eq!(longest.len(), 961);
        assert_eq!(
            longest,
            format!(
                "v1:{}:{}",
                "%21".repeat(MAX_SCOPE_ID),
                "%21".repeat(MAX_ENTRY_ID)
            )
        );
        assert_eq!(
            decode(&longest).expect("canonical"),
            StandardId {
                scope_id: scope,
                entry_id: entry,
            }
        );
    }

    /// The wire bounds are the identity's own: 255/64 encode, 256/65 do not.
    #[test]
    fn the_wire_bounds_refuse_only_the_overlong_side() {
        assert!(encode(&"a".repeat(MAX_SCOPE_ID), &"b".repeat(MAX_ENTRY_ID)).is_ok());
        assert_eq!(
            encode(&"a".repeat(MAX_SCOPE_ID + 1), "b"),
            Err(Error::Unencodable)
        );
        assert_eq!(
            encode("a", &"b".repeat(MAX_ENTRY_ID + 1)),
            Err(Error::Unencodable)
        );
        assert_eq!(encode("", "b"), Err(Error::Unencodable));
        assert_eq!(encode("a", ""), Err(Error::Unencodable));
    }

    /// Every non-canonical or malformed form is refused by its own class.
    #[test]
    fn decode_accepts_only_canonical_re_encodable_input() {
        for bare in ["m:d", "v2:m:d", "", "V1:m:d"] {
            assert_eq!(decode(bare), Err(Error::Bare), "{bare:?}");
        }
        for malformed in [
            "v1:", "v1:m", "v1::d", "v1:m:", "v1:m:d:e", "v1:M:d", "v1:m:%2f", "v1:m:%61",
            "v1:m:%", "v1:m:%A", "v1:m:%GG", "v1:m:%FF", "v1:m:d%",
        ] {
            assert_eq!(decode(malformed), Err(Error::Malformed), "{malformed:?}");
        }
        let overlong_scope = format!("v1:{}:d", "%00".repeat(MAX_SCOPE_ID + 1));
        assert_eq!(decode(&overlong_scope), Err(Error::Malformed));
        let overlong_entry = format!("v1:m:{}", "%00".repeat(MAX_ENTRY_ID + 1));
        assert_eq!(decode(&overlong_entry), Err(Error::Malformed));
        assert_eq!(decode("v1:m:%00"), {
            Ok(StandardId {
                scope_id: "m".to_owned(),
                entry_id: "\u{0}".to_owned(),
            })
        });
    }

    /// A prefixed value longer than an id can ever be is refused before any component work; the
    /// absent-prefix `Bare` answer still wins over the length check.
    #[test]
    fn an_overlength_value_is_malformed_only_after_the_prefix() {
        let bare = "x".repeat(MAX_ENCODED + 1);
        assert_eq!(decode(&bare), Err(Error::Bare));

        let prefixed = format!("v1:{}", "a".repeat(MAX_ENCODED));
        assert!(prefixed.len() > MAX_ENCODED);
        assert_eq!(decode(&prefixed), Err(Error::Malformed));

        let longest =
            encode(&"!".repeat(MAX_SCOPE_ID), &"!".repeat(MAX_ENTRY_ID)).expect("encodable");
        assert_eq!(longest.len(), MAX_ENCODED);
        assert!(decode(&longest).is_ok(), "the bound itself still decodes");
    }

    /// Scope and entry round trips, including the bytes the map must escape.
    #[test]
    fn scope_and_entry_round_trip() {
        let long_scope = "s".repeat(MAX_SCOPE_ID);
        let long_entry = "e".repeat(MAX_ENTRY_ID);
        let scopes = [
            "m",
            "mind:contract",
            "a%z",
            "知识",
            "\u{0}",
            "Upper",
            "a b",
            "!",
            long_scope.as_str(),
        ];
        let entries = [
            "d",
            "Doc",
            "知识",
            "a:b",
            "%",
            "\u{0}",
            "a b",
            "!",
            long_entry.as_str(),
        ];
        for scope in scopes {
            for entry in entries {
                let encoded = encode(scope, entry).expect("encodable");
                assert_eq!(
                    decode(&encoded).expect("canonical"),
                    StandardId {
                        scope_id: scope.to_owned(),
                        entry_id: entry.to_owned(),
                    },
                    "{scope:?} {entry:?}"
                );
            }
        }
    }
}
