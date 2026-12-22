//! Turns the session's Markdown answer, while it still arrives, into sentences worth hearing.
//!
//! Code, tables and long lists stay on the screen; the voice only says that they are there.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

/// Longer answers are finished on the screen: this is about forty seconds of speech.
const WORDS: usize = 110;
const LIST_ITEMS: usize = 3;
const ABBREVIATIONS: [&str; 5] = ["e.g.", "i.e.", "etc.", "vs.", "approx."];
/// Stands for a space inside inline code, where no sentence can end.
const CODE_SPACE: &str = "\u{1}";

#[derive(Default)]
pub struct Chunker {
    text: String,
    said: usize,
}

impl Chunker {
    /// Takes in more of the answer and returns the sentences that are complete now.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.text.push_str(delta);
        let mut sentences = sentences(&self.text);
        // The last one may still grow, and an open backtick may yet become code.
        sentences.pop();
        let settled = sentences.iter().position(|sentence| sentence.contains('`')).unwrap_or(sentences.len());
        sentences.truncate(settled);
        self.fresh(sentences)
    }

    pub fn finish(&mut self) -> Vec<String> {
        let sentences = sentences(&self.text);
        self.fresh(sentences)
    }

    fn fresh(&mut self, sentences: Vec<String>) -> Vec<String> {
        let fresh: Vec<String> = sentences.into_iter().skip(self.said).collect();
        self.said += fresh.len();
        fresh
    }
}

fn sentences(markdown: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut depth = 0;
    // The depth of the block that is left on the screen, and of the outermost list with its items.
    let mut hidden: Option<usize> = None;
    let mut list: Option<(usize, usize)> = None;
    for event in Parser::new_ext(markdown, Options::ENABLE_TABLES) {
        match event {
            Event::Start(tag) => {
                depth += 1;
                if hidden.is_some() {
                    continue;
                }
                match tag {
                    Tag::CodeBlock(_) => {
                        hidden = Some(depth);
                        mention(&mut out, "There's some code on your screen.");
                    }
                    Tag::Table(_) => {
                        hidden = Some(depth);
                        mention(&mut out, "There's a table on your screen.");
                    }
                    Tag::Heading { .. } | Tag::Image { .. } => hidden = Some(depth),
                    Tag::List(_) => {
                        split(&std::mem::take(&mut text), &mut out);
                        list.get_or_insert((depth, 0));
                    }
                    Tag::Item => {
                        if let Some((outer, items)) = &mut list {
                            *items += 1;
                            if *items > LIST_ITEMS {
                                hidden = Some(*outer);
                                out.push("The rest of the list is on your screen.".into());
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::End(tag) => {
                if matches!(tag, TagEnd::Paragraph | TagEnd::Item) {
                    split(&std::mem::take(&mut text), &mut out);
                }
                if hidden == Some(depth) {
                    hidden = None;
                }
                if list.is_some_and(|(outer, _)| outer == depth) {
                    list = None;
                }
                depth -= 1;
            }
            _ if hidden.is_some() => {}
            Event::Text(part) => text.push_str(&part),
            Event::Code(part) => text.push_str(&part.replace(' ', CODE_SPACE)),
            Event::SoftBreak | Event::HardBreak => text.push(' '),
            _ => {}
        }
    }
    let mut words = 0;
    let within = out
        .iter()
        .take_while(|sentence| {
            let fits = words < WORDS;
            words += sentence.split_whitespace().count();
            fits
        })
        .count();
    if within < out.len() {
        out.truncate(within);
        out.push("The rest is on your screen.".into());
    }
    out
}

fn mention(out: &mut Vec<String>, what: &str) {
    if !out.iter().any(|said| said == what) {
        out.push(what.into());
    }
}

fn split(text: &str, out: &mut Vec<String>) {
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut sentence = String::new();
    for (at, word) in words.iter().enumerate() {
        for part in word.split(CODE_SPACE).map(spoken).filter(|part| !part.is_empty()) {
            if !sentence.is_empty() {
                sentence.push(' ');
            }
            sentence.push_str(&part);
        }
        let ends = word.trim_end_matches(['"', '\'', ')', '”', '’']).ends_with(['.', '!', '?']);
        let goes_on = words.get(at + 1).is_some_and(|next| next.starts_with(char::is_lowercase));
        if at + 1 < words.len() && (!ends || goes_on || ABBREVIATIONS.contains(word)) {
            continue;
        }
        let said = std::mem::take(&mut sentence);
        let said = said.trim_end_matches([':', ',', ';']);
        if said.contains(char::is_alphanumeric) {
            let stop = if said.ends_with(['.', '!', '?', ')', '"', '”']) { "" } else { "." };
            out.push(format!("{said}{stop}"));
        }
    }
}

/// The voice reads numbers and most code words well, but not links, paths and file names.
pub fn spoken(word: &str) -> String {
    if word.contains("://") {
        return "a link".into();
    }
    let word = match word.rsplit_once('/') {
        Some((_, file)) if file.trim_end_matches('.').contains('.') => file,
        _ => word,
    };
    let mut out = String::new();
    let mut chars = word.chars().peekable();
    while let Some(char) = chars.next() {
        match char {
            '.' if chars.peek().is_some_and(|next| next.is_alphabetic()) && !ABBREVIATIONS.contains(&word) => {
                out.push_str(" dot ")
            }
            '_' => out.push(' '),
            _ if char.is_alphanumeric() || char.is_ascii() || "‘’“”–—…".contains(char) => out.push(char),
            // Emoji and other symbols.
            _ => {}
        }
    }
    out.trim().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Streams `text` a few characters at a time, as a model would send it.
    fn say(text: &str) -> Vec<String> {
        let mut chunker = Chunker::default();
        let mut out = Vec::new();
        for part in text.chars().collect::<Vec<_>>().chunks(3) {
            out.extend(chunker.push(&part.iter().collect::<String>()));
        }
        out.extend(chunker.finish());
        assert_eq!(out, sentences(text), "streaming must not change what is said");
        out
    }

    #[test]
    fn speaks_the_first_sentence_before_the_reply_is_finished() {
        let mut chunker = Chunker::default();
        assert!(chunker.push("I found the").is_empty());
        assert_eq!(chunker.push(" bug. It is"), ["I found the bug."]);
        assert_eq!(chunker.finish(), ["It is."]);
    }

    #[test]
    fn code_and_tables_are_mentioned_and_never_read() {
        assert_eq!(
            say("Here is the fix:\n\n```rust\nlet x = 1;\n```\n\nRun it again.\n\n```\nmake\n```"),
            ["Here is the fix.", "There's some code on your screen.", "Run it again."]
        );
        assert_eq!(say("| a | b |\n|---|---|\n| 1 | 2 |\n\nDone."), ["There's a table on your screen.", "Done."]);
        // The reply was cut off inside the block.
        assert_eq!(say("Look:\n```js\nconst secret = 'abc'"), ["Look.", "There's some code on your screen."]);
    }

    #[test]
    fn long_lists_are_shortened() {
        assert_eq!(
            say("Changed files:\n\n- `src/login.rs`\n- the tests\n  - and theirs\n- the docs\n- five\n\nAll green."),
            [
                "Changed files.",
                "login dot rs.",
                "the tests.",
                "and theirs.",
                "The rest of the list is on your screen.",
                "All green."
            ]
        );
    }

    #[test]
    fn long_replies_are_finished_on_the_screen() {
        let said = say(&"This sentence has exactly seven words here. ".repeat(30));
        assert_eq!(said.len(), WORDS.div_ceil(7) + 1);
        assert_eq!(said.last().unwrap(), "The rest is on your screen.");
    }

    #[test]
    fn headings_and_rules_are_silent() {
        assert_eq!(say("# Summary\n\nIt works.\n\n---\n\n## Next\n\nNothing."), ["It works.", "Nothing."]);
    }

    #[test]
    fn does_not_split_inside_code_versions_or_abbreviations() {
        assert_eq!(say("Use `a. B` here."), ["Use a. B here."]);
        assert_eq!(say("Bump to 1.2.3 now."), ["Bump to 1.2.3 now."]);
        assert_eq!(say("Some tools, e.g. Grep, work."), ["Some tools, e.g. Grep, work."]);
    }

    #[test]
    fn says_what_the_voice_would_stumble_over() {
        assert_eq!(say("**Done**, see [the docs](https://x.y/z) ✅"), ["Done, see the docs."]);
        assert_eq!(say("Open src/auth/login.rs:42 or https://example.com/a?b=c"), ["Open login dot rs:42 or a link."]);
        assert_eq!(say("Renamed it to `fetch_user`"), ["Renamed it to fetch user."]);
        assert_eq!(say("🎉"), Vec::<String>::new());
    }
}
