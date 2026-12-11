//! Credential comparison handles every byte without ordinary string equality.

use agent_core::protocol::ControlToken;

#[test]
fn authentication_compares_complete_credentials_and_public_lengths() {
    for text in ["", "a", "żółw", "\0\0", &"a".repeat(64)] {
        let expected = ControlToken::new(text.to_owned());
        assert!(expected.authenticates(&ControlToken::new(text.to_owned())));
        let longer = ControlToken::new(format!("{text}a"));
        assert!(!expected.authenticates(&longer));
        assert!(!longer.authenticates(&expected));
    }
    let expected = ControlToken::new("a".repeat(64));
    for position in 0..64 {
        let mut bytes = vec![b'a'; 64];
        bytes[position] = b'b';
        let different = ControlToken::new(String::from_utf8(bytes).unwrap());
        assert!(!expected.authenticates(&different), "byte {position}");
        assert!(!different.authenticates(&expected), "byte {position}");
    }
    assert!(!ControlToken::new("ż".to_owned()).authenticates(&ControlToken::new("ź".to_owned())));
    assert!(!ControlToken::new("a\0".to_owned()).authenticates(&ControlToken::new("a".to_owned())));
}
