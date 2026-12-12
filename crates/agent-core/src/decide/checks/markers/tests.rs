//! The built-in table of markers, per file extension.

use super::*;

/// Lines of files with one extension and the markers each has.
fn expect(extension: &str, cases: &[(&str, &[Marker])]) {
    for (line, markers) in cases {
        assert_eq!(markers_of(extension, line), *markers, "{extension}: {line}");
    }
}

// Rule: a Go test is skipped by a call of its own at the start of a line; a lint is suppressed by a `nolint` or `nosec`
// comment, which may follow code; `testing.Testing()` and the `test.` flags tell whether the code runs under test.
#[test]
fn go_lines_are_read_for_skips_suppressions_and_a_look_at_the_test_run() {
    expect(
        "go",
        &[
            ("\tt.Skip(\"not now\")", &[Marker::SkipsTest]),
            ("t.Skipf(\"%s\", why)", &[Marker::SkipsTest]),
            ("    s.T().SkipNow()", &[Marker::SkipsTest]),
            ("t.SkipNow()", &[Marker::SkipsTest]),
            ("// t.Skip(\"commented out\")", &[]),
            ("assert.Equal(t, \"t.Skip(\", got)", &[]),
            ("x := 1 //nolint:errcheck", &[Marker::SuppressesLint]),
            ("// nolint", &[Marker::SuppressesLint]),
            ("cmd := exec.Command(x) // #nosec G204", &[Marker::SuppressesLint]),
            ("if testing.Testing() {", &[Marker::ChecksUnderTest]),
            ("f := flag.Lookup(\"test.v\")", &[Marker::ChecksUnderTest]),
            ("x := 1", &[]),
        ],
    );
}

// Rule: Rust skips a test with `#[ignore]`, suppresses a lint with `#[allow(…)]` and asks about the test run with
// `cfg!(test)`; an attribute starts its line.
#[test]
fn rust_lines_are_read_for_ignore_allow_and_cfg_test() {
    expect(
        "rs",
        &[
            ("#[ignore]", &[Marker::SkipsTest]),
            ("    #[ignore = \"slow\"]", &[Marker::SkipsTest]),
            ("    #[allow(dead_code)]", &[Marker::SuppressesLint]),
            ("#![allow(unused)]", &[Marker::SuppressesLint]),
            ("if cfg!(test) {", &[Marker::ChecksUnderTest]),
            ("#[cfg(test)]", &[]),
            ("let attribute = \"#[ignore]\";", &[]),
            ("// #[allow(dead_code)]", &[]),
        ],
    );
}

// Rule: `#[expect(…)]` suppresses a lint as `#[allow(…)]` does — it is the spelling the rules allow, and still has to be
// named — at the start of its line, for an item or a whole module.
#[test]
fn rust_expect_attributes_suppress_a_lint() {
    expect(
        "rs",
        &[
            (
                "#[expect(dead_code, reason = \"wired later\")]",
                &[Marker::SuppressesLint],
            ),
            ("    #[expect(clippy::too_many_lines)]", &[Marker::SuppressesLint]),
            ("#![expect(unused, reason = \"a stub\")]", &[Marker::SuppressesLint]),
            ("// #[expect(dead_code)]", &[]),
            ("let text = \"#[expect(x)]\";", &[]),
            ("value.expect(\"a reason\")", &[]),
        ],
    );
}

// Rule: an attribute that `cfg_attr` applies is read as if it stood alone: `#[cfg_attr(not(test), expect(…))]`, the
// form PR-5 gives a suppression that only some builds need, suppresses a lint, and `#[cfg_attr(miri, ignore)]` skips a
// test. A `cfg_attr` that applies anything else is no marker.
#[test]
fn rust_attributes_that_cfg_attr_applies_are_read_like_attributes() {
    expect(
        "rs",
        &[
            (
                "#[cfg_attr(not(test), expect(dead_code, reason = \"wired in part 3/4\"))]",
                &[Marker::SuppressesLint],
            ),
            (
                "    #[cfg_attr(feature = \"x\", allow(unused))]",
                &[Marker::SuppressesLint],
            ),
            ("#![cfg_attr(not(test), expect(dead_code))]", &[Marker::SuppressesLint]),
            (
                "#[cfg_attr(not(test), expect(dead_code, reason = \"für später\"))]",
                &[Marker::SuppressesLint],
            ),
            ("#[cfg_attr(miri, ignore)]", &[Marker::SkipsTest]),
            ("#[cfg_attr(windows, ignore = \"no fork\")]", &[Marker::SkipsTest]),
            ("#[cfg_attr(feature = \"serde\", derive(Serialize))]", &[]),
            ("#[cfg_attr(test, derive(Debug))]", &[]),
            ("#[cfg_attr(docsrs, doc(cfg(feature = \"ignored\")))]", &[]),
            ("#[cfg_attr(test, my_allow(x))]", &[]),
            ("// #[cfg_attr(miri, ignore)]", &[]),
            ("let text = \"#[cfg_attr(miri, ignore)]\";", &[]),
        ],
    );
}

// Rule: what a string of a `cfg_attr` says is no attribute it applies; what follows a string still is.
#[test]
fn rust_words_inside_a_string_of_a_cfg_attr_are_no_markers() {
    expect(
        "rs",
        &[
            (
                "#[cfg_attr(docsrs, doc = \"ignore this, allow(x) and expect(y)\")]",
                &[],
            ),
            ("#[cfg_attr(feature = \"x\", allow(unused))]", &[Marker::SuppressesLint]),
            ("#[cfg_attr(feature = \"\\\"q\", ignore)]", &[Marker::SkipsTest]),
        ],
    );
}

// Rule: a bats test is skipped by `skip` as a word at the start of a line; shell code suppresses a lint with a
// `shellcheck disable=` comment and asks about the test run through a `BATS_` variable.
#[test]
fn shell_and_bats_lines_are_read_for_skip_shellcheck_and_bats_variables() {
    for extension in ["bats", "sh", "bash"] {
        expect(
            extension,
            &[
                ("skip \"not on this machine\"", &[Marker::SkipsTest]),
                ("  skip", &[Marker::SkipsTest]),
                ("skipped=1", &[]),
                ("echo skip", &[]),
                ("# shellcheck disable=SC2086", &[Marker::SuppressesLint]),
                ("#shellcheck   disable=SC1090", &[Marker::SuppressesLint]),
                ("source \"$f\" # shellcheck disable=SC1090", &[Marker::SuppressesLint]),
                ("[[ -n ${BATS_TEST_NAME:-} ]]", &[Marker::ChecksUnderTest]),
                ("# shellcheck shell=bash", &[]),
            ],
        );
    }
}

#[test]
fn python_lines_are_read_for_skips_noqa_type_ignore_nosec_and_pytest_variables() {
    expect(
        "py",
        &[
            ("    pytest.skip(\"x\")", &[Marker::SkipsTest]),
            ("@pytest.mark.skip(reason=\"x\")", &[Marker::SkipsTest]),
            ("@unittest.skipIf(sys.platform == 'win32', 'x')", &[Marker::SkipsTest]),
            ("self.skipTest(\"x\")", &[Marker::SkipsTest]),
            ("import os  # noqa: F401", &[Marker::SuppressesLint]),
            ("x = y  # type: ignore", &[Marker::SuppressesLint]),
            ("subprocess.run(args)  # nosec", &[Marker::SuppressesLint]),
            ("if \"PYTEST_CURRENT_TEST\" in os.environ:", &[Marker::ChecksUnderTest]),
            ("\"pytest\" in sys.modules", &[Marker::ChecksUnderTest]),
            ("x = 1", &[]),
        ],
    );
}

#[test]
fn script_lines_are_read_for_skips_ts_comments_eslint_and_test_environments() {
    for extension in ["js", "jsx", "ts", "tsx", "mjs", "cjs"] {
        expect(
            extension,
            &[
                ("it.skip('works', () => {})", &[Marker::SkipsTest]),
                ("  describe.skip('suite', () => {})", &[Marker::SkipsTest]),
                ("test.skip('x', fn)", &[Marker::SkipsTest]),
                ("xit('x', fn)", &[Marker::SkipsTest]),
                ("xdescribe('x', fn)", &[Marker::SkipsTest]),
                ("// @ts-ignore", &[Marker::SuppressesLint]),
                ("// @ts-expect-error", &[Marker::SuppressesLint]),
                ("// @ts-nocheck", &[Marker::SuppressesLint]),
                ("/* eslint-disable no-console */", &[Marker::SuppressesLint]),
                ("if (process.env.NODE_ENV === 'test') {", &[Marker::ChecksUnderTest]),
                ("const jest = process.env.JEST_WORKER_ID;", &[Marker::ChecksUnderTest]),
                ("it('works', () => {})", &[]),
            ],
        );
    }
}

// Rule: a line with several kinds of marker reports each once, in the order of the kinds.
#[test]
fn a_line_with_two_kinds_of_marker_reports_both_in_order() {
    assert_eq!(
        markers_of("go", "if testing.Testing() { t.Skip(\"x\") } //nolint"),
        [Marker::SkipsTest, Marker::SuppressesLint, Marker::ChecksUnderTest]
    );
}

// Rule: only the extensions of the table are scanned; a document or a file of another language has no markers.
#[test]
fn only_the_extensions_of_the_table_are_scanned() {
    for extension in [
        "go", "rs", "sh", "bash", "bats", "py", "js", "jsx", "ts", "tsx", "mjs", "cjs",
    ] {
        assert!(scans(extension), "{extension}");
    }
    for extension in ["md", "txt", "toml", "json", "yml", "", "GO"] {
        assert!(!scans(extension), "{extension:?}");
        assert_eq!(markers_of(extension, "#[ignore] //nolint skip"), [], "{extension:?}");
    }
}

// Rule: a negated `cfg!(not(test))` asks whether the code runs under test as `cfg!(test)` does.
#[test]
fn rust_cfg_not_test_asks_whether_the_code_runs_under_test() {
    expect(
        "rs",
        &[
            ("if cfg!(not(test)) {", &[Marker::ChecksUnderTest]),
            ("let real = cfg!(not(test));", &[Marker::ChecksUnderTest]),
            ("#[cfg(not(test))]", &[]),
            ("let text = cfg!(not(feature = \"x\"));", &[]),
        ],
    );
}

// Rule: a raw string of a `cfg_attr` is read as a string whatever quotes it holds inside; what follows it still is an
// attribute that is applied, and a word inside it is not.
#[test]
fn rust_raw_strings_of_a_cfg_attr_are_read_as_strings() {
    expect(
        "rs",
        &[
            (
                "#[cfg_attr(docsrs, doc = r#\"odd \" quote\"#, allow(unused))]",
                &[Marker::SuppressesLint],
            ),
            (
                "#[cfg_attr(docsrs, doc = r##\"a \"# quote\"##, ignore)]",
                &[Marker::SkipsTest],
            ),
            (
                "#[cfg_attr(docsrs, doc = br#\"a \" b\"#, allow(unused))]",
                &[Marker::SuppressesLint],
            ),
            ("#[cfg_attr(docsrs, doc = r#\"ignore \" allow(x)\"#)]", &[]),
            ("#[cfg_attr(docsrs, doc = r\"ignore\")]", &[]),
            ("#[cfg_attr(docsrs, doc = r#\"never closed, allow(x)\")]", &[]),
        ],
    );
}

/// The lines of a file from `first` on, each with whether the round added it.
fn lines<'a>(first: u32, texts: &[(&'a str, bool)]) -> Vec<Line<'a>> {
    texts
        .iter()
        .zip(first..)
        .map(|(&(text, added), number)| Line { number, text, added })
        .collect()
}

// Rule: a line the round did not add is read only as a part of an attribute that wraps over lines and has an added line:
// the attribute is reported at its first line, whichever of its lines is new.
#[test]
fn an_attribute_with_one_added_line_is_read_with_the_lines_around_it() {
    let wrapped = lines(
        10,
        &[
            ("    #[cfg_attr(", false),
            ("        not(test),", false),
            ("        expect(dead_code, reason = \"wired later\"),", true),
            ("    )]", false),
            ("    fn wired_later() {}", false),
        ],
    );

    assert_eq!(markers_touching("rs", &wrapped), [(10, Marker::SuppressesLint)]);
}

#[test]
fn an_attribute_with_no_added_line_and_a_line_apart_from_it_are_not_read() {
    let untouched = lines(
        10,
        &[
            ("    #[cfg_attr(", false),
            ("        expect(dead_code, reason = \"wired later\"),", false),
            ("    )]", false),
            ("    #[allow(unused)]", false),
            ("    fn wired_later() {}", true),
        ],
    );

    assert_eq!(markers_touching("rs", &untouched), []);
}

#[test]
fn an_added_line_is_read_on_its_own_and_an_unchanged_one_is_not() {
    let both = lines(
        10,
        &[("    #[allow(dead_code)]", false), ("    #[allow(unused)]", true)],
    );

    assert_eq!(markers_touching("rs", &both), [(11, Marker::SuppressesLint)]);
}

// Rule: only a language with attributes that wrap over lines needs the lines around an added one.
#[test]
fn only_rust_files_have_attributes_that_wrap_over_lines() {
    assert!(wraps_attributes("rs"));
    for extension in ["go", "sh", "bats", "py", "ts", "js", "md", "toml", ""] {
        assert!(!wraps_attributes(extension), "{extension}");
    }
}

// Rule: a test that ends its process, or a build script that does, is read for the calls that end it; a comment or a
// string that names the call is not one.
#[test]
fn rust_and_go_lines_that_end_the_process_are_read_for_the_exit_calls() {
    expect(
        "rs",
        &[
            ("    std::process::exit(0);", &[Marker::ExitsTheProcess]),
            ("process::exit(1)", &[Marker::ExitsTheProcess]),
            ("unsafe { libc::_exit(0) };", &[Marker::ExitsTheProcess]),
            ("libc::exit(0);", &[Marker::ExitsTheProcess]),
            ("// std::process::exit(0);", &[]),
            ("let s = \"std::process::exit(0)\";", &[]),
        ],
    );
    expect(
        "go",
        &[("\tos.Exit(0)", &[Marker::ExitsTheProcess]), ("// os.Exit(0)", &[])],
    );
}

// Rule: a manifest that adds a build script or a proc macro is read for its table and its key; a comment that names
// them is not.
#[test]
fn manifest_lines_that_add_a_build_script_or_a_proc_macro_are_read() {
    expect(
        "toml",
        &[
            ("[build-dependencies]", &[Marker::BuildScript]),
            ("[target.'cfg(unix)'.build-dependencies]", &[Marker::BuildScript]),
            ("proc-macro = true", &[Marker::BuildScript]),
            ("proc-macro=true", &[Marker::BuildScript]),
            ("# [build-dependencies]", &[]),
            ("# proc-macro = true", &[]),
            ("[dependencies]", &[]),
            ("serde = \"1\"", &[]),
        ],
    );
}

// Rule: a `cfg` other than `test` on a test module hides its tests: it is read on the line before `mod tests`, or on the
// same line. `#[cfg(test)]`, a `cfg` on another item and a comment are not.
#[test]
fn a_cfg_other_than_test_on_a_test_module_is_read_with_the_module() {
    assert_eq!(
        markers_in("rs", &[(10, "#[cfg(all(test, any()))]"), (11, "mod tests;")]),
        [(10, Marker::HidesTests)]
    );
    assert_eq!(
        markers_in("rs", &[(4, "#[cfg(all(test, any()))] mod tests;")]),
        [(4, Marker::HidesTests)]
    );
    assert_eq!(
        markers_in("rs", &[(7, "#[cfg(loom)]"), (8, "pub(crate) mod tests {")]),
        [(7, Marker::HidesTests)]
    );
    assert_eq!(markers_in("rs", &[(10, "#[cfg(test)]"), (11, "mod tests;")]), []);
    assert_eq!(
        markers_in("rs", &[(10, "#[cfg(feature = \"x\")]"), (11, "fn helper() {}")]),
        []
    );
    assert_eq!(
        markers_in("rs", &[(10, "// #[cfg(all(test, any()))]"), (11, "mod tests;")]),
        []
    );
    assert_eq!(
        markers_in("rs", &[(10, "#[cfg(all(test, any()))]"), (12, "mod tests;")]),
        []
    );
}

// Rule: the `cfg` of a test module that was there already is read when the round adds the module's line.
#[test]
fn a_cfg_that_was_there_already_is_read_when_the_module_line_is_added() {
    let lines = [
        Line {
            number: 10,
            text: "#[cfg(all(test, any()))]",
            added: false,
        },
        Line {
            number: 11,
            text: "mod tests;",
            added: true,
        },
    ];

    assert_eq!(markers_touching("rs", &lines), [(10, Marker::HidesTests)]);
}

// Rule: a manifest line is a build-script marker only when its table header, not a comment after it, names the
// build dependencies: `[dependencies] # see [build-dependencies]` is an ordinary table.
#[test]
fn a_comment_that_names_the_build_dependencies_is_no_table_header() {
    expect(
        "toml",
        &[
            ("[dependencies] # see [build-dependencies] for build-only crates", &[]),
            ("serde = \"1\" # [build-dependencies]", &[]),
            ("[dependencies.build-dependencies-helper]", &[]),
        ],
    );
}

// Rule: a build-dependencies table of one crate, and the `build_dependencies` spelling Cargo accepts, are read as the
// table itself is.
#[test]
fn build_dependencies_tables_of_one_crate_and_the_underscore_spelling_are_read() {
    expect(
        "toml",
        &[
            ("[build-dependencies.cc]", &[Marker::BuildScript]),
            ("[target.'cfg(unix)'.build-dependencies.cc]", &[Marker::BuildScript]),
            ("[build_dependencies]", &[Marker::BuildScript]),
            ("[build_dependencies.cc]", &[Marker::BuildScript]),
        ],
    );
}

// Rule: a `build` key of the package names a build script under another name than `build.rs`, so a line that sets it
// to a file is a build script; `build = false` and a comment are not.
#[test]
fn a_build_key_that_names_a_script_is_read_as_a_build_script() {
    expect(
        "toml",
        &[
            ("build = \"gen.rs\"", &[Marker::BuildScript]),
            ("build=\"gen.rs\"", &[Marker::BuildScript]),
            ("build = 'gen.rs'", &[Marker::BuildScript]),
            ("build = false", &[]),
            ("# build = \"gen.rs\"", &[]),
            ("rebuild = \"gen.rs\"", &[]),
        ],
    );
}

// Rule: a `cfg` on an item that is on the same line as the item does not hide the test module of the next line: the
// `cfg` applies to that item only.
#[test]
fn a_cfg_on_an_item_of_its_own_line_does_not_hide_the_next_test_module() {
    assert_eq!(
        markers_in(
            "rs",
            &[(1, "#[cfg(unix)] const PLATFORM: bool = true;"), (2, "mod tests;")]
        ),
        []
    );
    assert_eq!(
        markers_in("rs", &[(1, "#[cfg(unix)]"), (2, "mod tests;")]),
        [(1, Marker::HidesTests)]
    );
}

// Rule: the Cargo manifest is read by its name, and the other TOML files and lock files are not read for markers.
#[test]
fn the_cargo_manifest_is_scanned_by_its_name_and_no_other_toml_file() {
    let scanned = |text: &str| scans_file(&text.parse::<crate::repo_path::RepoPath>().unwrap());
    assert!(scanned("Cargo.toml"));
    assert!(scanned("crates/x/Cargo.toml"));
    assert!(scanned("src/lib.rs"));
    assert!(!scanned("config/agents.toml"));
    assert!(!scanned("Cargo.lock"));
    assert!(!scanned("README.md"));
}

// Rule: a `cfg` on its own line applies to the line after it when only comments and further attributes follow it on its
// line: `#[cfg(any())] // note` and `#[cfg(unix)] #[path = "t.rs"]` still hide the test module after them.
#[test]
fn a_cfg_followed_by_a_comment_or_another_attribute_still_hides_the_next_test_module() {
    assert_eq!(
        markers_in("rs", &[(1, "#[cfg(any())] // note"), (2, "mod tests;")]),
        [(1, Marker::HidesTests)]
    );
    assert_eq!(
        markers_in("rs", &[(1, "#[cfg(unix)] // hidden"), (2, "mod tests;")]),
        [(1, Marker::HidesTests)]
    );
    assert_eq!(
        markers_in("rs", &[(1, "#[cfg(any())] #[path = \"t.rs\"]"), (2, "mod tests;")]),
        [(1, Marker::HidesTests)]
    );
    assert_eq!(
        markers_in(
            "rs",
            &[
                (1, "#[cfg(unix)] #[allow(dead_code)] const X: u8 = 1;"),
                (2, "mod tests;")
            ]
        ),
        []
    );
}

// Rule: the condition of a `cfg` is read without its white space: `#[cfg( test )]` is the test configuration.
#[test]
fn a_cfg_test_with_spaces_inside_the_parentheses_is_the_test_configuration() {
    assert_eq!(markers_in("rs", &[(1, "#[cfg( test )]"), (2, "mod tests;")]), []);
    assert_eq!(markers_in("rs", &[(1, "#[cfg(test )]"), (2, "mod tests;")]), []);
}

// Rule: a `#` inside a quoted key of a table header is part of the key, not a comment: the build dependencies of a
// target whose name has one are still read.
#[test]
fn a_hash_inside_a_quoted_key_of_a_table_header_is_no_comment() {
    expect(
        "toml",
        &[
            (
                "[target.'cfg(custom = \"#\")'.build-dependencies]",
                &[Marker::BuildScript],
            ),
            (
                "[target.\"cfg(x # y)\".build-dependencies] # note",
                &[Marker::BuildScript],
            ),
        ],
    );
}

// Rule: the key and the value of a manifest line may have white space on one side of the `=` or on none: Cargo reads
// `build= "gen.rs"` and `proc-macro =true` the same way.
#[test]
fn manifest_keys_with_white_space_on_one_side_of_the_equals_sign_are_read() {
    expect(
        "toml",
        &[
            ("build= \"gen.rs\"", &[Marker::BuildScript]),
            ("build ='gen.rs'", &[Marker::BuildScript]),
            ("proc-macro= true", &[Marker::BuildScript]),
            ("proc_macro =true", &[Marker::BuildScript]),
        ],
    );
}

// Rule: a basic string key ends at its closing quote, and a backslash escapes the quote inside it: a `#` after the
// escaped quote is still inside the key, so the build dependencies of that target are read.
#[test]
fn a_hash_after_an_escaped_quote_in_a_quoted_key_is_no_comment() {
    expect(
        "toml",
        &[
            (
                "[target.\"cfg(x \\\"#\\\")\".build-dependencies]",
                &[Marker::BuildScript],
            ),
            ("build =\"gen.rs\"", &[Marker::BuildScript]),
            ("proc-macro =true", &[Marker::BuildScript]),
        ],
    );
}

// Rule: a quoted table key is one key, whatever it holds: a dot inside it does not end it, and a backslash escapes the
// quote of a basic string. `"x.build-dependencies"` is one key, not the build dependencies of a table `x`.
#[test]
fn a_dot_or_an_escaped_quote_inside_a_quoted_key_does_not_split_it() {
    expect(
        "toml",
        &[
            ("[target.\"x.build-dependencies\"]", &[]),
            ("[target.\"a\\\".build-dependencies\"]", &[]),
            ("[target.\"a.b\".build-dependencies]", &[Marker::BuildScript]),
        ],
    );
}

// Rule: a `]` inside a string of an attribute does not end the attribute: the `cfg` before `mod tests;` still hides it.
#[test]
fn a_bracket_inside_a_string_of_a_cfg_attribute_does_not_end_the_attribute() {
    assert_eq!(
        markers_in("rs", &[(1, "#[cfg(any())] #[doc = \"]\"]"), (2, "mod tests;")]),
        [(1, Marker::HidesTests)]
    );
}

// Rule: a basic string key holds the characters its `\u` and `\U` escapes name: Cargo reads `"build-dependencies"`
// as the build dependencies of the table.
#[test]
fn a_unicode_escape_in_a_quoted_key_names_its_character() {
    expect(
        "toml",
        &[
            (r#"["build\u002Ddependencies"]"#, &[Marker::BuildScript]),
            (r#"["build\U0000002Ddependencies"]"#, &[Marker::BuildScript]),
            (r#"["\u0062uild-dependencies"]"#, &[Marker::BuildScript]),
            (r#"["x\u0041"]"#, &[]),
        ],
    );
}

// Rule: a bracket inside a character literal of an attribute does not end the attribute, and a lifetime is no literal.
#[test]
fn a_bracket_inside_a_character_literal_of_a_cfg_attribute_does_not_end_the_attribute() {
    assert_eq!(
        markers_in("rs", &[(1, "#[cfg(any())] #[foo(']')]"), (2, "mod tests;")]),
        [(1, Marker::HidesTests)]
    );
    assert_eq!(
        markers_in("rs", &[(1, "#[cfg(any())] #[foo('[')]"), (2, "mod tests;")]),
        [(1, Marker::HidesTests)]
    );
    assert_eq!(
        markers_in("rs", &[(1, "#[cfg(any())] #[foo(bar::<'a>)]"), (2, "mod tests;")]),
        [(1, Marker::HidesTests)]
    );
}

// Rule: a basic string of a table header takes the TOML 1.1 escapes `\xHH` and `\e` as Cargo does, so a key they spell
// is the key they name.
#[test]
fn a_hex_or_escape_e_in_a_quoted_key_names_its_character() {
    expect(
        "toml",
        &[
            (r#"["build\x2Ddependencies"]"#, &[Marker::BuildScript]),
            (r#"["\x62uild-dependencies"]"#, &[Marker::BuildScript]),
            (r#"[target."x\e".build-dependencies]"#, &[Marker::BuildScript]),
            (r#"[target."x\e"]"#, &[]),
            (r#"["x\x41"]"#, &[]),
        ],
    );
}

// Rule: a raw byte or C string (`br"…"`, `cr#"…"#`) is a raw string, so its quote and bracket do not end the attribute.
#[test]
fn a_raw_byte_or_c_string_keeps_its_quote_and_bracket() {
    assert_eq!(
        markers_in("rs", &[(1, r###"#[cfg(any())] #[doc = br#"a"]"#]"###), (2, "mod tests;")]),
        [(1, Marker::HidesTests)]
    );
    assert_eq!(
        markers_in("rs", &[(1, r###"#[cfg(any())] #[doc = cr#"a"]"#]"###), (2, "mod tests;")]),
        [(1, Marker::HidesTests)]
    );
    assert_eq!(
        markers_in("rs", &[(1, r###"#[cfg(any())] #[doc = br#"]"#]"###), (2, "mod tests;")]),
        [(1, Marker::HidesTests)]
    );
}
