//! Rewriting a session's queued prompts, as Desktop's `session/composer/queue.ts` does. The
//! server's inbox can't reorder, so a reorder or a queued edit re-admits the changed suffix under
//! new ids and only then cancels the originals (`rewrite`, `queue.ts:318-419`); a steered edit
//! admits its replacement and then cancels the original (`sendEdit`, `queue.ts:275-314`). Each
//! step reports its progress, so the app's queue machine knows how far a failed or timed-out
//! change got.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};

use super::{Prompt, Server, list, message_id};
use crate::async_task::BoxFuture;
use crate::wire_error::{WireError, WireKind};

/// How far a rewrite got (`MutationProgress` and the `mutation.*` events).
#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    /// Each inbox id the rewrite replaces, with the id admitted in its place (`mutation.moved`).
    Moved(Vec<(String, String)>),
    /// A step it can't take back is in flight (`stage = "committed"`).
    Committed,
    /// The edited prompt's replacement is admitted (`mutation.admitted`).
    Admitted,
    /// An inbox id the rewrite withdrew or cancelled (`progress.hidden`).
    Hidden(String),
}

/// An edit's replacement for `original`, in the rewrite of its queue position.
pub struct Replace {
    pub original: String,
    /// The admission body ([`edited_admission`]), without its id or delivery.
    pub admission: Value,
    /// The ids minted when the edit was confirmed, by the inbox id each replaces.
    pub moved: HashMap<String, String>,
}

struct SuffixPlan<'a> {
    current: Vec<&'a Value>,
    ordered: Vec<&'a Value>,
}

#[cold]
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn aborted_error() -> WireError {
    "aborted".into()
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn session_inbox_path(session: &str) -> String {
    format!("/api/session/{session}/inbox")
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn recent_messages_path(session: &str) -> String {
    format!("/api/session/{session}/message?limit=20&order=desc")
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_inbox_items(res: Result<Value, WireError>) -> Result<Vec<Value>, WireError> {
    res.map(|v| list(&v))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn inbox_has_id(res: Result<Vec<Value>, WireError>, id: &str) -> bool {
    res.is_ok_and(|items| items.iter().any(|i| i["id"] == id))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn page_has_stub_id(
    res: Result<(crate::model::WireMessagePage, super::ReadTiming), WireError>,
    id: &str,
) -> bool {
    res.is_ok_and(|(p, _)| p.stubs.iter().any(|s| s.id == id))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn prepare_admit(session: &str, id: &str, body: &Value) -> (String, Value) {
    let mut payload = body.clone();
    payload["id"] = id.into();
    (format!("/api/session/{session}/prompt"), payload)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn finish_unit(res: Result<Value, WireError>) -> Result<(), WireError> {
    res.map(|_| ())
}

fn is_queued_user(item: &Value) -> bool {
    item["type"] == "user" && item["delivery"] == "queue"
}

fn has_queued_control(pending: &[Value]) -> bool {
    pending.iter().any(|i| i["delivery"] == "queue" && i["type"] != "user")
}

fn queued_user_items(pending: &[Value]) -> Vec<&Value> {
    pending.iter().filter(|i| is_queued_user(i)).collect()
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn plan_rewrite_queue<'a>(
    pending: &'a [Value],
    order: Option<&[String]>,
    replace: Option<&Replace>,
    abort: &AtomicBool,
) -> Result<Option<SuffixPlan<'a>>, WireError> {
    if abort.load(Ordering::SeqCst) {
        return Err(aborted_error());
    }
    if has_queued_control(pending) {
        return Err("Queued control items block reordering".into());
    }
    let mut current = queued_user_items(pending);
    let mut ordered: Vec<&'a Value> = match order {
        Some(ids) => ids.iter().filter_map(|id| current.iter().find(|i| i["id"] == id.as_str()).copied()).collect(),
        None => current.clone(),
    };
    let original = replace.map(|r| r.original.as_str());
    // An edited prompt delivered meanwhile is no longer queued; fail so the edit draft stays.
    if ordered.len() != current.len() || original.is_some_and(|o| !current.iter().any(|i| i["id"] == o)) {
        return Err("Queued prompts changed before reordering".into());
    }
    let Some(changed) = ordered.iter().enumerate().position(|(k, i)| i["id"] != current[k]["id"] || original.is_some_and(|o| i["id"] == o)) else {
        return Ok(None);
    };
    Ok(Some(SuffixPlan { current: current.split_off(changed), ordered: ordered.split_off(changed) }))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn plan_restore_order(pending: &[Value], id: &str, at: usize) -> Option<Vec<String>> {
    let mut order: Vec<String> = pending
        .iter()
        .filter(|i| is_queued_user(i))
        .filter_map(|i| i["id"].as_str().map(str::to_owned))
        .collect();
    // Delivered already, or already where it was.
    let now = order.iter().position(|q| q == id)?;
    if at >= now {
        return None;
    }
    let restored = order.remove(now);
    order.insert(at, restored);
    Some(order)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn plan_rewrite_queue_first<'a>(
    pending: &'a [Value],
    id: &str,
    after: &[String],
    abort: &AtomicBool,
) -> Result<Option<SuffixPlan<'a>>, WireError> {
    if abort.load(Ordering::SeqCst) {
        return Err(aborted_error());
    }
    if has_queued_control(pending) {
        return Err("Queued control items block reordering".into());
    }
    let mut current = queued_user_items(pending);
    let Some(pos) = current.iter().position(|i| i["id"] == id) else {
        // Already delivered or cancelled on the server: nothing left to reorder.
        return Ok(None);
    };
    let insert_at = current
        .iter()
        .enumerate()
        .rev()
        .find(|&(k, i)| k != pos && after.iter().any(|a| i["id"] == a.as_str()))
        .map_or(0, |(k, _)| if k < pos { k + 1 } else { k });
    if insert_at == pos {
        return Ok(None);
    }
    let mut ordered = current.clone();
    let target = ordered.remove(pos);
    ordered.insert(insert_at, target);
    let Some(changed) = ordered.iter().enumerate().position(|(k, i)| i["id"] != current[k]["id"]) else {
        return Ok(None);
    };
    Ok(Some(SuffixPlan { current: current.split_off(changed), ordered: ordered.split_off(changed) }))
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn build_moved_pairs(ordered: &[&Value], replace: Option<&Replace>) -> Vec<(String, String)> {
    ordered
        .iter()
        .map(|i| {
            let id = id_of(i);
            let next = replace.and_then(|r| r.moved.get(&id).cloned()).unwrap_or_else(message_id);
            (id, next)
        })
        .collect()
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn suffix_admission(item: &Value, old: &str, replace: Option<&Replace>) -> Value {
    match replace.filter(|r| r.original == old) {
        Some(r) => with_delivery(&r.admission, "queue"),
        None => copy(&item["payload"]),
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn suffix_cancel_ids(current: &[&Value], reverse: bool) -> Vec<String> {
    if reverse {
        current.iter().rev().copied().map(id_of).collect()
    } else {
        current.iter().copied().map(id_of).collect()
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn validate_steer_edit(pending: &[Value], original: &str, abort: &AtomicBool) -> Result<(), WireError> {
    if !pending.iter().any(|i| i["id"] == original && is_queued_user(i)) {
        return Err("Queued prompt was delivered before the edit".into());
    }
    if abort.load(Ordering::SeqCst) {
        return Err(aborted_error());
    }
    Ok(())
}

// Cold queue-rewrite methods are outlined behind `BoxFuture` (`Pin<Box<dyn Future>>`, `+ Send` on
// native, `!Send`-compatible on `wasm32`) to keep duplicated `Server` HTTP futures out of callers.
// `progress` uses a separate `'p: 'a` because `&'a mut dyn FnMut(...)` is invariant in its bound.
impl Server {
    /// The session's inbox as the server lists it now, raw.
    pub async fn inbox_items(&self, session: &str) -> Result<Vec<Value>, WireError> {
        self.inbox_items_boxed(session).await
    }
    #[cold]
    #[inline(never)]
    fn inbox_items_boxed<'a>(&'a self, session: &'a str) -> BoxFuture<'a, Result<Vec<Value>, WireError>> {
        Box::pin(async move {
            let path = session_inbox_path(session);
            let res = self.read_media_refs(&path).await;
            drop(path);
            finish_inbox_items(res)
        })
    }

    /// Whether the server holds prompt `id`: in the inbox, or delivered among the newest messages.
    #[cold]
    #[inline(never)]
    fn holds_prompt<'a>(&'a self, session: &'a str, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            if inbox_has_id(self.inbox_items_boxed(session).await, id) {
                return true;
            }
            let path = recent_messages_path(session);
            let page = self.read_message_page(&path, true, false).await;
            drop(path);
            page_has_stub_id(page, id)
        })
    }

    /// Withdraws queued prompt `item`, failing with a 409 when it had already been delivered. The
    /// cancel answers 204 whether or not it withdrew anything (#56735), so only a 404 for the
    /// message itself proves it went; any other failed read fails the removal.
    pub async fn unqueue(&self, session: &str, item: &str) -> Result<(), WireError> {
        self.cancel_inbox(session, item).await?;
        match self.read_media_refs(&format!("/api/session/{session}/message/{item}")).await {
            Err(e) if e.status() == Some(404) => return Ok(()),
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let message = Some("It was already sent".to_owned());
        let kind = WireKind::Status { status: 409, tag: Some("Session.InboxConflictError".to_owned()), message };
        Err(WireError::new("DELETE", &format!("/api/session/{session}/inbox/{item}"), kind))
    }

    /// Admits `body` under `id` (`data.session.prompt`).
    #[cold]
    #[inline(never)]
    fn admit<'a>(&'a self, session: &'a str, id: &'a str, body: &'a Value) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            let (path, payload) = prepare_admit(session, id, body);
            let res = self.write("POST", &path, Some(payload)).await;
            drop(path);
            finish_unit(res)
        })
    }

    /// Re-admits the session's queued prompts from the first that moves, in `order` (the server's
    /// own order when `None`), with `replace` substituted for its original, then cancels the
    /// originals. A copy that fails withdraws the copies already in, so the queue is left as it
    /// was; once every copy is in, the originals go whatever it takes.
    pub async fn rewrite_queue(
        &self,
        session: &str,
        order: Option<&[String]>,
        replace: Option<&Replace>,
        abort: &AtomicBool,
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), WireError> {
        self.rewrite_queue_boxed(session, order, replace, abort, progress).await
    }
    #[cold]
    #[inline(never)]
    fn rewrite_queue_boxed<'a, 'p: 'a>(
        &'a self,
        session: &'a str,
        order: Option<&'a [String]>,
        replace: Option<&'a Replace>,
        abort: &'a AtomicBool,
        progress: &'a mut (dyn FnMut(Progress) + Send + 'p),
    ) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            if abort.load(Ordering::SeqCst) {
                return Err(aborted_error());
            }
            let pending = self.inbox_items_boxed(session).await?;
            let Some(plan) = plan_rewrite_queue(&pending, order, replace, abort)? else {
                return Ok(());
            };
            self.rewrite_suffix(session, &plan, replace, abort, progress).await
        })
    }

    /// Puts a removed prompt back (the "Removed from queue" toast's Undo): `body` admitted under
    /// `id`, then, if it was queued, moved back to index `at` among the queued prompts by
    /// re-admitting the suffix behind it, as a reorder does. Once it's in, a failed move leaves
    /// it last rather than out.
    pub async fn restore_queued(&self, session: &str, id: &str, body: &Value, at: usize) -> Result<(), WireError> {
        self.restore_queued_with_progress_boxed(session, id, body, at, &mut |_| {}).await
    }

    /// Like [`Self::restore_queued`], reporting the suffix rewrite even if it only partly succeeds.
    pub async fn restore_queued_with_progress(
        &self,
        session: &str,
        id: &str,
        body: &Value,
        at: usize,
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), WireError> {
        self.restore_queued_with_progress_boxed(session, id, body, at, progress).await
    }
    #[cold]
    #[inline(never)]
    fn restore_queued_with_progress_boxed<'a, 'p: 'a>(
        &'a self,
        session: &'a str,
        id: &'a str,
        body: &'a Value,
        at: usize,
        progress: &'a mut (dyn FnMut(Progress) + Send + 'p),
    ) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            if let Err(e) = self.admit(session, id, body).await
                && !self.holds_prompt(session, id).await
            {
                return Err(e);
            }
            if body["delivery"] != "queue" {
                return Ok(());
            }
            let pending = self.inbox_items_boxed(session).await?;
            let Some(order) = plan_restore_order(&pending, id, at) else {
                return Ok(());
            };
            drop(pending);
            // In and kept even if the move fails: last in the queue beats lost.
            self.rewrite_queue_boxed(session, Some(&order), None, &AtomicBool::new(false), progress).await.or(Ok(()))
        })
    }

    /// Moves queued prompt `id` ahead of the session's queued prompts — or immediately after the
    /// last still-queued item in `after` when an offline drain queued multiple queue-first prompts
    /// in order — by re-admitting the changed suffix against the server's live inbox.
    pub async fn rewrite_queue_first(
        &self,
        session: &str,
        id: &str,
        after: &[String],
        abort: &AtomicBool,
        progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<(), WireError> {
        self.rewrite_queue_first_boxed(session, id, after, abort, progress).await
    }
    #[cold]
    #[inline(never)]
    fn rewrite_queue_first_boxed<'a, 'p: 'a>(
        &'a self,
        session: &'a str,
        id: &'a str,
        after: &'a [String],
        abort: &'a AtomicBool,
        progress: &'a mut (dyn FnMut(Progress) + Send + 'p),
    ) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            if abort.load(Ordering::SeqCst) {
                return Err(aborted_error());
            }
            let pending = self.inbox_items_boxed(session).await?;
            let Some(plan) = plan_rewrite_queue_first(&pending, id, after, abort)? else {
                return Ok(());
            };
            self.rewrite_suffix(session, &plan, None, abort, progress).await
        })
    }

    #[cold]
    #[inline(never)]
    fn withdraw_replacements<'a, 'p: 'a>(
        &'a self,
        session: &'a str,
        replacements: &'a [String],
        progress: &'a mut (dyn FnMut(Progress) + Send + 'p),
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            for id in replacements {
                if self.cancel_inbox(session, id).await.is_ok() {
                    progress(Progress::Hidden(id.clone()));
                }
            }
        })
    }

    #[cold]
    #[inline(never)]
    fn rewrite_suffix<'a, 'p: 'a>(
        &'a self,
        session: &'a str,
        plan: &'a SuffixPlan<'a>,
        replace: Option<&'a Replace>,
        abort: &'a AtomicBool,
        progress: &'a mut (dyn FnMut(Progress) + Send + 'p),
    ) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            let moved = build_moved_pairs(&plan.ordered, replace);
            progress(Progress::Moved(moved.clone()));
            let mut replacements: Vec<String> = Vec::new();
            for (item, (old, id)) in plan.ordered.iter().zip(&moved) {
                let admission = suffix_admission(item, old, replace);
                // A rewrite stopped by its bound withdraws what it sent, as a failed one does.
                if abort.load(Ordering::SeqCst) {
                    drop(admission);
                    self.withdraw_replacements(session, &replacements, progress).await;
                    return Err(aborted_error());
                }
                // Recorded before sending: the server can admit a prompt whose response then fails.
                replacements.push(id.clone());
                let res = self.admit(session, id, &admission).await;
                drop(admission);
                if let Err(e) = res {
                    self.withdraw_replacements(session, &replacements, progress).await;
                    return Err(e);
                }
            }
            if abort.load(Ordering::SeqCst) {
                self.withdraw_replacements(session, &replacements, progress).await;
                return Err(aborted_error());
            }
            // Every copy is in, so the originals must go, however long that takes, or the queue
            // holds both.
            progress(Progress::Committed);
            if replace.is_some() {
                progress(Progress::Admitted);
            }
            drop(replacements);
            drop(moved);
            // An edit cancels last first: the strip shows each original until it goes, so its copies
            // never show out of order.
            let cancel_ids = suffix_cancel_ids(&plan.current, replace.is_some());
            for id in cancel_ids {
                self.cancel_inbox(session, &id).await?;
                progress(Progress::Hidden(id));
            }
            Ok(())
        })
    }

    /// A steered edit: `admission` steers under `id` in place of `original`, which then goes. An
    /// original the server delivered meanwhile keeps the edit draft instead of sending twice.
    pub async fn steer_edit(&self, session: &str, original: &str, id: &str, admission: &Value, abort: &AtomicBool, progress: &mut (dyn FnMut(Progress) + Send)) -> Result<(), WireError> {
        self.steer_edit_boxed(session, original, id, admission, abort, progress).await
    }
    #[cold]
    #[inline(never)]
    fn steer_edit_boxed<'a, 'p: 'a>(
        &'a self,
        session: &'a str,
        original: &'a str,
        id: &'a str,
        admission: &'a Value,
        abort: &'a AtomicBool,
        progress: &'a mut (dyn FnMut(Progress) + Send + 'p),
    ) -> BoxFuture<'a, Result<(), WireError>> {
        Box::pin(async move {
            if abort.load(Ordering::SeqCst) {
                return Err(aborted_error());
            }
            let pending = self.inbox_items_boxed(session).await?;
            validate_steer_edit(&pending, original, abort)?;
            // A steered replacement can be delivered before a withdrawal reaches it, so the bound
            // waits for the admission and the edit returns only if it really did not go out.
            progress(Progress::Committed);
            drop(pending);
            // An answer can be lost after the server admitted the steer: its receipt decides, so the
            // edit never both goes out and comes back to the composer.
            let body = with_delivery(admission, "steer");
            let admitted = self.admit(session, id, &body).await;
            drop(body);
            if let Err(e) = admitted
                && !self.holds_prompt(session, id).await
            {
                return Err(e);
            }
            progress(Progress::Admitted);
            // Cancelling is a no-op once the original is gone, so one retry is safe.
            if self.cancel_inbox(session, original).await.is_err() {
                self.cancel_inbox(session, original).await?;
            }
            progress(Progress::Hidden(original.to_owned()));
            Ok(())
        })
    }
}

fn id_of(item: &Value) -> String {
    item["id"].as_str().unwrap_or_default().to_owned()
}

/// Applies `delivery` (`"queue"` or `"steer"`) to an admission body
/// (`packages/app/src/session/composer/queue.ts:288-295, 308`): only `"queue"` sets `resume: false`;
/// `"steer"` omits `resume`.
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn with_delivery(admission: &Value, delivery: &str) -> Value {
    let mut body = admission.clone();
    body["delivery"] = delivery.into();
    if delivery == "queue" {
        body["resume"] = false.into();
    } else if let Some(obj) = body.as_object_mut() {
        obj.remove("resume");
    }
    body
}

/// The admission that puts back a queued prompt the server held as `payload`, as it was, with
/// `delivery`.
pub fn readmission(_session: &str, payload: &Value, delivery: &str) -> Value {
    with_delivery(&copy(payload), delivery)
}

/// A queued prompt re-admitted as it is (`packages/app/src/session/composer/queue.ts:375-393`).
/// `sessionID` is passed in the URL path only (`packages/protocol/src/groups/session.ts`).
fn copy(payload: &Value) -> Value {
    let mut body = json!({ "text": payload["text"], "delivery": "queue", "resume": false });
    if let Some(files) = payload["files"].as_array() {
        body["files"] = files.iter().map(|f| file_input(f, f.get("mention").cloned())).collect();
    }
    for key in ["agents", "skills", "metadata"] {
        if !payload[key].is_null() {
            body[key] = payload[key].clone();
        }
    }
    body
}

fn file_input(file: &Value, mention: Option<Value>) -> Value {
    let mut v = json!({ "uri": stored_uri(file) });
    // Prod uses `Schema.optionalKey` for `name`, rejecting explicit `null` with HTTP 400.
    if !file["name"].is_null() {
        v["name"] = file["name"].clone();
    }
    if !file["description"].is_null() {
        v["description"] = file["description"].clone();
    }
    if let Some(m) = mention.filter(|m| !m.is_null()) {
        v["mention"] = m;
    }
    v
}

/// A stored file re-admits by the URI it came from, so a `file://` reference keeps its
/// provenance instead of turning into an inline snapshot (`storedFileUri`).
fn stored_uri(file: &Value) -> String {
    if file["source"]["type"] == "uri"
        && let Some(uri) = file["source"]["uri"].as_str()
    {
        return uri.to_owned();
    }
    if let Some(uri) = file["uri"].as_str() {
        return uri.to_owned();
    }
    format!("data:{};base64,{}", file["mime"].as_str().unwrap_or_default(), file["data"].as_str().unwrap_or_default())
}

/// Whether a stored file is one the composer added itself (`isComposerAttachment`): those come
/// back to the composer when the prompt is edited; mentions and context files stay in the payload.
pub fn is_composer_file(file: &Value) -> bool {
    let source = &file["source"];
    let inline = source.is_null()
        || source["type"] == "inline"
        || source["uri"].as_str().is_some_and(|u| u.starts_with("data:") || u.starts_with("blob:"));
    if !inline {
        return false;
    }
    if file.get("mention").is_none_or(Value::is_null) {
        return true;
    }
    file["mime"].as_str().is_some_and(crate::model::Attachment::is_inline_media)
}

/// The text the queue shows and an edit loads (`queuedPromptText`).
pub fn queued_text(payload: &Value) -> String {
    // With a presentation (`readPromptPresentation`) a prompt holding only quotes or path
    // attachments reads as cards, not as its model-visible text.
    if let Some((display, comments)) = crate::quote::parse_metadata(&payload["metadata"]) {
        let refs = crate::mention::path_attachments(&payload["metadata"]).unwrap_or_default();
        if display.is_empty() && (!comments.is_empty() || !refs.is_empty()) {
            return String::new();
        }
    }
    match payload["metadata"]["displayText"].as_str().filter(|t| !t.is_empty()) {
        Some(t) => t.to_owned(),
        None => {
            let text = payload["text"].as_str().unwrap_or_default();
            if payload["metadata"].get("displayText").is_some() {
                return text.to_owned();
            }
            let comments = crate::prompt::metadata_comments(&payload["metadata"]);
            if comments.is_empty() {
                text.to_owned()
            } else {
                crate::prompt::strip_command_context(text, &comments).to_owned()
            }
        }
    }
}

/// The comments a queued prompt carries in its metadata, as quote cards for an edit.
pub fn queued_comments(payload: &Value) -> Vec<crate::quote::PromptComment> {
    match crate::quote::parse_metadata(&payload["metadata"]) {
        Some((_, comments)) => comments,
        None => crate::prompt::metadata_comments(&payload["metadata"]),
    }
}

fn listed<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map_or(&[], Vec::as_slice)
}

/// The admission that replaces a queued prompt with what the composer holds (`editedPromptInput`,
/// `queue.ts:524-608`). Removed attachments drop and added ones join; stored mentions and context
/// files the composer can't show stay while their mention text does. When the prompt carries a
/// presentation, the composer owns its comments (loaded into quote cards); otherwise any notes
/// appended to the original's model-visible text survive.
/// Mention offsets refer to `expanded`, before quote blocks and attachment lines are added.
pub fn edited_admission(payload: &Value, prompt: &Prompt, expanded: &str) -> Value {
    let request = prompt.body();
    let text = prompt.display_text.clone().unwrap_or_else(|| prompt.text.clone());
    let display = queued_text(payload);
    let original = payload["text"].as_str().unwrap_or_default();
    let commented = crate::quote::parse_metadata(&payload["metadata"]).is_some()
        || !crate::prompt::metadata_comments(&payload["metadata"]).is_empty()
        || !prompt.comments.is_empty();
    let notes = if commented {
        ""
    } else if !display.is_empty() && original.starts_with(&display) {
        &original[display.len()..]
    } else {
        ""
    };
    let mention = |m: &Value| -> Option<Value> {
        let t = m["text"].as_str()?;
        let at = expanded.find(t)?;
        let start = expanded[..at].encode_utf16().count();
        Some(json!({ "text": t, "start": start, "end": start + t.encode_utf16().count() }))
    };
    let mentioned = |v: &Value| v["mention"]["text"].as_str().is_none_or(|t| text.contains(t));
    let merge = |key: &str, same: &dyn Fn(&Value, &Value) -> bool, out: &dyn Fn(&Value) -> Value| -> Vec<Value> {
        let typed = listed(&request, key);
        listed(payload, key)
            .iter()
            .filter(|o| mentioned(o) && !typed.iter().any(|t| same(o, t)))
            .chain(typed.iter())
            .map(out)
            .collect()
    };
    // Prod uses `Schema.optionalKey` for `mention`, rejecting explicit `null` with HTTP 400.
    let agents = merge("agents", &|a, b| a["name"] == b["name"], &|a| {
        let mut v = json!({ "name": a["name"] });
        if let Some(m) = mention(&a["mention"]) {
            v["mention"] = m;
        }
        v
    });
    let skills = merge("skills", &|a, b| a["id"] == b["id"], &|s| {
        let mut v = json!({ "id": s["id"] });
        if let Some(m) = mention(&s["mention"]) {
            v["mention"] = m;
        }
        v
    });
    let typed = listed(&request, "files");
    let files: Vec<Value> = listed(payload, "files")
        .iter()
        .filter(|f| !is_composer_file(f) && mentioned(f) && !typed.iter().any(|t| t["uri"] == stored_uri(f).as_str()))
        .map(|f| file_input(f, mention(&f["mention"])))
        .chain(typed.iter().map(|f| {
            let mut v = json!({ "uri": f["uri"] });
            if !f["name"].is_null() {
                v["name"] = f["name"].clone();
            }
            if !f["mention"].is_null() {
                v["mention"] = f["mention"].clone();
            }
            v
        }))
        .collect();
    let mut metadata = payload["metadata"].as_object().cloned().unwrap_or_else(Map::new);
    // Presentation metadata reads only with a comments list; when the prompt carries one, the
    // composer's comments are the source of truth, otherwise the edit owns the legacy notes.
    metadata.insert(
        "comments".into(),
        if commented {
            Value::Array(prompt.comments.iter().map(crate::quote::PromptComment::json).collect())
        } else if notes.is_empty() {
            json!([])
        } else {
            payload["metadata"]["comments"].clone()
        },
    );
    metadata.insert("displayText".into(), text.clone().into());
    metadata.remove("catalogMentions");
    if let Some(items) = request["metadata"].get("catalogMentions") {
        metadata.insert("catalogMentions".into(), items.clone());
    }
    metadata.insert("attachments".into(), prompt.attachments.iter().map(crate::prompt::PathAttachment::json).collect());
    // `sessionID` is passed in the URL path only (`packages/protocol/src/groups/session.ts`).
    json!({
        "text": format!("{}{notes}", prompt.text),
        "files": files,
        "agents": agents,
        "skills": skills,
        "metadata": metadata,
    })
}
