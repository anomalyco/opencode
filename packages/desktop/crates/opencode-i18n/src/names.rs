//! Language names in the current locale, as Desktop's `Intl.DisplayNames(locale, { type:
//! "language" })` gives them (`en-US` is "American English", "Englisch (Vereinigte Staaten)",
//! "англійська (Сполучені Штати)"), rebuilt from the parts `sync.ts` read out of Chromium:
//! a whole name where it has one, else the language's name with its script and region in the
//! locale's pattern, a part Chromium doesn't name keeping its code (`English (029)`).

use crate::t;

/// `tag`'s name, as `Intl.DisplayNames(locale, { type: "language" }).of(tag)`.
pub fn language_name(tag: &str) -> String {
    if let Some(name) = find(t!("intl.names.dialects"), tag) {
        return name.to_owned();
    }
    let mut parts = tag.split('-');
    let language = parts.next().unwrap_or(tag);
    // A language Chromium doesn't name leaves the whole tag, as its `fallback: "code"` does.
    let Some(base) = find(t!("intl.names.languages"), language) else { return tag.to_owned() };
    let subs: Vec<&str> = parts
        .map(|part| {
            let table = if is_script(part) { t!("intl.names.scripts") } else { t!("intl.names.regions") };
            find(table, part).unwrap_or(part)
        })
        .collect();
    let pattern = match subs.len() {
        0 => return base.to_owned(),
        1 => t!("intl.names.pattern"),
        2 => t!("intl.names.patternScript"),
        _ => return tag.to_owned(),
    };
    std::iter::once(base).chain(subs).enumerate().fold(pattern.to_owned(), |text, (i, part)| text.replace(PLACEHOLDERS[i], part))
}

/// The pattern's `{{0}}`, `{{1}}`, `{{2}}`: the language and at most two subtags (longer tags
/// return above), so no placeholder string is formatted per part.
const PLACEHOLDERS: [&str; 3] = ["{{0}}", "{{1}}", "{{2}}"];

/// The name of `code` in a `code<tab>name` table, one a line.
fn find(table: &'static str, code: &str) -> Option<&'static str> {
    table.lines().find_map(|line| line.split_once('\t').filter(|(c, _)| *c == code).map(|(_, name)| name))
}

fn is_script(part: &str) -> bool {
    // ASCII-only, so the bytes decide it: a non-ASCII byte is neither case.
    let b = part.as_bytes();
    b.len() == 4 && b[0].is_ascii_uppercase() && b[1..].iter().all(u8::is_ascii_lowercase)
}
