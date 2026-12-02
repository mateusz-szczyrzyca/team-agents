use super::*;

#[test]
fn a_query_value_is_decoded_as_a_form_sends_it() {
    assert_eq!(percent_decode("a+b%20c%25d"), "a b c%d");
    assert_eq!(percent_decode("%C3%A9%E2%82%AC"), "é€");
}

#[test]
fn a_percent_sign_without_two_hex_digits_stands_for_itself() {
    assert_eq!(percent_decode("100%"), "100%");
    assert_eq!(percent_decode("%zz%4"), "%zz%4");
}

#[test]
fn bytes_that_are_not_utf8_become_the_replacement_character() {
    assert_eq!(percent_decode("a%FFb"), "a\u{fffd}b");
}

#[test]
fn encoding_keeps_the_unreserved_characters_and_escapes_the_rest_byte_by_byte() {
    assert_eq!(percent_encode("a-b_c.d~E9"), "a-b_c.d~E9");
    assert_eq!(percent_encode("a b&c=d%é"), "a%20b%26c%3Dd%25%C3%A9");
}

#[test]
fn what_is_encoded_decodes_to_the_same_text() {
    for text in ["", "plain", "a&b=c", "100% 😀", "x+y"] {
        assert_eq!(percent_decode(&percent_encode(text)), text);
    }
}

#[test]
fn the_request_takes_the_filter_from_the_query_and_defaults_what_is_missing_or_wrong() {
    let request = Request::parse(Some("level=warn&q=a%26b&before=17"));
    assert_eq!(
        request,
        Request {
            level: MinLevel::Warn,
            text: Some("a&b".to_owned()),
            before: Some(17),
        }
    );
    for query in [
        None,
        Some(""),
        Some("level=loud&q=&before=-3"),
        Some("before=x&other=1&flag"),
    ] {
        assert_eq!(
            Request::parse(query),
            Request {
                level: MinLevel::Info,
                text: None,
                before: None
            },
            "{query:?}"
        );
    }
}

#[test]
fn a_text_longer_than_the_limit_is_cut() {
    let long = "é".repeat(MAX_TEXT_CHARS + 50);

    let request = Request::parse(Some(&format!("q={long}")));

    assert_eq!(request.text.map(|text| text.chars().count()), Some(MAX_TEXT_CHARS));
}
