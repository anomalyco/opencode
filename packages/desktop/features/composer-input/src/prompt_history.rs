//! The prompts you sent, which ↑ and ↓ and Shift+↑ in the composer recall (the suggestion
//! machine's browsing and history list, [`crate::suggestions`]), backed by
//! [`session_view::composer::history`] and kept in the app's database as one document
//! ([`PROMPT_HISTORY_DOCUMENT`]; long prompts are chunked there). The lists are per session:
//! ↑ recalls only the prompts sent in the session the composer sits on, and a session that
//! hasn't sent anything recalls nothing. The pre-scoping global list stays in the document's
//! `legacy` bucket on disk but is never recalled. The first frame doesn't draw it, so it comes
//! in after ([`PromptHistory::hydrate`]).

use std::collections::{BTreeMap, VecDeque};

use opencode_platform::storage;
use rune::{TextEdit, Waker};
use serde_json::{Value, json};

pub use opencode_platform::storage::DocLookup;
pub use session_view::composer::history::Entry;
use session_view::composer::history::{MAX_NORMAL_BYTES, MAX_SHELL_BYTES, PromptHistory as Inner};

/// Document key matching `opencode_storage::PROMPT_HISTORY_DOCUMENT`.
pub const PROMPT_HISTORY_DOCUMENT: &str = "opencode.global.dat:prompt-history.v1";

/// Combined raw-byte budgets over every session's lists plus the frozen legacy bucket — the
/// same totals the pre-scoping global lists had, so the document stays under `opencode-storage`'s
/// 4 MiB cap. Over budget, the least recently used session's lists are evicted whole. A legacy
/// bucket alone over budget leaves the document unsavable, keeping the on-disk copy untouched.
const MAX_TOTAL_NORMAL_BYTES: usize = MAX_NORMAL_BYTES;
const MAX_TOTAL_SHELL_BYTES: usize = MAX_SHELL_BYTES;

/// Stashed scopeless sends wait here for the session their draft promotes to; the bound keeps a
/// send whose session never arrives from pinning memory (the oldest is dropped past the cap).
const MAX_PENDING: usize = 8;

#[derive(Default)]
pub struct PromptHistory {
    /// Each session's lists, keyed by session id.
    sessions: BTreeMap<String, Inner<String>>,
    /// Session ids oldest-first, touched on every recorded send: the LRU eviction order.
    order: Vec<String>,
    /// The pre-scoping global list: kept on disk, never recalled.
    legacy: Inner<String>,
    /// Stands in for [`PromptHistory::entries`] so it can keep returning a reference.
    empty: Inner<String>,
    /// Scopeless sends awaiting the session their draft promotes to (`Incoming::Created`).
    pending: VecDeque<(Entry, bool)>,
    phase: Phase,
}

/// Whether the saved lists are in memory.
#[derive(Default)]
enum Phase {
    /// Not yet: the prompts sent meanwhile (oldest first) go on top of them once they are.
    /// `asked`: their read is on its way.
    Waiting { sent: Vec<Sent>, server_pending: Vec<(Option<String>, Vec<Entry>, bool)>, asked: bool },
    /// In memory: every send saves.
    Read,
    /// A run that keeps nothing.
    #[default]
    Off,
}

/// A prompt sent while the saved lists were still waiting on [`PromptHistory::hydrate`].
struct Sent {
    scope: Option<String>,
    entry: Entry,
    shell: bool,
}

impl PromptHistory {
    /// The saved lists when they're in memory already, else none until [`PromptHistory::hydrate`].
    /// `persists`: sends are saved.
    pub fn load(persists: bool) -> PromptHistory {
        let mut h = PromptHistory {
            sessions: BTreeMap::new(),
            order: Vec::new(),
            legacy: Inner::default(),
            empty: Inner::default(),
            pending: VecDeque::new(),
            phase: if persists {
                Phase::Waiting { sent: Vec::new(), server_pending: Vec::new(), asked: false }
            } else {
                Phase::Off
            },
        };
        h.hydrate(None);
        h
    }

    /// Whether saved prompt history is still waiting to be hydrated from storage.
    #[inline]
    pub fn needs_hydrate(&self) -> bool {
        matches!(self.phase, Phase::Waiting { .. })
    }

    /// Takes the saved lists once the storage has them in memory, the prompts sent since launch on
    /// top; the first time they aren't, asks for them (`waker` runs once they're in).
    pub fn hydrate(&mut self, waker: Option<Waker>) {
        let Phase::Waiting { asked, .. } = &mut self.phase else { return };
        if !storage::is_ready() {
            return;
        }
        let text = match storage::doc(PROMPT_HISTORY_DOCUMENT) {
            DocLookup::Ready(Some(text)) => Some(text),
            DocLookup::Ready(None) => None,
            DocLookup::Pending => {
                if !*asked && let Some(w) = waker {
                    *asked = true;
                    storage::load_docs(&[PROMPT_HISTORY_DOCUMENT], Box::new(move || w()));
                }
                return;
            }
        };
        let Phase::Waiting { sent, server_pending, .. } = std::mem::replace(&mut self.phase, Phase::Read) else { return };
        if let Some(text) = text {
            let (sessions, order, legacy) = parse_document(&text);
            self.sessions = sessions;
            self.order = order;
            self.legacy = legacy;
        }
        let mut changed = false;
        for Sent { scope, entry, shell } in sent {
            changed |= self.add_in(scope.as_deref(), entry, shell);
        }
        for (scope, batch, shell) in server_pending {
            changed |= self.merge_server(scope.as_deref(), batch, shell);
        }
        if changed {
            self.save();
        }
    }

    /// The session `scope`'s saved list: empty for a scopeless composer and for a session that
    /// hasn't sent a prompt yet. The legacy bucket is never returned.
    pub fn entries(&self, scope: Option<&str>, shell: bool) -> &VecDeque<Entry> {
        match scope.and_then(|s| self.sessions.get(s)) {
            Some(inner) => inner.entries(shell),
            None => self.empty.entries(shell),
        }
    }

    /// Records a sent prompt in session `scope` — the kept-but-unrecalled legacy bucket without
    /// one.
    pub fn add(&mut self, scope: Option<&str>, entry: Entry, shell: bool) -> bool {
        if let Phase::Waiting { sent, .. } = &mut self.phase {
            sent.push(Sent { scope: scope.map(str::to_owned), entry: entry.clone(), shell });
        }
        let changed = self.add_in(scope, entry, shell);
        if changed && matches!(self.phase, Phase::Read) {
            self.save();
        }
        changed
    }

    /// Drops a prompt whose send failed and returned to the composer (`removeHistoryEntry`,
    /// `entry.ts:67-76`), from every session's list and the legacy one.
    pub fn remove(&mut self, entry: &Entry, shell: bool) -> bool {
        if let Phase::Waiting { sent, .. } = &mut self.phase {
            sent.retain(|s| !(s.shell == shell && s.entry == *entry));
        }
        let mut changed = self.legacy.remove(entry, shell);
        for inner in self.sessions.values_mut() {
            changed |= inner.remove(entry, shell);
        }
        if changed && matches!(self.phase, Phase::Read) {
            self.save();
        }
        changed
    }

    /// Captures the composer's current prompt before a send attempt.
    pub fn capture(composer: &TextEdit, shell: bool) -> (Entry, bool) {
        (Entry::of(composer), shell)
    }

    /// Records a prompt captured before sending if sending emptied the composer.
    /// A send that failed or waits leaves the text, and records nothing.
    pub fn record_if_sent(&mut self, composer: &TextEdit, entry: Entry, shell: bool, scope: Option<&str>) {
        if composer.text.is_empty() && !entry.text.is_empty() {
            self.add(scope, entry, shell);
        }
    }

    /// Merges one delivered transcript page's user-message texts (oldest-first, as the
    /// transcript orders them) into `scope`'s session bucket as older history. Blanks are
    /// skipped; while storage hydrates the batches queue and flush in arrival order once the
    /// saved lists land. Returns true when a list changed.
    pub fn note_server_messages(&mut self, scope: Option<&str>, texts: &[String], shell: bool) -> bool {
        let batch: Vec<Entry> = texts
            .iter()
            .rev()
            .filter(|t| !t.trim().is_empty())
            .map(|t| Entry { text: t.clone(), pills: Vec::new() })
            .collect();
        if batch.is_empty() {
            return false;
        }
        if let Phase::Waiting { server_pending, .. } = &mut self.phase {
            server_pending.push((scope.map(str::to_owned), batch, shell));
            return false;
        }
        let changed = self.merge_server(scope, batch, shell);
        if changed && matches!(self.phase, Phase::Read) {
            self.save();
        }
        changed
    }

    fn merge_server(&mut self, scope: Option<&str>, batch: Vec<Entry>, shell: bool) -> bool {
        let Some(scope) = scope else {
            return self.legacy.add_older(&batch, shell);
        };
        let changed = self.sessions.entry(scope.to_owned()).or_default().add_older(&batch, shell);
        if changed {
            self.touch(scope);
            self.enforce_budget(Some(scope));
        }
        changed
    }

    /// Every stored list (legacy first, then each session, normal and shell), for byte accounting.
    pub fn for_each_list(&self, mut f: impl FnMut(&VecDeque<Entry>)) {
        f(self.legacy.entries(false));
        f(self.legacy.entries(true));
        for inner in self.sessions.values() {
            f(inner.entries(false));
            f(inner.entries(true));
        }
    }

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
        let stashed: Vec<(Entry, bool)> = self.pending.drain(..).collect();
        for (entry, shell) in stashed {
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

    fn add_in(&mut self, scope: Option<&str>, entry: Entry, shell: bool) -> bool {
        let Some(scope) = scope else {
            return self.legacy.add(entry, shell);
        };
        if entry.text.trim().is_empty() {
            return false;
        }
        let changed = self.sessions.entry(scope.to_owned()).or_default().add(entry, shell);
        if changed {
            self.touch(scope);
            self.enforce_budget(Some(scope));
        }
        changed
    }

    /// Moves `scope` to the newest end of the LRU order.
    fn touch(&mut self, scope: &str) {
        self.order.retain(|s| s != scope);
        self.order.push(scope.to_owned());
    }

    /// Evicts least-recently-used sessions whole until the combined raw bytes fit the budgets;
    /// `keep` — the session just written — is never evicted.
    fn enforce_budget(&mut self, keep: Option<&str>) {
        loop {
            let (normal, shell) = self.totals();
            if normal <= MAX_TOTAL_NORMAL_BYTES && shell <= MAX_TOTAL_SHELL_BYTES {
                return;
            }
            let Some(at) = self.order.iter().position(|s| Some(s.as_str()) != keep) else { return };
            let sid = self.order.remove(at);
            self.sessions.remove(&sid);
        }
    }

    fn totals(&self) -> (usize, usize) {
        let mut normal = 0usize;
        let mut shell = 0usize;
        for inner in std::iter::once(&self.legacy).chain(self.sessions.values()) {
            for e in inner.entries(false) {
                normal = normal.saturating_add(e.byte_len());
            }
            for e in inner.entries(true) {
                shell = shell.saturating_add(e.byte_len());
            }
        }
        (normal, shell)
    }

    fn save(&self) {
        storage::set_doc(PROMPT_HISTORY_DOCUMENT, Some(serialize_document(&self.sessions, &self.order, &self.legacy)));
    }
}

/// The on-disk document: `{"v":2,"sessions":{<sid>:{"normal":[…],"shell":[…]}},
/// "order":[oldest-first sids],"legacy":{…}}`. A pre-scoping v1 document (`{"normal":[…],
/// "shell":[…]}`) parses as the legacy bucket alone.
fn parse_document(text: &str) -> (BTreeMap<String, Inner<String>>, Vec<String>, Inner<String>) {
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(text) else {
        return (BTreeMap::new(), Vec::new(), Inner::default());
    };
    let mut sessions = BTreeMap::new();
    if let Some(Value::Object(map)) = root.get("sessions") {
        for (sid, v) in map {
            let inner = Inner::from_json(v);
            if !inner.entries(false).is_empty() || !inner.entries(true).is_empty() {
                sessions.insert(sid.clone(), inner);
            }
        }
    }
    let order = match root.get("order") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|sid| sessions.contains_key(*sid))
            .map(str::to_owned)
            .collect(),
        _ => sessions.keys().cloned().collect(),
    };
    let legacy = match root.get("legacy") {
        Some(v) => Inner::from_json(v),
        None => Inner::from_json(&Value::Object(root)),
    };
    (sessions, order, legacy)
}

fn serialize_document(sessions: &BTreeMap<String, Inner<String>>, order: &[String], legacy: &Inner<String>) -> String {
    let mut map = serde_json::Map::with_capacity(sessions.len());
    for (sid, inner) in sessions {
        map.insert(sid.clone(), inner.to_json());
    }
    let mut root = serde_json::Map::with_capacity(4);
    root.insert("v".to_owned(), json!(2));
    root.insert("sessions".to_owned(), Value::Object(map));
    root.insert("order".to_owned(), Value::Array(order.iter().map(|s| json!(s.as_str())).collect()));
    root.insert("legacy".to_owned(), legacy.to_json());
    serde_json::to_string(&Value::Object(root))
        .unwrap_or_else(|_| r#"{"v":2,"sessions":{},"order":[],"legacy":{"normal":[],"shell":[]}}"#.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(text: &str) -> Entry {
        Entry { text: text.to_owned(), pills: Vec::new() }
    }

    #[test]
    fn v1_document_parses_as_hidden_legacy() {
        let (sessions, order, legacy) = parse_document(r#"{"normal":[{"text":"old global","pills":[]}],"shell":[]}"#);
        assert!(sessions.is_empty());
        assert!(order.is_empty());
        assert_eq!(legacy.entries(false).len(), 1);
        assert_eq!(legacy.entries(false)[0].text, "old global");
    }

    #[test]
    fn v2_round_trip_preserves_sessions_order_and_legacy() {
        let mut sessions = BTreeMap::new();
        let mut a = Inner::default();
        assert!(a.add(entry("hello from a"), false));
        sessions.insert("ses_a".to_owned(), a);
        let legacy = Inner::default();
        let order = vec!["ses_a".to_owned()];
        let text = serialize_document(&sessions, &order, &legacy);
        let (parsed, parsed_order, parsed_legacy) = parse_document(&text);
        assert_eq!(parsed_order, order);
        assert_eq!(parsed["ses_a"].entries(false).len(), 1);
        assert!(parsed_legacy.entries(false).is_empty());
    }

    #[test]
    fn entries_are_isolated_per_session_and_scope() {
        let mut h = PromptHistory::load(false);
        h.add(Some("ses_a"), entry("prompt a1"), false);
        h.add(Some("ses_b"), entry("prompt b1"), false);
        h.add(Some("ses_a"), entry("prompt a2"), true);
        assert_eq!(h.entries(Some("ses_a"), false).len(), 1);
        assert_eq!(h.entries(Some("ses_a"), false)[0].text, "prompt a1");
        assert_eq!(h.entries(Some("ses_b"), false).len(), 1);
        assert_eq!(h.entries(Some("ses_a"), true).len(), 1);
        assert!(h.entries(Some("ses_b"), true).is_empty());
        assert!(h.entries(Some("ses_c"), false).is_empty());
        assert!(h.entries(None, false).is_empty());
    }

    #[test]
    fn none_scope_records_into_hidden_legacy() {
        let mut h = PromptHistory::load(false);
        h.add(None, entry("scopeless"), false);
        assert!(h.entries(None, false).is_empty());
        let text = serialize_document(&h.sessions, &h.order, &h.legacy);
        let (_, _, legacy) = parse_document(&text);
        assert_eq!(legacy.entries(false).len(), 1);
    }

    #[test]
    fn empty_entries_are_never_recorded() {
        let mut h = PromptHistory::load(false);
        assert!(!h.add(Some("ses_a"), entry("   "), false));
        assert!(h.entries(Some("ses_a"), false).is_empty());
    }

    #[test]
    fn remove_scans_every_bucket() {
        let mut h = PromptHistory::load(false);
        h.add(Some("ses_a"), entry("dup"), false);
        h.add(Some("ses_b"), entry("dup"), false);
        h.add(None, entry("dup"), false);
        assert!(h.remove(&entry("dup"), false));
        assert!(h.entries(Some("ses_a"), false).is_empty());
        assert!(h.entries(Some("ses_b"), false).is_empty());
    }

    #[test]
    fn lru_eviction_keeps_the_just_written_session() {
        let mut h = PromptHistory::load(false);
        // Two entry-capped (1 MiB) legacy fills exhaust the whole 2 MiB normal budget, since a
        // single oversized entry is capped to MAX_ENTRY_BYTES and alone never overflows it.
        let big = "x".repeat(MAX_TOTAL_NORMAL_BYTES);
        let big2 = "y".repeat(MAX_TOTAL_NORMAL_BYTES);
        h.legacy.add(entry(&big), false);
        h.legacy.add(entry(&big2), false);
        h.add(Some("ses_old"), entry("old session prompt"), false);
        h.add(Some("ses_new"), entry("new session prompt"), false);
        // ses_old is least recently used and over budget: evicted whole; ses_new (keep) survives.
        assert!(h.entries(Some("ses_old"), false).is_empty());
        assert_eq!(h.entries(Some("ses_new"), false).len(), 1);
    }

    #[test]
    fn note_server_messages_merges_borders_and_legacy() {
        let mut h = PromptHistory::load(false);
        h.add(Some("ses_a"), entry("local newest"), false);
        // Pages arrive oldest-first; the newest text of a page ends up right behind the
        // stored tail, and each later (older) page lands behind the previous one.
        let batch1: Vec<String> = vec!["s1".to_owned(), "s2".to_owned()];
        assert!(h.note_server_messages(Some("ses_a"), &batch1, false));
        let batch2: Vec<String> = vec!["s0".to_owned()];
        assert!(h.note_server_messages(Some("ses_a"), &batch2, false));
        let texts: Vec<&str> = h.entries(Some("ses_a"), false).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["local newest", "s2", "s1", "s0"]);
        assert!(!h.note_server_messages(Some("ses_a"), &batch1, false), "re-delivery is a no-op");
        assert!(h.entries(Some("ses_b"), false).is_empty());
        assert!(h.note_server_messages(None, &["hidden".to_owned()], false));
        assert!(h.entries(None, false).is_empty(), "legacy never surfaces");
    }

    #[test]
    fn note_server_messages_skips_blank_texts() {
        let mut h = PromptHistory::load(false);
        let blanks: Vec<String> = vec!["   ".to_owned(), "".to_owned()];
        assert!(!h.note_server_messages(Some("ses_a"), &blanks, false));
        assert!(h.entries(Some("ses_a"), false).is_empty());
    }

    #[test]
    fn note_server_messages_buffers_while_waiting_and_flushes_in_arrival_order() {
        let mut h = PromptHistory::load(false);
        h.phase = Phase::Waiting { sent: Vec::new(), server_pending: Vec::new(), asked: false };
        let batch1: Vec<String> = vec!["s1".to_owned(), "s2".to_owned()];
        assert!(!h.note_server_messages(Some("ses_a"), &batch1, false), "buffered batches report no change");
        let batch2: Vec<String> = vec!["s0".to_owned()];
        assert!(!h.note_server_messages(Some("ses_a"), &batch2, false));
        assert!(h.entries(Some("ses_a"), false).is_empty(), "nothing lands while hydrating");
        let Phase::Waiting { server_pending, .. } = std::mem::replace(&mut h.phase, Phase::Read) else {
            unreachable!()
        };
        let mut changed = false;
        for (scope, batch, shell) in server_pending {
            changed |= h.merge_server(scope.as_deref(), batch, shell);
        }
        assert!(changed);
        let texts: Vec<&str> = h.entries(Some("ses_a"), false).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["s2", "s1", "s0"]);
    }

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
}

#[cfg(test)]
mod e2e_flow_tests {
    use super::*;

    fn entry(text: &str) -> Entry {
        Entry { text: text.to_owned(), pills: Vec::new() }
    }

    /// End-to-end flow: sends land in per-session buckets, each session recalls only its own
    /// prompts, the document round-trips through storage shape unchanged, a pre-change v1
    /// document migrates to the hidden legacy bucket, and budget pressure evicts the oldest
    /// session while sparing the one just written.
    #[test]
    fn end_to_end_send_recall_migrate_evict_flow() {
        // 1. Sends in two sessions plus one scopeless send.
        let mut h = PromptHistory::load(false);
        h.record_if_sent(&TextEdit::new(""), entry("first in A"), false, Some("ses_a"));
        h.record_if_sent(&TextEdit::new(""), entry("second in A"), false, Some("ses_a"));
        h.record_if_sent(&TextEdit::new(""), entry("only in B"), false, Some("ses_b"));
        h.record_if_sent(&TextEdit::new(""), entry("no session"), false, None);
        // A non-empty composer means the send did not go through: nothing records.
        let busy = TextEdit::new("draft text");
        h.record_if_sent(&busy, entry("not sent"), false, Some("ses_a"));

        // 2. Per-session isolation.
        let a: Vec<&str> = h.entries(Some("ses_a"), false).iter().map(|e| e.text.as_str()).rev().collect();
        assert_eq!(a, vec!["first in A", "second in A"]);
        assert_eq!(h.entries(Some("ses_b"), false).len(), 1);
        assert!(h.entries(None, false).is_empty(), "legacy never surfaces in recall");

        // 3. Document round-trip: serialize exactly what save() would write, parse it back.
        let text = serialize_document(&h.sessions, &h.order, &h.legacy);
        assert!(text.contains("\"v\":2"));
        let (sessions, order, legacy) = parse_document(&text);
        assert_eq!(order, h.order);
        assert_eq!(sessions["ses_a"].entries(false).len(), 2);
        assert_eq!(sessions["ses_b"].entries(false).len(), 1);
        assert_eq!(legacy.entries(false).len(), 1);
        assert_eq!(legacy.entries(false)[0].text, "no session");

        // 4. v1 migration: a pre-change document becomes hidden legacy, nothing else.
        let (v1_sessions, v1_order, v1_legacy) =
            parse_document(r#"{"normal":[{"text":"ancient","pills":[]}],"shell":[{"text":"old shell","pills":[]}]}"#);
        assert!(v1_sessions.is_empty() && v1_order.is_empty());
        assert_eq!(v1_legacy.entries(false).len(), 1);
        assert_eq!(v1_legacy.entries(true).len(), 1);

        // 5. Victim choice: two sessions under budget evict nothing; one more write that
        // breaches the budget evicts the least recently used session, sparing the middle one
        // and the just-written one. The legacy fill sits 4 bytes under the entry cap (1 MiB) so
        // that after the LRU session is evicted the legacy fill, the middle session, and the
        // entry-capped fresh write fit the 2 MiB normal budget — only one eviction happens.
        let mut pressured = PromptHistory::load(false);
        pressured.legacy.add(entry(&"L".repeat(MAX_TOTAL_NORMAL_BYTES / 2 - 4)), false);
        pressured.add(Some("ses_old"), entry("old"), false);
        pressured.add(Some("ses_mid"), entry("mid"), false);
        assert!(!pressured.entries(Some("ses_old"), false).is_empty());
        assert!(!pressured.entries(Some("ses_mid"), false).is_empty());
        pressured.add(Some("ses_fresh"), entry(&"F".repeat(MAX_TOTAL_NORMAL_BYTES)), false);
        assert!(pressured.entries(Some("ses_old"), false).is_empty());
        assert!(!pressured.entries(Some("ses_mid"), false).is_empty());
        assert!(!pressured.entries(Some("ses_fresh"), false).is_empty());
    }
}

#[cfg(test)]
mod server_window_e2e_tests {
    use super::*;

    fn entry(text: &str) -> Entry {
        Entry { text: text.to_owned(), pills: Vec::new() }
    }

    fn texts(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    /// End-to-end flow: local sends front the window; successive server batches (newest page
    /// first, then older) append behind in arrival order with dedupe; blanks skip; the legacy
    /// scope stays hidden; and the 200-entry cap holds after a merge into a full window.
    #[test]
    fn end_to_end_sliding_window_merge_flow() {
        let mut h = PromptHistory::load(false);
        h.add(Some("ses_a"), entry("local older"), false);
        h.add(Some("ses_a"), entry("local newest"), false);

        // Open-page delivery: the newest server batch (oldest-first on the wire).
        assert!(h.note_server_messages(Some("ses_a"), &texts(&["srv 3", "srv 2", "srv 1"]), false));
        // Next older page.
        assert!(h.note_server_messages(Some("ses_a"), &texts(&["srv 0", "srv -1"]), false));
        // Newest-first: the latest local send sits at the front, batches append behind in
        // arrival order, each wire page landing reversed (newest of the page first).
        let order: Vec<&str> = h.entries(Some("ses_a"), false).iter().map(|e| e.text.as_str()).collect();
        assert_eq!(order, vec!["local newest", "local older", "srv 1", "srv 2", "srv 3", "srv -1", "srv 0"]);

        // Re-delivered page (reconnect) is a no-op.
        assert!(!h.note_server_messages(Some("ses_a"), &texts(&["srv 1"]), false));
        // Blanks never enter.
        assert!(!h.note_server_messages(Some("ses_a"), &texts(&["  "]), false));
        // Other sessions and the legacy scope are untouched / hidden.
        assert!(h.entries(Some("ses_b"), false).is_empty());
        assert!(h.note_server_messages(None, &texts(&["ancient"]), false));
        assert!(h.entries(None, false).is_empty());

        // Cap: a full 200-entry window plus an older batch stays at MAX.
        let mut full = PromptHistory::load(false);
        for i in 0..200 {
            let text = format!("p {i}");
            full.add(Some("ses_c"), entry(&text), false);
        }
        assert_eq!(full.entries(Some("ses_c"), false).len(), 200);
        full.note_server_messages(Some("ses_c"), &texts(&["older x", "older y"]), false);
        // A full window stays at MAX after the merge: the oldest tail is what the count cap
        // re-trims, so the window never grows past 200.
        assert_eq!(full.entries(Some("ses_c"), false).len(), 200);
        assert!(full.entries(Some("ses_c"), false).iter().any(|e| e.text == "p 0"));
    }
}
