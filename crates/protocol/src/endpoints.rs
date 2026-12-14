//! Network destination and long-lived device identity are separate concerns.
pub const HOST: &str = "gdeskapi.gblg.fun";
pub const COORDINATOR: &str = "wss://gdeskapi.gblg.fun";

// This exact string is part of existing desktop grouping hashes and
// persisted identity records. Keep it stable; it is not a network fallback.
const LEGACY_STOCK_COORDINATOR: &str = "wss://udphole.gblg.fun";

pub fn canonical_coordinator(url: &str) -> &str {
    if url == LEGACY_STOCK_COORDINATOR {
        COORDINATOR
    } else {
        url
    }
}

pub fn identity_namespace(url: &str) -> &str {
    if canonical_coordinator(url) == COORDINATOR {
        LEGACY_STOCK_COORDINATOR
    } else {
        url
    }
}

pub fn same_identity_namespace(saved: &str, current: &str) -> bool {
    identity_namespace(saved) == identity_namespace(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_old_builtin_endpoint_uses_the_alias() {
        assert_eq!(canonical_coordinator(LEGACY_STOCK_COORDINATOR), COORDINATOR);
        assert_eq!(canonical_coordinator(COORDINATOR), COORDINATOR);
        for custom in [
            "wss://udphole.gblg.fun:9443",
            "wss://udphole.gblg.fun/path",
            "wss://udphole.gblg.fun/",
            "wss://udphole.gblg.fun.example.test",
            "wss://gdeskapi.gblg.fun.example.test",
            "ws://udphole.gblg.fun",
            "wss://custom.example.test",
        ] {
            assert_eq!(canonical_coordinator(custom), custom);
            assert_eq!(identity_namespace(custom), custom);
            assert!(!same_identity_namespace(custom, COORDINATOR));
        }
    }

    #[test]
    fn stock_device_registration_is_unchanged_and_rollback_records_remain_valid() {
        assert_eq!(identity_namespace(COORDINATOR), LEGACY_STOCK_COORDINATOR);
        assert_eq!(
            identity_namespace(LEGACY_STOCK_COORDINATOR),
            LEGACY_STOCK_COORDINATOR
        );
        assert!(same_identity_namespace(
            LEGACY_STOCK_COORDINATOR,
            COORDINATOR
        ));
        assert!(same_identity_namespace(
            COORDINATOR,
            LEGACY_STOCK_COORDINATOR
        ));
        assert_eq!(format!("wss://{HOST}"), COORDINATOR);
        let key = ed25519_dalek::SigningKey::from_bytes(&[0x4a; 32]);
        let public_id_before = hex::encode(key.verifying_key());
        let name = "example device";
        let challenge = "migration fixture";
        let sig = crate::sign(&key, &format!("udphole/1/{challenge}/{name}"));
        crate::verify(
            &public_id_before,
            &format!("udphole/1/{challenge}/{name}"),
            &sig,
        )
        .unwrap();
    }
}
