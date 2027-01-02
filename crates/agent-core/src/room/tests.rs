use super::*;

#[test]
fn choices_are_read_from_the_last_choose_one_block() {
    let text = "\
Earlier question:
Choose one:
a) Old first
b) Old second

Later question:
**Choose one:**
- a) Keep the branch
- b) Merge after gate
- c) Pause the team

";
    let parsed = choices(text).expect("last Choose one: block should parse");
    let lines: Vec<String> = parsed.items().iter().map(Choice::line).collect();
    assert_eq!(
        lines,
        vec!["a) Keep the branch", "b) Merge after gate", "c) Pause the team"]
    );
    assert_eq!(parsed.items()[0].letter(), 'a');
    assert_eq!(parsed.items()[0].text(), "Keep the branch");
}

#[test]
fn a_choose_one_block_with_one_choice_or_six_is_no_choice() {
    let one = "Choose one:\na) Only option\n";
    assert_eq!(choices(one), None);

    let six = "\
Choose one:
a) One
b) Two
c) Three
d) Four
e) Five
f) Six
";
    assert_eq!(choices(six), None);
}

#[test]
fn choices_out_of_order_are_no_choice() {
    let swapped = "Choose one:\nb) Second first\na) First second\n";
    assert_eq!(choices(swapped), None);

    let skipped = "Choose one:\na) First\nc) Third\n";
    assert_eq!(choices(skipped), None);

    let duplicate = "Choose one:\na) First\na) Again\n";
    assert_eq!(choices(duplicate), None);
}

#[test]
fn text_after_the_choices_makes_no_choice() {
    let trailing = "\
Choose one:
a) First
b) Second
Extra note after choices.
";
    assert_eq!(choices(trailing), None);

    let trailing_after_blank = "\
Choose one:
a) First
b) Second

Not blank.
";
    assert_eq!(choices(trailing_after_blank), None);
}

#[test]
fn choice_length_bounds_and_non_ascii_are_enforced() {
    let max_label: String = "é".repeat(200);
    let at_bound = format!("Choose one:\na) {max_label}\nb) Ok\n");
    let parsed = choices(&at_bound).expect("200 Unicode chars should be accepted");
    assert_eq!(parsed.items()[0].text(), max_label);

    let over_bound = format!("Choose one:\na) {}\nb) Ok\n", "é".repeat(201));
    assert_eq!(choices(&over_bound), None);

    let empty_label = "Choose one:\na)   \nb) Ok\n";
    assert_eq!(choices(empty_label), None);

    let no_space = "Choose one:\na)Tight\nb) Ok\n";
    assert_eq!(choices(no_space), None);
}

#[test]
fn five_choices_a_through_e_are_all_parsed() {
    let text = "\
Pick the release path:

Choose one:
a) Ship now
b) Wait for CI
c) Split PR
d) Pause team
e) Ask owner
";
    let parsed = choices(text).expect("five choices a) through e) should be accepted");
    let pairs: Vec<(char, &str)> = parsed
        .items()
        .iter()
        .map(|choice| (choice.letter(), choice.text()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ('a', "Ship now"),
            ('b', "Wait for CI"),
            ('c', "Split PR"),
            ('d', "Pause team"),
            ('e', "Ask owner"),
        ]
    );
}
