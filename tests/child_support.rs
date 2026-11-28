//! Checks on the child-process test support itself.

mod support;

#[test]
#[should_panic(expected = "child did not run exactly one test")]
fn run_isolated_panics_when_no_test_matches() {
    support::run_isolated("no_test_has_this_name", "unused");
}
