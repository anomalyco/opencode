//! When has the user finished? A pause ends the turn sooner after a sentence that sounds complete.
//!
//! The recogniser puts a full stop where the voice falls. In 79 recorded phone requests, pauses in
//! the middle of a sentence (up to 1.2 s) came almost always without one.

const COMPLETE_MS: u64 = 450;
const OPEN_MS: u64 = 1_100;

/// Words nobody ends a request with, full stop or not.
const OPEN: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "so", "because", "if", "when", "while", "which", "who", "to", "of", "at",
    "for", "with", "from", "by", "into", "about", "as", "than", "is", "are", "was", "were", "be", "my", "your", "our",
    "their", "its", "um", "uh", "er", "hmm", "could", "would", "should", "i", "we", "i'm", "let's", "maybe",
];

/// How much silence ends the turn after `text`.
pub fn patience_ms(text: &str) -> u64 {
    let text = text.trim();
    if text.ends_with("...") || !text.ends_with(['.', '?', '!']) {
        return OPEN_MS;
    }
    let last = text
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '\'')
        .to_lowercase();
    // "What is it for?" is complete: the voice went up at the end.
    if !text.ends_with('?') && OPEN.contains(&last.as_str()) { OPEN_MS } else { COMPLETE_MS }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_longer_for_an_open_sentence() {
        assert_eq!(patience_ms("Fix the login page."), COMPLETE_MS);
        assert_eq!(patience_ms("What is this?"), COMPLETE_MS);
        assert_eq!(patience_ms("Fix the login page and"), OPEN_MS);
        assert_eq!(patience_ms("Could you look at the."), OPEN_MS);
        assert_eq!(patience_ms("First the tests,"), OPEN_MS);
        assert_eq!(patience_ms("I would like to set up a joint account"), OPEN_MS);
        assert_eq!(patience_ms("What is it for?"), COMPLETE_MS);
        assert_eq!(patience_ms("Add a test, please."), COMPLETE_MS);
    }
}
