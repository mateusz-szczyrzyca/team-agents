//! Credential generation with deterministic entropy and failures.

use super::*;

#[test]
fn generation_encodes_every_random_byte_as_lowercase_hex() {
    let token = generate_with(|bytes| {
        for (byte, value) in bytes.iter_mut().zip(0_u8..) {
            *byte = value;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        token.expose(),
        "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
    );
    // Keeping the system factory's type checked needs no nondeterministic entropy in the test.
    let _: agent_runtime::control_tokens::TokenFactory = generate;
}

#[test]
fn generation_preserves_an_entropy_failure_without_a_credential() {
    let error = generate_with(|_| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))).unwrap_err();
    assert!(matches!(error, TokenError::Generate { source } if source.kind() == std::io::ErrorKind::PermissionDenied));
}
