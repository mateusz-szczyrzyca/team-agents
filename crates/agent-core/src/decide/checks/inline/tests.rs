use super::*;

#[test]
fn returns_none_for_empty_and_non_test_files() {
    assert_eq!(inline_tests_start(""), None);
    assert_eq!(inline_tests_start("pub fn f() -> u32 {\n    42\n}\n"), None);
}

#[test]
fn finds_cfg_test_followed_directly_by_mod_tests_block() {
    let source = "pub fn f() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn it_works() {}\n}\n";

    assert_eq!(inline_tests_start(source), Some(3));
}

#[test]
fn skips_blank_lines_and_attributes_between_cfg_test_and_mod() {
    let source = concat!(
        "pub fn f() {}\n",
        "#[cfg(test)]\n",
        "\n",
        "#[allow(clippy::unwrap_used)]\n",
        "mod tests {\n",
        "}\n",
    );

    assert_eq!(inline_tests_start(source), Some(2));
}

#[test]
fn accepts_pub_and_pub_crate_mod_declarations() {
    let pub_crate = "fn f() {}\n#[cfg(test)]\npub(crate) mod tests {\n}\n";
    let pub_mod = "fn f() {}\n#[cfg(test)]\npub mod tests {\n}\n";

    assert_eq!(inline_tests_start(pub_crate), Some(2));
    assert_eq!(inline_tests_start(pub_mod), Some(2));
}

#[test]
fn ignores_indented_cfg_test() {
    let source = "fn f() {\n    #[cfg(test)]\n    mod tests {\n    }\n}\n";

    assert_eq!(inline_tests_start(source), None);
}

#[test]
fn ignores_cfg_test_not_followed_by_inline_mod_block() {
    let helper = "fn f() {}\n#[cfg(test)]\nfn helper() {}\n";
    let external = "fn f() {}\n#[cfg(test)]\nmod tests;\n";

    assert_eq!(inline_tests_start(helper), None);
    assert_eq!(inline_tests_start(external), None);
}

#[test]
fn returns_first_block_when_multiple_cfg_test_modules_exist() {
    let source = concat!(
        "/// Zażółć gęślą jaźń.\n",
        "#[cfg(test)]\n",
        "mod first {\n",
        "}\n",
        "#[cfg(test)]\n",
        "mod second {\n",
        "}\n",
    );

    assert_eq!(inline_tests_start(source), Some(2));
}
