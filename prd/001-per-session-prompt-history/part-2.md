# PRD 001 — Amendment 2 (WS-3: command draft sends, critic blocker fix)

Date: 2026-12-23. Adds workstream WS-3 (wave 3) to the manifest in the main PRD. Decision source: the final critic gate returned REDO with one blocker; the fork owner chose the middle fix ("hold the message and file it when the server confirms the chat") over documenting the gap or changing the wire protocol.

## The blocker, precisely

`send.rs:411-414` diverts sends with `prompt.command.is_some()` to `AddMenu::send_command` before the plain draft path. That method's draft branch (`shell/menus/add_menu.rs:449-454`) writes `Write::Start { directory, prompt }` with no client-side session id and no `open_with`; the client worker creates the session asynchronously (`crates/opencode-kit/src/client/worker/writes.rs:403-428`) and announces it with `Incoming::Created(info, prompt.id)` (`writes.rs:410`). When `record_sent` reads `active_session_id()` right after the send, the route is still `Route::Draft`, so the scope is `None` and the prompt was recorded into the hidden `legacy` bucket — recalled nowhere, ever. Reachable from `lazy.rs:546` (`PendingSubmit::Command`) and the built-in slash path (`attachments/split/pending.rs:452`).

## The fix

The app already correlates `Incoming::Created` back to the originating draft send by `req_id`: `AddMenu::promote_created_impl` (`shell/menus/add_menu/pending.rs:69-122`) matches the `req_id` against the `pending_exec` queue and converts the draft tab into the session tab (`self.tabs[idx] = Tab::session_on(session, ...)` at line 109). WS-3 files history at that exact point:

1. The store (`features/composer-input/src/prompt_history.rs`) gains a bounded pending queue: `stash_pending(entry, shell)` holds a scopeless send's prompt (newest `MAX_PENDING = 8`, oldest dropped past the cap); `drain_pending_into(scope)` files every stashed prompt into `scope` via the existing `add_in`, clearing the queue, saving when `Phase::Read`, and riding the `Phase::Waiting` sent-replay while storage hydrates so the hydrate's `self.sessions = sessions` overwrite cannot lose drained entries.
2. `App::record_sent` (`apps/desktop/src/session/composer/prompt_history.rs`): when the post-send scope is `None` and the send emptied the composer, the entry goes to `stash_pending` instead of the legacy bucket. The legacy bucket therefore receives no new writes from the app; it remains the migration home for pre-change v1 documents (read-only) and the store-level `None`-scope guarantee stays tested.
3. `promote_created_impl`: immediately after the matched draft tab becomes a session tab, `drain_pending_into(session)` files everything stashed into the confirmed session.

Ordering is guaranteed: `record_sent`'s stash step runs synchronously when the send enqueues the write; `Incoming::Created` is drained from the inbox on a later frame, so promotion always drains after the stash.

Known residual, accepted and bounded: a send whose session creation fails leaves its stash queued; the 8-entry bound caps the memory, and a later promotion files it into that session (a misfile, not a loss). Two concurrent command draft sends before the first `Created` drains file both into the first session. Both are pathological relative to the fixed regression (a reachable, single-send path losing recall permanently) and are recorded here per the design-log methodology.

## Corrections to the main PRD

- Pre-Design Checkpoint item 4 and Questions & Answers #3 claimed draft sends choose the session id client-side and navigate synchronously. Verified true only for plain prompt sends (`send.rs:492-501` + `begin_start`'s `open_with`). Command sends from the draft page take the `Write::Start` path above. The main PRD's checkpoint item 4 and Q&A #3 are corrected in place; the code comment at `apps/desktop/src/session/composer/prompt_history.rs:18-19` is corrected by WS-3.
- Part-1's "worker judgment" deviations are appended below for the record.

## Deviations register (appended from the WS-0/WS-1/WS-2 runs, per critic)

1. `entries_are_isolated_per_session_and_scope`: the blueprint asserted a `ses_b` shell entry the blueprint's own adds never created; the worker fixed and strengthened the assertion.
2. Eviction tests: a single 2 MiB legacy fill is capped to `MAX_ENTRY_BYTES` (1 MiB) and can never breach the 2 MiB budget; the worker used two fills (WS-0 unit test) — WS-3 replaces the e2e step-5 block with the strictly stronger victim-choice version below.
3. `parse_document` legacy fallback wraps `Value::Object(root)`; the blueprint's `&root` on a `Map` would not compile.
4. The `caches.rs` test name was prefixed so the workstream's `prompt_history` verification filter actually executes it (the first run executed 0 tests).
5. The story's `scope` computation moved before the `slots.get_mut` borrow to satisfy borrowck (E0502); `active_session_id` does not touch that slot, semantics identical.
6. Trailing newline lost from `apps/desktop/src/session/composer/prompt_history.rs`; WS-3 restores it.

### [WS-3] Stash-and-file command draft sends

Turnkey blueprint. Working directory for all commands: `packages/desktop`. WS-0, WS-1, WS-2 must be complete. Do not explore; every change below is fully specified.

**File 1 — `packages/desktop/features/composer-input/src/prompt_history.rs`:**

1. Add the bound constant directly below `MAX_TOTAL_SHELL_BYTES`:

```rust
/// Stashed scopeless sends wait here for the session their draft promotes to; the bound keeps a
/// send whose session never arrives from pinning memory (the oldest is dropped past the cap).
const MAX_PENDING: usize = 8;
```

2. Add the field to `struct PromptHistory`, directly after `empty: Inner<String>,`:

```rust
    /// Scopeless sends awaiting the session their draft promotes to (`Incoming::Created`).
    pending: VecDeque<(Entry, bool)>,
```

(`VecDeque` is already imported; the struct derives `Default`, and `VecDeque::default()` is empty.)

3. Add the two methods to `impl PromptHistory`, directly after `for_each_list`:

```rust
    /// Holds a prompt whose send had no session scope yet: a command sent from the draft page
    /// creates its session on the server, so the `Incoming::Created` promotion files it later via
    /// [`PromptHistory::drain_pending_into`]. Bounded: the oldest stashed prompt is dropped past
    /// [`MAX_PENDING`].
    pub fn stash_pending(&mut self, entry: Entry, shell: bool) {
        if entry.text.trim().is_empty() {
            return;
        }
        self.pending.push_back((entry, shell));
        while self.pending.len() > MAX_PENDING {
            self.pending.pop_front();
        }
    }

    /// Files every stashed scopeless send into `scope` — the session a confirmed draft just
    /// promoted to — and clears the queue. Saves when the store is live; while storage is still
    /// hydrating, the entries ride the `Waiting` replay so the hydrate's list overwrite cannot
    /// lose them.
    pub fn drain_pending_into(&mut self, scope: &str) -> bool {
        let mut changed = false;
        for (entry, shell) in self.pending.drain(..) {
            if let Phase::Waiting { sent, .. } = &mut self.phase {
                sent.push(Sent { scope: Some(scope.to_owned()), entry: entry.clone(), shell });
            }
            changed |= self.add_in(Some(scope), entry, shell);
        }
        if changed && matches!(self.phase, Phase::Read) {
            self.save();
        }
        changed
    }
```

4. Extend the inline `mod tests` with:

```rust
    #[test]
    fn stash_pending_files_on_drain_and_stays_bounded() {
        let mut h = PromptHistory::load(false);
        h.stash_pending(entry("cmd one"), false);
        h.stash_pending(entry("cmd two"), true);
        assert!(h.entries(Some("ses_x"), false).is_empty());
        assert!(h.drain_pending_into("ses_x"));
        assert_eq!(h.entries(Some("ses_x"), false).len(), 1);
        assert_eq!(h.entries(Some("ses_x"), true).len(), 1);
        assert!(!h.drain_pending_into("ses_x"), "drain clears the queue");
        for i in 0..10 {
            h.stash_pending(entry(&format!("bulk {i}")), false);
        }
        h.drain_pending_into("ses_y");
        assert_eq!(h.entries(Some("ses_y"), false).len(), MAX_PENDING);
        assert!(h.entries(Some("ses_y"), false).iter().any(|e| e.text == "bulk 9"));
        assert!(!h.entries(Some("ses_y"), false).iter().any(|e| e.text == "bulk 0"));
    }
```

5. In `mod e2e_flow_tests`, replace the step-5 block of `end_to_end_send_recall_migrate_evict_flow` — from the `// 5. Budget pressure` comment through the final `assert_eq!(pressured.entries(Some("ses_fresh"), false).len(), 1);` — with the strictly stronger victim-choice version (no false eviction under budget, then least-recently-used evicted while the middle session survives):

```rust
        // 5. Victim choice: three sessions under budget evict nothing; one more write that
        // breaches the budget evicts the least recently used session, sparing the middle one
        // and the just-written one.
        let mut pressured = PromptHistory::load(false);
        pressured.legacy.add(entry(&"L".repeat(MAX_TOTAL_NORMAL_BYTES)), false);
        pressured.add(Some("ses_old"), entry("old"), false);
        pressured.add(Some("ses_mid"), entry("mid"), false);
        assert!(!pressured.entries(Some("ses_old"), false).is_empty());
        assert!(!pressured.entries(Some("ses_mid"), false).is_empty());
        pressured.add(Some("ses_fresh"), entry(&"F".repeat(MAX_TOTAL_NORMAL_BYTES)), false);
        assert!(pressured.entries(Some("ses_old"), false).is_empty());
        assert!(!pressured.entries(Some("ses_mid"), false).is_empty());
        assert!(!pressured.entries(Some("ses_fresh"), false).is_empty());
```

**File 2 — `packages/desktop/apps/desktop/src/session/composer/prompt_history.rs`:** replace the whole file with (restores the trailing newline the previous run lost, and corrects the scope comment):

```rust
//! Desktop host adapter for `opencode_feature_composer_input::prompt_history`
//! (`features/composer-input`).

pub use opencode_feature_composer_input::prompt_history::*;

use crate::App;

pub(crate) static PROMPTS: opencode_kernel::Slot<PromptHistory> = opencode_kernel::Slot::new();

impl App {
    /// Runs `send`, and records the prompt in the composer if that sent it (the composer is
    /// empty afterwards). A send that failed or waits leaves the text, and records nothing.
    pub fn record_sent(&mut self, send: impl FnOnce(&mut App)) {
        crate::model_prefs::ensure_prompt_history(self);
        let (entry, shell) = PromptHistory::capture(&self.composer, self.kernel.slots.get(&crate::add_menu::ADD_MENU).shell());
        send(self);
        crate::attachments::undo::trim(self);
        // The send lands the composer on its session — including a plain draft's, whose id is
        // chosen before the write. A command send from the draft page creates its session on the
        // server instead, so it has no scope yet: it waits in the store's pending queue and is
        // filed when the `Incoming::Created` promotion files it into the new session.
        let scope = self.active_session_id().map(str::to_owned);
        if self.composer.text.is_empty() && !entry.text.is_empty() {
            let prompts = self.kernel.slots.get_mut(&PROMPTS);
            match scope.as_deref() {
                Some(scope) => prompts.record_if_sent(&self.composer, entry, shell, Some(scope)),
                None => prompts.stash_pending(entry, shell),
            }
        }
    }
}
```

**File 3 — `packages/desktop/apps/desktop/src/shell/menus/add_menu/pending.rs`:** in `promote_created_impl`, immediately after the line `self.tabs[idx] = crate::tabs::Tab::session_on(session, active, "", directory);` (line 109), insert:

```rust
        // File any command-send prompts stashed while the draft had no session id yet.
        self.kernel.slots.get_mut(&crate::prompt_history::PROMPTS).drain_pending_into(session);
```

Nothing else in that function changes; the unmatched-`req_id` fallback (`promote_draft_only`) must NOT drain (stashed entries belong to command draft sends only).

Verification: `cd packages/desktop && cargo test -p opencode-feature-composer-input` must pass (the new stash/drain test plus all existing unit and e2e tests), and `cd packages/desktop && cargo check -p opencode-desktop` must compile the app wiring.

Dispatch note: the manifest's WS-3 entry was added after this file was first written; this append re-triggers the gate's manifest reload so the dispatcher sees WS-3. The e2e atomic-change wording follows the parser's E2E phrasing rule ("e2e flow tests") so wave 3 satisfies the final-wave E2E gate.