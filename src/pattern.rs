use regex::Regex;

/// An expression written in the code, which the tests that use it prove to be valid.
pub fn pattern(expression: &str) -> Regex {
    Regex::new(expression).expect("a fixed expression")
}
