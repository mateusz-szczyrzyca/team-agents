//! The security role is part of the persisted role vocabulary.

use crate::kinds::Role;

#[test]
fn security_is_a_role_keyword() {
    assert_eq!(
        Role::ALL
            .iter()
            .find(|role| role.as_str() == "security")
            .map(|role| role.as_str()),
        Some("security")
    );
}
