//! Rich media (`packages/tui/src/component/media`, `context/media.tsx`), behind the `rich_media` feature flag.

use opencode_local::cli_config::Info;

/// `useRichMedia`: the `rich_media` flag, from the TUI's own config, its channel (`OPENCODE_TUI_CHANNEL`, else
/// `OPENCODE_CHANNEL`) and `OPENCODE_FLAGS`.
pub fn rich_media(info: &Info, channel: &str, overrides: Option<&str>) -> bool {
    opencode_local::flag::enabled("rich_media", info.experimental.as_ref(), channel, overrides)
}

/// `useTranscriptMedia`: whether the transcript shows the files tools return: with rich media unless
/// `session.image_preview` is false, and otherwise only when it is true.
pub fn transcript_media(info: &Info, rich_media: bool) -> bool {
    let preview = info.session.as_ref().and_then(|session| session.image_preview);
    if rich_media { preview != Some(false) } else { preview == Some(true) }
}
