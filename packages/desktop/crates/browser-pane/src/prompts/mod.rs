//! Explicit state machines for a browser tab's in-pane prompts, permissions, HTTP auth, and
//! pop-up blocking, matching upstream `#63002` (`packages/gui-plugins/src/browser/{dialog-machine,
//! prompt-machine,activation-delay,site-permissions,site-auth}.ts`).
//!
//! Every interactive button waits [`ACTIVATION_DELAY_MS`] (500 ms) after appearing or changing
//! before accepting presses (`InputGuard::Guarded` -> `InputGuard::Live`), so clicks or held keys
//! already in flight cannot accidentally accept a dialog, grant a permission, or open a pop-up.
//! Queued permission and auth gates coalesce concurrent requests by key so every held CEF callback
//! settles exactly once.

mod host;
pub use host::CopiedText;
mod permission;
mod store;
mod tab;

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use rune::time::Instant;

#[cfg(feature = "engine")]
pub(crate) use store::scrub_chromium_preferences_for_older_engine;
pub use store::{
    ACTIVATION_DELAY_MS, AGENT_PERMISSION_TIMEOUT_MS, InputGuard, MAX_SIGN_IN_ATTEMPTS,
    PROMPT_TEXT_MAX, PermissionScope, PermissionStore, REALM_TEXT_MAX, REPEAT_DIALOG_MS,
    SiteDecision, SitePermissions, SiteSetting, sanitize_prompt_text, sanitize_single_line_prompt,
    trustworthy_origin,
};

use crate::protocol::{AuthChallenge, DialogKind, PageDialog, PermissionKind, PermissionPrompt};

/// Common queue-entry interface shared by [`QueuedPermission`] and [`QueuedAuth`].
pub trait QueuedPrompt {
    fn primary_id(&self) -> u64;
    fn extra_ids(&self) -> &VecDeque<u64>;
    fn input(&self) -> InputGuard;
    fn input_mut(&mut self) -> &mut InputGuard;

    fn all_ids(&self) -> Vec<u64> {
        let extra = self.extra_ids();
        let mut ids = Vec::with_capacity(1 + extra.len());
        ids.push(self.primary_id());
        ids.extend(extra.iter().copied());
        ids
    }
}

/// Shared FIFO queue gate behind [`PermissionGate`] and [`AuthGate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptQueueGate<T> {
    Idle,
    Prompting { queue: VecDeque<T> },
}

impl<T> Default for PromptQueueGate<T> {
    fn default() -> Self { Self::Idle }
}

impl<T> PromptQueueGate<T> {
    pub fn active(&self) -> Option<&T> {
        match self { Self::Prompting { queue } => queue.front(), Self::Idle => None }
    }

    pub fn waiting_count(&self) -> usize {
        match self { Self::Prompting { queue } => queue.len().saturating_sub(1), Self::Idle => 0 }
    }

    fn push_entry(&mut self, entry: T) {
        match self {
            Self::Idle => *self = Self::Prompting { queue: VecDeque::from([entry]) },
            Self::Prompting { queue } => queue.push_back(entry),
        }
    }
}

impl<T: QueuedPrompt> PromptQueueGate<T> {
    pub fn armed(&self) -> bool { self.active().is_some_and(|item| item.input().is_live()) }

    pub fn take_active(&mut self, id: u64, now: Instant) -> Option<(T, Vec<u64>)> {
        let Self::Prompting { queue } = self else { return None };
        if queue.front().is_none_or(|item| item.primary_id() != id) { return None; }
        let item = queue.pop_front()?;
        let ids = item.all_ids();
        if let Some(next) = queue.front_mut() { *next.input_mut() = InputGuard::arm(now); } else { *self = Self::Idle; }
        Some((item, ids))
    }

    pub fn drain_all_ids(&mut self) -> Vec<u64> {
        let Self::Prompting { queue } = std::mem::take(self) else { return Vec::new() };
        queue.into_iter().flat_map(|item| item.all_ids()).collect()
    }

    pub fn rearm(&mut self, now: Instant) {
        if let Self::Prompting { queue } = self && let Some(head) = queue.front_mut() {
            *head.input_mut() = InputGuard::arm(now);
        }
    }
}

/// A tab's JavaScript dialog state (`dialog-machine.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogGate {
    Idle { stopped: bool, closed_at: Option<Instant> },
    Open { dialog: PageDialog, queue: VecDeque<PageDialog>, repeat: bool, input: InputGuard },
}

impl Default for DialogGate {
    fn default() -> Self { Self::Idle { stopped: false, closed_at: None } }
}

impl DialogGate {
    pub fn open(&self) -> Option<&PageDialog> {
        match self { Self::Open { dialog, .. } => Some(dialog), Self::Idle { .. } => None }
    }

    pub fn armed(&self) -> bool { matches!(self, Self::Open { input: InputGuard::Live, .. }) }

    pub fn wake_at(&self) -> Option<Instant> {
        match self { Self::Open { input, .. } => input.wake_at(), Self::Idle { .. } => None }
    }

    pub fn opened(&mut self, mut dialog: PageDialog, now: Instant) -> Option<(u64, bool, String)> {
        let scripted = dialog.kind != DialogKind::Leave;
        dialog.message = sanitize_prompt_text(&dialog.message, PROMPT_TEXT_MAX);
        dialog.default_text = sanitize_prompt_text(&dialog.default_text, PROMPT_TEXT_MAX);
        match self {
            Self::Idle { stopped: true, .. } if scripted => Some((dialog.id, false, String::new())),
            Self::Idle { closed_at, .. } => {
                let repeat = scripted && closed_at.is_some_and(|at| {
                    now.saturating_duration_since(at) <= Duration::from_millis(REPEAT_DIALOG_MS)
                });
                *self = Self::Open { dialog, queue: VecDeque::new(), repeat, input: InputGuard::arm(now) };
                None
            }
            Self::Open { queue, .. } => { queue.push_back(dialog); None }
        }
    }

    /// Answers the active dialog, returning the engine reply plus any auto-dismissed queued dialogs
    /// if the user chose to stop further scripted dialogs from this document.
    pub fn answer(&mut self, id: u64, accept: bool, text: String, stop: bool, now: Instant) -> Vec<(u64, bool, String)> {
        let Self::Open { dialog, queue, repeat, .. } = self else { return Vec::new() };
        if dialog.id != id { return Vec::new(); }
        let kind = dialog.kind;
        let stopped = stop && *repeat && kind != DialogKind::Leave;
        let reply = if kind == DialogKind::Prompt && accept { text } else { String::new() };
        let mut replies = vec![(id, accept, reply)];
        let mut remaining = std::mem::take(queue);
        let closed_at = (kind != DialogKind::Leave).then_some(now);
        while let Some(next) = remaining.pop_front() {
            if stopped && next.kind != DialogKind::Leave {
                replies.push((next.id, false, String::new()));
                continue;
            }
            let next_repeat = next.kind != DialogKind::Leave && closed_at.is_some();
            *self = Self::Open { dialog: next, queue: remaining, repeat: next_repeat, input: InputGuard::arm(now) };
            return replies;
        }
        *self = Self::Idle { stopped, closed_at };
        replies
    }

    /// A new document committed in the main frame: allow dialogs again (`dialog-machine.ts:182`).
    pub fn on_document_committed(&mut self) {
        if let Self::Idle { stopped, closed_at } = self { (*stopped, *closed_at) = (false, None); }
    }

    pub fn reset(&mut self) { *self = Self::default(); }

    pub fn rearm(&mut self, now: Instant) {
        if let Self::Open { input, .. } = self { *input = InputGuard::arm(now); }
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        match self { Self::Open { input, .. } => input.tick(now), Self::Idle { .. } => false }
    }
}

/// How the user answered a permission prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionDecision {
    AllowOnce,
    AllowAlways,
    BlockOnce,
    BlockAlways,
    /// Dismissed via "Not now" (`x`) or Escape: denies this request without recording anything in
    /// visit or kept decisions so the site can ask again (`prompts.tsx:468`, `page-prompts.ts:498`).
    Dismiss,
}

/// One queued site permission prompt; concurrent requests with the same `(origin, kinds, agent)`
/// coalesce into `extra_ids` so every held CEF callback settles when answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedPermission {
    pub key: String,
    pub request: PermissionPrompt,
    pub extra_ids: VecDeque<u64>,
    pub asked: u32,
    pub agent_driven: bool,
    pub input: InputGuard,
    pub expires_at: Option<Instant>,
}

impl QueuedPrompt for QueuedPermission {
    fn primary_id(&self) -> u64 { self.request.id }
    fn extra_ids(&self) -> &VecDeque<u64> { &self.extra_ids }
    fn input(&self) -> InputGuard { self.input }
    fn input_mut(&mut self) -> &mut InputGuard { &mut self.input }
}

/// A tab's queued site permission prompt state (`site-permissions.ts`, `prompt-machine.ts`).
pub type PermissionGate = PromptQueueGate<QueuedPermission>;

/// One queued HTTP auth challenge; concurrent challenges for the same `(origin, scheme)` coalesce
/// into `extra_ids` so every held CEF `AuthCallback` settles when answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedAuth {
    pub key: String,
    pub challenge: AuthChallenge,
    pub extra_ids: VecDeque<u64>,
    pub attempt: u8,
    pub asked: u32,
    pub input: InputGuard,
}

impl QueuedPrompt for QueuedAuth {
    fn primary_id(&self) -> u64 { self.challenge.id }
    fn extra_ids(&self) -> &VecDeque<u64> { &self.extra_ids }
    fn input(&self) -> InputGuard { self.input }
    fn input_mut(&mut self) -> &mut InputGuard { &mut self.input }
}

/// A tab's queued HTTP authentication prompt state (`site-auth.ts`, `prompt-machine.ts`).
pub type AuthGate = PromptQueueGate<QueuedAuth>;

impl AuthGate {
    pub fn wake_at(&self) -> Option<Instant> { self.active().and_then(|a| a.input.wake_at()) }

    pub fn push(&mut self, key: String, challenge: AuthChallenge, attempt: u8, now: Instant) {
        if let Self::Prompting { queue } = self
            && let Some((idx, item)) = queue.iter_mut().enumerate().find(|(_, a)| a.key == key)
        {
            item.extra_ids.push_back(challenge.id);
            item.attempt = item.attempt.max(attempt);
            item.asked = item.asked.saturating_add(1);
            if idx == 0 { item.input = InputGuard::arm(now); }
            return;
        }
        self.push_entry(QueuedAuth {
            key, challenge, extra_ids: VecDeque::new(), attempt, asked: 1, input: InputGuard::arm(now),
        });
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        match self {
            Self::Prompting { queue } => queue.front_mut().is_some_and(|a| a.input.tick(now)),
            Self::Idle => false,
        }
    }
}

/// A tab's blocked pop-up banner state (`activation-delay.ts`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum PopupGate {
    #[default]
    Idle,
    Blocked { url: String, count: u32, input: InputGuard },
}

impl PopupGate {
    pub fn blocked(&self) -> Option<(&str, u32, bool)> {
        match self {
            Self::Blocked { url, count, input } => Some((url.as_str(), *count, input.is_live())),
            Self::Idle => None,
        }
    }

    pub fn record(&mut self, url: String, now: Instant) {
        let count = match self { Self::Blocked { count, .. } => count.saturating_add(1), Self::Idle => 1 };
        *self = Self::Blocked { url, count, input: InputGuard::arm(now) };
    }

    pub fn dismiss(&mut self) -> bool { !matches!(std::mem::take(self), Self::Idle) }

    pub fn take_live_url(&mut self) -> Option<String> {
        let Self::Blocked { input, .. } = self else { return None };
        if !input.is_live() { return None; }
        let Self::Blocked { url, .. } = std::mem::take(self) else { return None };
        Some(url)
    }

    pub fn wake_at(&self) -> Option<Instant> {
        match self { Self::Blocked { input, .. } => input.wake_at(), Self::Idle => None }
    }

    pub fn rearm(&mut self, now: Instant) {
        if let Self::Blocked { input, .. } = self { *input = InputGuard::arm(now); }
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        match self { Self::Blocked { input, .. } => input.tick(now), Self::Idle => false }
    }
}

/// Who is driving a controlled browser tab (for honest UI copy in permission and notice bars).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TabDriver {
    /// An AI agent (native MCP browser RPC or built-in browser MCP tools).
    Agent,
    /// A third-party plugin, carrying its sanitized display name.
    Plugin(String),
}

impl TabDriver {
    pub fn plugin(name: &str) -> Self {
        let clean: String = sanitize_prompt_text(name, 64)
            .chars()
            .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
            .collect();
        let trimmed = clean.trim();
        Self::Plugin(if trimmed.is_empty() { "Plugin".to_owned() } else { trimmed.to_owned() })
    }
}

/// Why a controlled-tab or passkey notice bar is currently shown on a tab.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum BlockedGuardReason {
    /// Sign-in prompt or file picker was suppressed while a driver controls the tab.
    Action,
    /// Controlled actions were refused because the top-level origin holds clipboard, location, or
    /// notification access in the default profile; carries the refused URL for "Open in new tab".
    InheritedPermission { url: Option<String> },
    /// A site asked for a passkey or security key and the tab refused it (`webauthn-gate.ts`).
    /// `native == true` on Windows controlled tabs (offers "Open in new tab"); `native == false`
    /// on macOS/Linux (offers "Import sign-in" -> Settings > Browser).
    Passkey { native: bool, url: Option<String> },
}

/// Explicit state machine for a tab's dismissible controlled-tab or passkey notice banner,
/// pairing the displayed [`BlockedGuardReason`] with its 500 ms [`InputGuard`] activation delay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BlockedGuardBanner {
    #[default]
    Hidden,
    Shown { reason: BlockedGuardReason, guard: InputGuard },
}

impl BlockedGuardBanner {
    pub fn reason(&self) -> Option<&BlockedGuardReason> {
        match self { Self::Hidden => None, Self::Shown { reason, .. } => Some(reason) }
    }

    pub fn show(&mut self, reason: BlockedGuardReason, now: Instant) {
        if self.reason() != Some(&reason) {
            *self = Self::Shown { reason, guard: InputGuard::arm(now) };
        }
    }

    pub fn clear(&mut self) { *self = Self::Hidden; }
    pub fn is_armed(&self) -> bool { match self { Self::Hidden => true, Self::Shown { guard, .. } => guard.is_live() } }
    pub fn rearm(&mut self, now: Instant) { if let Self::Shown { guard, .. } = self { *guard = InputGuard::arm(now); } }
    pub fn wake_at(&self) -> Option<Instant> { match self { Self::Hidden => None, Self::Shown { guard, .. } => guard.wake_at() } }
    pub fn tick(&mut self, now: Instant) -> bool { match self { Self::Hidden => false, Self::Shown { guard, .. } => guard.tick(now) } }
}

/// Per-document WebAuthn/passkey refusal phase (`chromium.ts:807,892-893`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PasskeyDocPhase {
    #[default]
    Clean,
    /// Passkey refusal notice banner already shown once on this document.
    Noticed,
    /// Notice shown and agent interrupted once on this document; `pending_refusal` holds the
    /// one-shot site string until `take_agent_passkey_refused` consumes it.
    Interrupted { pending_refusal: Option<String> },
}

impl PasskeyDocPhase {
    /// Records a refused passkey request, returning `(ui_changed, show_banner)`.
    pub fn record_refusal(&mut self, agent_driven: bool, site: impl FnOnce() -> String) -> (bool, bool) {
        let show_banner = matches!(self, Self::Clean);
        let changed = match self {
            Self::Clean | Self::Noticed if agent_driven => {
                *self = Self::Interrupted { pending_refusal: Some(site()) };
                true
            }
            Self::Clean => { *self = Self::Noticed; true }
            Self::Noticed | Self::Interrupted { .. } => false,
        };
        (changed, show_banner)
    }

    pub fn take_agent_refusal(&mut self) -> Option<String> {
        match self { Self::Interrupted { pending_refusal } => pending_refusal.take(), Self::Clean | Self::Noticed => None }
    }
}

/// Per-document prompt flags cleared together on main-frame document change, engine reset, or
/// context switch (`chromium.ts:377,399,424,807,871,887,892-893,907`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentPromptState {
    /// True once the host has forwarded real user pointer/key input to the current document.
    pub document_input: bool,
    pub passkey: PasskeyDocPhase,
    /// One-shot pending agent interruption for a blocked native file picker (`file-choosers.ts:10`).
    pub agent_file_chooser_blocked: bool,
}

/// Official agent interruption message when a site requests a passkey (`webauthn-gate.ts:111-113`).
pub fn agent_passkey_refusal_message(site: Option<&str>) -> String {
    let who = site.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("The page");
    format!(
        "{who} asked for a passkey or security key (WebAuthn). The desktop browser refused it at once with NotAllowedError: agent tools cannot complete a passkey or security-key sign-in. The site may now offer another sign-in method; otherwise ask the user to sign in with their own browser and import the sign-in (Settings > Browser > Import from another browser). Then continue with browser.snapshot({{tabID}})."
    )
}

/// All prompt, permission, auth, and pop-up states owned by one `BrowserTab`.
#[derive(Clone, Debug, Default)]
pub struct TabPromptState {
    pub agent_driven: bool,
    /// Honest attribution for why this tab is controlled (`Agent` vs third-party `Plugin(name)`).
    pub driver: Option<TabDriver>,
    pub dialog: DialogGate,
    pub permission: PermissionGate,
    pub auth: AuthGate,
    pub popup: PopupGate,
    /// Per-visit temporary permission choices (cleared on top-level origin change or reset).
    pub visit_permissions: HashMap<(String, PermissionKind), SiteSetting>,
    /// Per-visit HTTP auth attempt counts keyed by `origin\nscheme` (`site-auth.ts`).
    pub auth_attempts: HashMap<String, u8>,
    /// Per-visit dismissed HTTP auth sites keyed by `origin\nscheme`.
    pub auth_dismissed: HashSet<String>,
    /// Last origin where an agent tab hit an HTTP auth challenge (`sign_in_required`).
    pub agent_auth_required: Option<String>,
    /// Count of blocked native file choosers on agent-driven tabs.
    pub file_chooser_blocked: u64,
    /// Active dismissible controlled-tab / passkey notice banner and its activation guard.
    pub blocked_guard: BlockedGuardBanner,
    /// Last seen main-frame `on_load_start` counter (`TabSnapshot::document`), immune to
    /// `history.replaceState` / `pushState` / hash changes.
    pub document: u64,
    /// Per-document input, passkey refusal, and file-chooser flags.
    pub doc: DocumentPromptState,
    /// Bumped on every input or navigation the person sends this tab, on any tab, driven or not.
    /// A plugin's close right ends at the first one (official `pane.ts:846,1245`: `userInput`).
    pub user_takeovers: u64,
}

/// A managed pop-up requested by a user-activated `window.open` / `target="_blank"` link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PopupRequest {
    pub opener_tab_id: u64,
    pub url: String,
    pub background: bool,
}
