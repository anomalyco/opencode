//! Shared compact comment field state machine, key mapping, `@` file-mention path search, and
//! widget shell (`transitionLineCommentEditor`,
//! `packages/ui/src/data-display/line-comment/machine.ts`, `line-comment.tsx`, `line-comment.css`).

mod shell;

use opencode_kit::async_task::AsyncLatest;
use opencode_kit::client::Server;
use rune::machine::{Attempt, Effects, Seq};
use rune::{KeyEvent, Mods, TextEdit, Tx, WakeKey};

pub use shell::{
    CHECK, CompactAction, FieldAct, compact_action_shell, compact_field_scroller,
    compact_input_field, mention_rows, preview_bar,
};

/// `MENTION_LIMIT`.
pub const MENTION_LIMIT: usize = 10;
/// `MENTION_TIMEOUT_MS`.
pub const MENTION_TIMEOUT: f64 = 5.0;
/// Unique even ASCII `WakeKey` (`b"cmp_pth0"`, LSB `0`) for [`dispatch_path_search`] timeout wakes.
pub const COMPACT_PATH_WAKE_KEY: WakeKey = WakeKey::new(0x636d_705f_7074_6830);

/// Follow-up delivery preference while a session works (`Settings > Follow-up`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FollowUp {
    #[default]
    Queue,
    Steer,
}

/// The `@query` the caret sits at the end of (`MentionToken`), in bytes of the draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub query: String,
    pub start: usize,
    pub end: usize,
}

/// `parseMentionToken`: the run after the last `@` before a collapsed caret, when it isn't blank.
pub fn token(draft: &TextEdit) -> Option<Token> {
    let (a, b) = draft.range();
    if a != b {
        return None;
    }
    let caret = draft.text.floor_char_boundary(b.min(draft.text.len()));
    let before = &draft.text[..caret];
    let at = before.rfind('@')?;
    let query = &before[at + 1..];
    if query.chars().any(char::is_whitespace) || query.trim().is_empty() {
        return None;
    }
    Some(Token {
        query: query.to_owned(),
        start: at,
        end: caret,
    })
}

/// `LineCommentEditorState`, less `submitting`, which the host editor's `Sending` state tracks.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Field {
    /// Mod is held over an editor with an alternate send.
    pub alternate: bool,
    pub mention: Mention,
    /// Counts the `@` searches; only the one a `Loading` started may settle it.
    pub attempt: Attempt,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Mention {
    #[default]
    Idle,
    /// A token Escape closed, or that found nothing, stays closed while the caret stays on it.
    Dismissed { start: usize, query: String },
    /// A search runs, until `due`; the last results stay listed while the query refines.
    Loading {
        token: Token,
        items: Vec<String>,
        active: usize,
        due: f64,
    },
    /// Never empty, at most [`MENTION_LIMIT`].
    Open {
        token: Token,
        items: Vec<String>,
        active: usize,
    },
}

impl Mention {
    pub fn items(&self) -> &[String] {
        match self {
            Mention::Loading { items, .. } | Mention::Open { items, .. } => items,
            _ => &[],
        }
    }

    pub fn active(&self) -> Option<&str> {
        match self {
            Mention::Loading { items, active, .. } | Mention::Open { items, active, .. } => {
                items.get(*active).map(String::as_str)
            }
            _ => None,
        }
    }
}

/// What the field's props say when an event happens (`LineCommentEditorConfig`).
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// An alternate send is offered, and whether it's off.
    pub alternate: Option<bool>,
    pub submitting: bool,
    /// An empty draft submits too (`allowEmpty`): the quote's editor clears its comment so.
    pub allow_empty: bool,
    /// The draft is blank once trimmed.
    pub blank: bool,
}

impl Config {
    /// `canSubmit`.
    pub fn can_submit(self) -> bool {
        self.allow_empty || !self.blank
    }
}

pub enum FieldEvent {
    /// The draft or caret changed (`mention.synced`), with the token now at the caret.
    Synced {
        token: Option<Token>,
        now: f64,
    },
    Loaded {
        attempt: Attempt,
        items: Vec<String>,
    },
    /// The search failed, or ran out of time.
    Failed {
        attempt: Attempt,
    },
    Hovered(usize),
    Picked(usize),
    /// Mod went down or up (`modifier.changed`), or the window lost focus.
    Modifier {
        held: bool,
        config: Config,
    },
    Key {
        key: FieldKey,
        config: Config,
    },
    /// The action button's click, with Mod held or not.
    Clicked {
        modified: bool,
        config: Config,
    },
    /// The default layout's Submit button (`submit.requested`).
    SubmitRequested {
        config: Config,
    },
    /// The default layout's Cancel button (`cancel.requested`).
    CancelRequested,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKey {
    Escape,
    /// Return, with Mod (`(meta || ctrl) && !alt && !shift`), and held down.
    Enter {
        modified: bool,
        repeat: bool,
    },
    Tab,
    Step(i32),
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldEffect {
    Search {
        attempt: Attempt,
        query: String,
        due: f64,
    },
    Insert {
        path: String,
        token: Token,
    },
    Submit {
        alternate: bool,
    },
    Cancel,
}

/// `transitionLineCommentEditor`; whether the field took the key.
pub fn field_step(seq: &mut Seq, f: &mut Field, event: FieldEvent) -> (Effects<FieldEffect>, bool) {
    match event {
        FieldEvent::Modifier { held, config } => {
            f.alternate = held && config.alternate.is_some();
            (Effects::none(), false)
        }
        FieldEvent::Synced { token, now } => (sync(seq, f, token, now), false),
        FieldEvent::Loaded { attempt, items } => {
            let Mention::Loading { token, .. } = &f.mention else {
                return (Effects::none(), false);
            };
            if attempt != f.attempt {
                return (Effects::none(), false);
            }
            let items: Vec<String> = items.into_iter().take(MENTION_LIMIT).collect();
            f.mention = if items.is_empty() {
                Mention::Dismissed {
                    start: token.start,
                    query: token.query.clone(),
                }
            } else {
                Mention::Open {
                    token: token.clone(),
                    items,
                    active: 0,
                }
            };
            (Effects::none(), false)
        }
        FieldEvent::Failed { attempt } => {
            if matches!(f.mention, Mention::Loading { .. }) && attempt == f.attempt {
                f.mention = Mention::Idle;
            }
            (Effects::none(), false)
        }
        FieldEvent::Hovered(i) => {
            if let Mention::Loading { items, active, .. } | Mention::Open { items, active, .. } =
                &mut f.mention
                && i < items.len()
            {
                *active = i;
            }
            (Effects::none(), false)
        }
        FieldEvent::Picked(i) => (insert(f, i), true),
        FieldEvent::Clicked { modified, config } => {
            if config.submitting {
                return (Effects::none(), false);
            }
            let alternate = modified && config.alternate.is_some();
            if !alternate && !config.can_submit() {
                return if config.allow_empty {
                    (cancel(f), true)
                } else {
                    (Effects::none(), false)
                };
            }
            (submit(f, config, alternate), true)
        }
        FieldEvent::SubmitRequested { config } => {
            if config.submitting {
                return (Effects::none(), false);
            }
            (submit(f, config, false), true)
        }
        FieldEvent::CancelRequested => (cancel(f), true),
        FieldEvent::Key { key, config } => {
            if config.submitting {
                return (
                    Effects::none(),
                    matches!(key, FieldKey::Escape | FieldKey::Enter { .. }),
                );
            }
            key_step(f, key, config)
        }
    }
}

fn key_step(f: &mut Field, key: FieldKey, config: Config) -> (Effects<FieldEffect>, bool) {
    let listed = !f.mention.items().is_empty();
    let open = matches!(f.mention, Mention::Open { .. });
    let active = match &f.mention {
        Mention::Loading { active, .. } | Mention::Open { active, .. } => *active,
        _ => 0,
    };
    match key {
        FieldKey::Escape if listed => {
            dismiss(f);
            (Effects::none(), true)
        }
        FieldKey::Escape => (cancel(f), true),
        // A full-size editor (`!allow_empty`) whose alternate send is disabled lets Mod+Enter save
        // as Enter does; a compact editor (`allow_empty`) swallows it (`line-comment/machine.ts:371`).
        FieldKey::Enter {
            modified: true,
            repeat,
        } if config.alternate.is_some()
            && (config.allow_empty || config.alternate == Some(false)) =>
        {
            if repeat {
                (Effects::none(), true)
            } else {
                (submit(f, config, true), true)
            }
        }
        FieldKey::Enter { .. } if open => (insert(f, active), true),
        FieldKey::Enter { .. } if listed => (Effects::none(), true),
        FieldKey::Enter { repeat: true, .. } => (Effects::none(), true),
        FieldKey::Enter { .. } => (submit(f, config, false), true),
        FieldKey::Tab if open => (insert(f, active), true),
        FieldKey::Tab if listed => (Effects::none(), true),
        FieldKey::Step(d) if listed => {
            if let Mention::Loading { items, active, .. } | Mention::Open { items, active, .. } =
                &mut f.mention
            {
                let n = items.len() as i32;
                *active = ((*active as i32 + d + n) % n) as usize;
            }
            (Effects::none(), true)
        }
        _ => (Effects::none(), false),
    }
}

fn sync(seq: &mut Seq, f: &mut Field, token: Option<Token>, now: f64) -> Effects<FieldEffect> {
    let Some(token) = token else {
        f.mention = Mention::Idle;
        return Effects::none();
    };
    match &f.mention {
        Mention::Dismissed { start, query } if *start == token.start && *query == token.query => {
            return Effects::none();
        }
        Mention::Loading { token: t, .. } | Mention::Open { token: t, .. } if *t == token => {
            return Effects::none();
        }
        _ => {}
    }
    let items = match &f.mention {
        Mention::Loading {
            token: t, items, ..
        }
        | Mention::Open {
            token: t, items, ..
        } if t.start == token.start => items.clone(),
        _ => Vec::new(),
    };
    f.attempt = seq.next();
    let due = now + MENTION_TIMEOUT;
    let query = token.query.clone();
    f.mention = Mention::Loading {
        token,
        items,
        active: 0,
        due,
    };
    Effects::one(FieldEffect::Search {
        attempt: f.attempt,
        query,
        due,
    })
}

fn dismiss(f: &mut Field) {
    if let Mention::Loading { token, .. } | Mention::Open { token, .. } = &f.mention {
        f.mention = Mention::Dismissed {
            start: token.start,
            query: token.query.clone(),
        };
    }
}

fn submit(f: &mut Field, config: Config, alternate: bool) -> Effects<FieldEffect> {
    if !config.can_submit() || (alternate && config.alternate == Some(true)) {
        return Effects::none();
    }
    f.mention = Mention::Idle;
    Effects::one(FieldEffect::Submit { alternate })
}

fn cancel(f: &mut Field) -> Effects<FieldEffect> {
    f.mention = Mention::Idle;
    Effects::one(FieldEffect::Cancel)
}

fn insert(f: &mut Field, i: usize) -> Effects<FieldEffect> {
    let (Mention::Loading { token, items, .. } | Mention::Open { token, items, .. }) = &f.mention
    else {
        return Effects::none();
    };
    let Some(path) = items.get(i).cloned() else {
        return Effects::none();
    };
    let token = token.clone();
    f.mention = Mention::Idle;
    Effects::one(FieldEffect::Insert { path, token })
}

/// True when only Ctrl or Cmd is held (no Alt or Shift).
pub fn mod_only(m: Mods) -> bool {
    (m.ctrl || m.cmd) && !m.alt && !m.shift
}

/// Maps a keyboard event to the compact comment field's [`FieldKey`].
pub fn key_of(ev: &KeyEvent, tx: &Tx) -> FieldKey {
    if let Some(step) = crate::popover::nav_step_tx(ev, true, tx) {
        return FieldKey::Step(step as i32);
    }
    let m = ev.mods;
    match ev.key {
        rune::Key::Escape => FieldKey::Escape,
        rune::Key::Enter if !m.shift => FieldKey::Enter {
            modified: (m.ctrl || m.cmd) && !m.alt,
            repeat: tx.key_repeat(),
        },
        rune::Key::Tab if !(m.alt || m.ctrl || m.cmd) => FieldKey::Tab,
        _ => FieldKey::Other,
    }
}

/// Replaces a mention `token` in `draft` with `@path `.
pub fn insert_mention(draft: &mut TextEdit, path: &str, token: &Token) {
    let text = format!("@{path} ");
    let len = draft.text.len();
    let start = draft.text.floor_char_boundary(token.start.min(len));
    let end = draft
        .text
        .floor_char_boundary(token.end.min(len))
        .max(start);
    draft.set_selection(start, end);
    draft.insert(&text);
}

/// Resolved destination for a comment field's `@` path search.
pub enum PathSearch {
    Immediate(Vec<String>),
    Live { server: Server, directory: String },
}

/// Dispatches a prepared `@` path search, returning immediate items or spawning an async fetch.
///
/// Arms [`COMPACT_PATH_WAKE_KEY`] only for [`PathSearch::Live`] and cancels any prior wake on
/// [`PathSearch::Immediate`]. Callers must keep at most one live search per window and cancel
/// [`COMPACT_PATH_WAKE_KEY`] when the field closes, clears, or settles; editors that coexist or
/// own dedicated wake tracking should call [`request_path_search`] directly.
pub fn dispatch_path_search(
    search: PathSearch,
    latest: &mut AsyncLatest<(Attempt, Option<Vec<String>>)>,
    attempt: Attempt,
    query: String,
    due: f64,
    tx: &mut Tx,
) -> Option<Vec<String>> {
    match search {
        PathSearch::Immediate(items) => {
            tx.cancel_wake(COMPACT_PATH_WAKE_KEY);
            Some(items)
        }
        PathSearch::Live { server, directory } => {
            tx.wake_at_key(COMPACT_PATH_WAKE_KEY, due);
            request_path_search(latest, server, directory, attempt, query);
            None
        }
    }
}

/// Dispatches an async `/api/fs/find` search into `latest`.
pub fn request_path_search(
    latest: &mut AsyncLatest<(Attempt, Option<Vec<String>>)>,
    server: Server,
    directory: String,
    attempt: Attempt,
    query: String,
) {
    latest.request(query, move |query| async move {
        let paths = opencode_kit::servers::fs::find_paths(&server, &directory, &query, false, None)
            .await
            .ok()
            .map(|paths| {
                paths
                    .into_iter()
                    .map(|p| {
                        if let Some(rest) = p.strip_prefix("./").or_else(|| p.strip_prefix(".\\")) {
                            rest.to_owned()
                        } else {
                            p
                        }
                    })
                    .collect()
            });
        (attempt, paths)
    });
}
