//! SemVer 2.0.0 versions, ordered by precedence. Build metadata is accepted and ignored, as precedence ignores it.

use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    core: [u64; 3],
    pre: Vec<Identifier>,
    /// Without the prefix and the build metadata, which is the version's one spelling once it parses.
    text: String,
}

// Numeric identifiers sort below alphanumeric ones, as the variant order makes them.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Identifier {
    Number(u64),
    Text(String),
}

impl Version {
    /// `1.2.3-pre.1+build`, with an optional leading `v` or `cli-rs-v` (the release tag).
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.strip_prefix("cli-rs-v").or_else(|| text.strip_prefix('v')).unwrap_or(text);
        let (text, build) = text.split_once('+').map_or((text, None), |(text, build)| (text, Some(build)));
        // Build identifiers may have leading zeros, and need not fit a number.
        if build.is_some_and(|build| !build.split('.').all(alphanumeric)) {
            return None;
        }
        let (core, pre) = text.split_once('-').map_or((text, None), |(core, pre)| (core, Some(pre)));
        let mut numbers = core.split('.').map(|part| match identifier(part)? {
            Identifier::Number(number) => Some(number),
            Identifier::Text(_) => None,
        });
        let core = [numbers.next()??, numbers.next()??, numbers.next()??];
        let pre = match pre {
            Some(pre) => pre.split('.').map(identifier).collect::<Option<Vec<_>>>()?,
            None => Vec::new(),
        };
        numbers.next().is_none().then(|| Version { core, pre, text: text.to_owned() })
    }
}

// A dot-separated identifier: ASCII alphanumerics and hyphens, and a number without leading zeros.
fn identifier(part: &str) -> Option<Identifier> {
    if !alphanumeric(part) {
        return None;
    }
    if !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(Identifier::Text(part.to_owned()));
    }
    (part == "0" || !part.starts_with('0')).then(|| part.parse().ok().map(Identifier::Number))?
}

fn alphanumeric(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

impl Ord for Version {
    // A release is above its prereleases; prereleases compare identifier by identifier, a shorter prefix first.
    fn cmp(&self, other: &Self) -> Ordering {
        (self.core, self.pre.is_empty(), &self.pre).cmp(&(other.core, other.pre.is_empty(), &other.pre))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::Version;

    // SemVer 2.0.0 §11's example chain, then numeric prerelease identifiers past 9 and a release above every
    // prerelease of it: each sorts below every later one.
    #[test]
    fn precedence_follows_semver() {
        let ordered = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "cli-rs-v1.0.1-preview.9",
            "v1.0.1-preview.10",
            "1.0.1-preview.99",
            "1.0.1",
            "1.10.0",
        ];
        let versions: Vec<Version> = ordered.iter().map(|text| Version::parse(text).unwrap()).collect();
        for (i, a) in versions.iter().enumerate() {
            for (j, b) in versions.iter().enumerate() {
                assert_eq!(a.cmp(b), i.cmp(&j), "{a} against {b}");
            }
        }
        assert_eq!(Version::parse("cli-rs-v0.1.0-preview.5+abc").unwrap().to_string(), "0.1.0-preview.5");
        assert_eq!(Version::parse("1.0.0+001.99999999999999999999"), Version::parse("1.0.0"));
    }

    #[test]
    fn rejects_what_semver_does() {
        for text in
            ["", "1", "1.2", "1.2.3.4", "01.2.3", "1.2.3-", "1.2.3-01", "1.2.3-a..b", "1.2.3+", "+1.2.3", "1.2.x"]
        {
            assert_eq!(Version::parse(text), None, "{text}");
        }
    }
}
