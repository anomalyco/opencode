//! A transport error's plain words, for what the UI says. The raw text (`GET /x: timeout:
//! global`) is for logs.

/// `raw` lowercased for matching lowercase ASCII needles: borrowed and scanned with
/// `eq_ignore_ascii_case` when `raw` is ASCII (where `to_lowercase` is `to_ascii_lowercase`),
/// else `str::to_lowercase`, so non-ASCII text (the Kelvin sign folds to `k`) matches as before.
enum Folded<'a> {
    Ascii(&'a [u8]),
    Unicode(String),
}

impl<'a> Folded<'a> {
    fn new(raw: &'a str) -> Folded<'a> {
        if raw.is_ascii() { Folded::Ascii(raw.as_bytes()) } else { Folded::Unicode(raw.to_lowercase()) }
    }

    /// Whether the folded text contains `needle`, which is lowercase ASCII.
    fn contains(&self, needle: &str) -> bool {
        match self {
            Folded::Ascii(hay) => {
                let needle = needle.as_bytes();
                needle.is_empty() || hay.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
            }
            Folded::Unicode(lower) => lower.contains(needle),
        }
    }
}

/// Whether a failed write certainly never reached the server: a refusal (4xx) or no connection.
/// A timeout, a dropped connection or a 5xx may have arrived, so those are not.
#[cold]
#[inline(never)]
pub fn failed_for_sure(raw: &str) -> bool {
    let e = Folded::new(raw);
    let client_error = e.contains("http status: 4");
    client_error || ["refused", "connection failed", "failed to lookup", "dns", "no route to host", "network is unreachable"].iter().any(|k| e.contains(k))
}

/// `raw` (with or without its `GET /path: ` prefix) in words a person can read; an error with
/// no known mapping comes back unchanged.
#[cold]
#[inline(never)]
pub fn plain_error(raw: &str) -> String {
    let e = Folded::new(raw);
    let has = |ks: &[&str]| ks.iter().any(|k| e.contains(k));
    let words = if has(&["timeout", "timed out"]) {
        "OpenCode didn't answer in time"
    } else if has(&["refused", "connection failed"]) {
        "OpenCode isn't running"
    } else if has(&["connection reset", "connection aborted", "broken pipe", "unexpected eof", "stream ended"]) {
        "OpenCode dropped the connection"
    } else if has(&["failed to lookup", "dns", "no route to host", "network is unreachable"]) {
        "Can't reach the OpenCode server"
    } else {
        return raw.to_owned();
    };
    words.to_owned()
}

