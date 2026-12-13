//! Request identity shared by the general and Auto-merge MCP adapters.
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const REQUEST_ID: &str = "Use a stable UUID for new requests outside a managed Run. A bare Run-local key works only within a valid managed Run.";

/// A key identifies an operation, never its authority. The caller validates
/// the assigned Run before supplying it as the namespace for bare keys.
pub fn request_uuid(raw: &str, run: impl Into<Option<Uuid>>) -> Option<Uuid> {
    if let Ok(id) = raw.parse() {
        return Some(id);
    }
    let (run, key) = match raw.split_once('/') {
        Some((origin, short)) => (origin.parse().ok()?, short),
        None => (run.into()?, raw),
    };
    if key.is_empty()
        || key.len() > 128
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return None;
    }
    let mut hash = Sha256::new();
    hash.update(b"lvk:mcp:request:v1\0");
    hash.update(run.as_bytes());
    hash.update(key.as_bytes());
    let mut bytes: [u8; 16] = hash.finalize()[..16].try_into().unwrap();
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Some(Uuid::from_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_existing_request_ids_across_connections() {
        let origin = Uuid::nil();
        let another = Uuid::new_v4();
        let short = request_uuid("create.1", origin).unwrap();
        assert_eq!(short.to_string(), "4be6b769-ee57-8716-bdff-f61ae370527e");
        assert_eq!(request_uuid(&short.to_string(), None), Some(short));
        assert_eq!(
            request_uuid(&format!("{origin}/create.1"), another),
            Some(short)
        );
        assert_ne!(request_uuid("create.1", another), Some(short));
        assert!(request_uuid("create.1", None).is_none());
        for invalid in [
            "",
            "bad/key",
            "a b",
            &"a".repeat(129),
            &format!("{origin}/a/b"),
        ] {
            assert!(request_uuid(invalid, origin).is_none());
        }
    }
}
