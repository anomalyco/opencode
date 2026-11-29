pub mod bash;
pub mod powershell;

use serde::Serialize;

pub const MAX_INPUT_LENGTH: usize = 64 * 1024;
pub const MAX_SUBSTITUTION_DEPTH: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Bash,
    Zsh,
    Posix,
}

impl Dialect {
    pub fn parse(s: &str) -> Self {
        match s {
            "bash" => Self::Bash,
            "zsh" => Self::Zsh,
            _ => Self::Posix,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum OpaqueReason {
    #[serde(rename = "command-substitution")]
    CommandSubstitution,
    #[serde(rename = "compound-command")]
    CompoundCommand,
    #[serde(rename = "dynamic-command-name")]
    DynamicCommandName,
    #[serde(rename = "dynamic-execution")]
    DynamicExecution,
    #[serde(rename = "heredoc")]
    Heredoc,
    #[serde(rename = "invalid-redirect")]
    InvalidRedirect,
    #[serde(rename = "invalid-structure")]
    InvalidStructure,
    #[serde(rename = "unsupported-escape")]
    UnsupportedEscape,
    #[serde(rename = "unterminated-escape")]
    UnterminatedEscape,
    #[serde(rename = "unterminated-quote")]
    UnterminatedQuote,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Command {
    pub resource: String,
    pub words: Vec<String>,
    pub raw_words: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub word_ends: Option<Vec<usize>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statement_head: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declaration: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_word_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_prefix_end: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind")]
pub enum ScanResult {
    #[serde(rename = "scanned")]
    Scanned { commands: Vec<Command> },
    #[serde(rename = "opaque")]
    Opaque { reason: OpaqueReason },
}

pub fn utf16_len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.encode_utf16().count()
    }
}

pub fn byte_to_utf16(s: &str, byte_idx: usize) -> usize {
    if s.is_ascii() {
        byte_idx.min(s.len())
    } else {
        s[..byte_idx.min(s.len())].encode_utf16().count()
    }
}

pub fn is_js_whitespace(ch: char) -> bool {
    ch.is_whitespace() || ch == '\u{feff}'
}

pub fn scan(input: &str, dialect: Dialect) -> ScanResult {
    bash::scan(input, dialect)
}

pub fn scan_powershell(input: &str) -> ScanResult {
    powershell::scan_powershell(input)
}
