use super::*;

#[test]
fn the_acceptance_answer_reads_a_b_and_c_with_its_text() {
    assert_eq!(acceptance_answer("a"), Some(AcceptanceAnswer::RunAgain));
    assert_eq!(acceptance_answer("A)"), Some(AcceptanceAnswer::RunAgain));
    assert_eq!(acceptance_answer("b — fine"), Some(AcceptanceAnswer::Accept));
    assert_eq!(
        acceptance_answer("c fix the site"),
        Some(AcceptanceAnswer::Comment("fix the site".to_owned()))
    );
    assert_eq!(acceptance_answer("d"), None);
    assert_eq!(acceptance_answer(""), None);
}
