//! Link a fork or continuation to its source at the end of the copied history.

use opencode_ui::style::INSTANT;
use opencode_kit::model::{self, Message, NoticeKind};
use opencode_ui::virtual_key::with_u64_key;
use rune::{El, Tx, col, icon, row, text};

use crate::TimelineHost;
use crate::compaction::Run;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::UI;

/// Stable virtual-row key for a forked session's divergence breadcrumb.
pub const ROW_KEY: &str = "fork-origin";

/// Resolved origin state of a forked session (`SessionInfo::fork`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ForkSource {
    /// Source session is loaded/known with its title (empty title renders as "Untitled session").
    Known { id: String, title: String },
    /// The host supplies a localized name for the original context, including its title.
    Continued { id: String, label: String },
    /// The source's kind is not yet known, so it cannot safely be opened as a full session.
    Resolving,
    /// A temporary lookup failure allows another attempt without leaving this session.
    Retry { id: String },
    /// Source session is not yet loaded locally (lookup in flight or unavailable); still
    /// navigable with a neutral label rather than presenting it as untitled.
    Unloaded { id: String },
    /// Source session is confirmed missing/deleted; render an understated non-clickable notice.
    Missing,
}

/// Parses a server `projectFork` copied-message ID (`msg_<26 alnum>_<digits>`, `projector.ts:220`)
/// and returns its shared 30-byte fork-event stem (`msg_<26 alnum>`).
fn fork_copy_stem(id: &str) -> Option<&str> {
    let rest = id.strip_prefix("msg_")?;
    let (stem, seq) = rest.rsplit_once('_')?;
    (stem.len() == 26
        && stem.bytes().all(|b| b.is_ascii_alphanumeric())
        && !seq.is_empty()
        && seq.bytes().all(|b| b.is_ascii_digit()))
    .then(|| &id[..30])
}

/// Returns the message index `k` in `0..=messages.len()` where the forked session diverges from
/// its source (`messages[..k]` inherited; `messages[k..]` created in this fork), or `None` when
/// the divergence sits above the currently loaded page (`more_above == true`).
/// Runs in `O(log N)` over server-copied ID prefixes and stops at index 0 for post-fork pages.
pub(super) fn divergence(messages: &[Message], forked_created_ms: i64, more_above: bool) -> Option<usize> {
    let k = if let Some(stem) = messages.first().and_then(|m| fork_copy_stem(m.id())) {
        messages.partition_point(|m| fork_copy_stem(m.id()) == Some(stem))
    } else if forked_created_ms > 0 {
        // Linear scan for transcripts whose copied rows kept pre-fork IDs (cannot binary-search
        // because timestamp-less notices return `None` both before and after the fork). Stops on
        // the first post-fork timestamp, so zero-inherited forks and post-fork pages exit at 0.
        let (mut k, mut last_inherited_end) = (0, 0);
        for (i, m) in messages.iter().enumerate() {
            match model::message_created(m) {
                Some(ts) if ts < forked_created_ms => { k = i + 1; last_inherited_end = k; }
                Some(_) => break,
                None if matches!(m, Message::Notice(n) if matches!(n.kind, NoticeKind::Idle(_))) && last_inherited_end > 0 && last_inherited_end == i => {
                    k = i + 1;
                }
                None => {}
            }
        }
        k
    } else {
        0
    };
    if k == 0 && more_above { None } else { Some(k) }
}

/// Renders the understated flanking-hairline fork breadcrumb at `run`.
pub(super) fn view<S: TimelineHost>(s: &S, p: &Pal, source: Option<&ForkSource>, run: Run) -> El {
    let Some(source) = source else { return col() };
    let fork_icon = icon(&rune_theme_opencode::icons::FORK, 14.0).key("icon").color(p.faint).shrink_by(0.0).a11y_hidden();
    let (id, display) = match source {
        ForkSource::Missing | ForkSource::Resolving => {
            let label = match source {
                ForkSource::Resolving => opencode_i18n::t!("rune.web.loading"),
                _ => opencode_i18n::t!("rune.session.forkedFromDeleted"),
            };
            let words = row().key("words").gap(5.0).center_y().shrink().min_w(0.0)
                .child(fork_icon)
                .child(text(label).key("label").font(UI).color(p.faint).truncate_fade().shrink().min_w(0.0));
            return crate::compaction::divider_of(s, p, words, run);
        }
        ForkSource::Continued { id, label } => (id.as_str(), std::borrow::Cow::Borrowed(label.as_str())),
        ForkSource::Retry { id } => (id.as_str(), std::borrow::Cow::Borrowed(opencode_i18n::t!("rune.session.retrySource"))),
        ForkSource::Known { id, title } => (
            id.as_str(),
            opencode_ui::style::single_line_title(title, opencode_i18n::t!("rune.session.untitled")),
        ),
        ForkSource::Unloaded { id } => (
            id.as_str(),
            std::borrow::Cow::Borrowed(opencode_i18n::t!("rune.session.forkedFromSource")),
        ),
    };
    let title_el = text(display.as_ref().to_owned()).key("title").font(UI).color(p.muted).group_color(p.text).truncate_fade().shrink().min_w(0.0).dir(rune::Direction::Auto);
    let link = if s.can_open_session() {
        let target = id.to_owned();
        let label = match source {
            ForkSource::Retry { .. } => display.to_string(),
            _ => opencode_i18n::t!("rune.session.header.openParent", title = display.as_ref()),
        };
        row().key("source").role("button")
            .label(label)
            .help(display.into_owned())
            .px(4.0).py(2.0).radius(4.0).shrink().min_w(0.0).center_y()
            .hover(p.hover).focus_default(p).hover_group_focus().hover_motion(INSTANT, INSTANT)
            .on_press(move |s: &mut S, tx: &mut Tx| { tx.instant(); s.open_fork_source(&target, tx); })
            .child(title_el)
    } else {
        title_el
    };
    let mut words = row().key("words").gap(4.0).center_y().shrink().min_w(0.0).child(fork_icon);
    let sentence = match source {
        ForkSource::Continued { .. } => opencode_i18n::t!("rune.session.continuedFrom"),
        ForkSource::Retry { .. } => return crate::compaction::divider_of(s, p, words.child(link), run),
        _ => opencode_i18n::t!("rune.session.forkedFrom"),
    };
    let mut link = Some(link);
    for (idx, part) in opencode_i18n::parts(sentence).enumerate() {
        match part {
            opencode_i18n::Part::Text(chunk) if !chunk.trim().is_empty() => {
                words = words.child(with_u64_key("part-", idx as u64, |k| text(chunk.trim().to_owned()).key(k)).font(UI).color(p.faint).shrink_by(0.0));
            }
            opencode_i18n::Part::Text(_) => {}
            opencode_i18n::Part::Arg(_) => {
                if let Some(el) = link.take() { words = words.child(el); }
            }
        }
    }
    crate::compaction::divider_of(s, p, words, run)
}