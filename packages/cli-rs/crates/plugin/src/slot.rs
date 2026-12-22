//! Published slot paths, their input, and a plugin claim's placement. OpenTUI's slot tree orders, replaces and
//! suppresses the claims.

pub use opentui::slot::{Kind, Placement, contains};

pub const APP: &str = "app";
pub const HOME_FOOTER: &str = "home.footer";
pub const HOME_FOOTER_STATUS: &str = "home.footer.status";
pub const PROMPT_FOOTER: &str = "prompt.footer";
pub const PROMPT_FOOTER_STATUS: &str = "prompt.footer.status";
pub const PROMPT_FOOTER_FILE: &str = "prompt.footer.file";
pub const SESSION_COMPOSER_TOP: &str = "session.composer.top";
pub const SESSION_PANEL: &str = "session.panel";
pub const SIDEBAR_CONTENT: &str = "sidebar.content";
pub const SIDEBAR_FOOTER: &str = "sidebar.footer";

/// Every path the host publishes. A path contains every path it prefixes.
pub const PATHS: [&str; 10] = [
    APP,
    HOME_FOOTER,
    HOME_FOOTER_STATUS,
    PROMPT_FOOTER,
    PROMPT_FOOTER_STATUS,
    PROMPT_FOOTER_FILE,
    SESSION_COMPOSER_TOP,
    SESSION_PANEL,
    SIDEBAR_CONTENT,
    SIDEBAR_FOOTER,
];

/// What a slot passes to every claim that renders in it: the union of the `SlotMap` inputs. A path fills
/// the fields its TS input has and leaves the rest empty.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SlotInput {
    /// `prompt.footer*`, `session.composer.top`, `session.panel`, `sidebar.*`.
    pub session_id: Option<String>,
    /// `prompt.footer*`.
    pub prompt: Option<PromptFooter>,
    /// `session.panel`.
    pub panel: Option<Panel>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PromptFooter {
    pub shell: bool,
    pub show_details: bool,
}

/// The selected session panel (`PanelInput`). The host owns its layout and actions.
#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub name: String,
    pub width: u16,
    pub fullscreen: bool,
    pub focused: bool,
}

/// The placement of a plugin's slot claim.
pub fn placement(claim: &opencode_plugin_abi::SlotClaim) -> Placement {
    use opencode_plugin_abi::SlotKind;
    let kind = match claim.kind {
        SlotKind::Prepend => Kind::Prepend,
        SlotKind::Append => Kind::Append,
        SlotKind::Before => Kind::Before,
        SlotKind::After => Kind::After,
        SlotKind::Replace => Kind::Replace,
    };
    Placement::new(kind, claim.path.clone())
}
