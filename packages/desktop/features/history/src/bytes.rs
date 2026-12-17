//! Export-time heap byte estimators for [`ForkState`], [`RewindState`], [`MessageNav`], and
//! [`JumpState`].

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use opencode_kit::client::{Mention, PathAttachment};
use opencode_kit::model::{Attachment, PromptComment};
use opencode_runtime::ContextFile;
use opencode_runtime::DehydratedFile;
use opencode_runtime::machines::{fork as fork_m, rewind as rewind_m, take_back as tb_m};

use crate::fork::ForkModal;
use crate::message_nav::jump::machine as jump_m;
use crate::message_nav::{Cursor, JumpState, MessageNav};
use crate::{ForkState, RewindState, SavedDraft};

#[inline]
fn hash_table_bytes<K, V>(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    let raw = cap
        .saturating_mul(8)
        .saturating_add(6)
        .saturating_div(7)
        .max(4);
    raw.checked_next_power_of_two()
        .unwrap_or(raw)
        .saturating_mul(size_of::<(K, V)>().saturating_add(1))
        .saturating_add(16)
}

#[inline]
fn opt_str_bytes(s: Option<&String>) -> usize {
    s.map_or(0, String::capacity)
}

fn attachment_bytes(att: &Attachment, seen_bytes: &mut HashSet<usize>) -> usize {
    let raw = if !att.bytes.is_empty()
        && seen_bytes.insert(Arc::as_ptr(&att.bytes).cast::<()>().addr())
    {
        att.bytes.len()
    } else {
        0
    };
    att.mime
        .capacity()
        .saturating_add(att.name.capacity())
        .saturating_add(raw)
        .saturating_add(opt_str_bytes(att.media.as_ref()))
}

fn prompt_comment_bytes(comment: &PromptComment) -> usize {
    match comment {
        PromptComment::Quote(q) => q
            .text
            .capacity()
            .saturating_add(opt_str_bytes(q.comment.as_ref())),
        PromptComment::File(f) => f
            .path
            .capacity()
            .saturating_add(f.comment.capacity())
            .saturating_add(opt_str_bytes(f.preview.as_ref()))
            .saturating_add(opt_str_bytes(f.id.as_ref())),
        PromptComment::Note(n) => n
            .origin
            .capacity()
            .saturating_add(n.label.capacity())
            .saturating_add(opt_str_bytes(n.title.as_ref()))
            .saturating_add(opt_str_bytes(n.subtitle.as_ref()))
            .saturating_add(opt_str_bytes(n.icon.as_ref()))
            .saturating_add(n.subject.capacity())
            .saturating_add(n.comment.capacity())
            .saturating_add(opt_str_bytes(n.href.as_ref()))
            .saturating_add(opt_str_bytes(n.live_subject.as_ref()))
            .saturating_add(opt_str_bytes(n.live_href.as_ref())),
    }
}

fn saved_draft_bytes(d: &SavedDraft, seen_bytes: &mut HashSet<usize>) -> usize {
    let mut total = d
        .entry
        .text
        .capacity()
        .saturating_add(
            d.entry
                .pills
                .capacity()
                .saturating_mul(size_of::<(Range<usize>, String)>()),
        )
        .saturating_add(d.files.capacity().saturating_mul(size_of::<Attachment>()))
        .saturating_add(
            d.dehydrated
                .capacity()
                .saturating_mul(size_of::<(usize, DehydratedFile)>()),
        )
        .saturating_add(
            d.paths
                .capacity()
                .saturating_mul(size_of::<PathAttachment>()),
        )
        .saturating_add(
            d.context
                .capacity()
                .saturating_mul(size_of::<ContextFile>()),
        )
        .saturating_add(
            d.quotes
                .capacity()
                .saturating_mul(size_of::<PromptComment>()),
        );
    for (_, id) in &d.entry.pills {
        total = total.saturating_add(id.capacity());
    }
    for f in &d.files {
        total = total.saturating_add(attachment_bytes(f, seen_bytes));
    }
    for (_, stub) in &d.dehydrated {
        total = total.saturating_add(stub.estimated_bytes());
    }
    for p in &d.paths {
        total = total
            .saturating_add(p.name.capacity())
            .saturating_add(p.mime.capacity())
            .saturating_add(p.path.capacity())
            .saturating_add(p.mentions.capacity().saturating_mul(size_of::<Mention>()));
        for m in &p.mentions {
            total = total.saturating_add(m.text.capacity());
        }
    }
    for c in &d.context {
        total = total.saturating_add(c.path.capacity());
    }
    for q in &d.quotes {
        total = total.saturating_add(prompt_comment_bytes(q));
    }
    total
}

fn rollback_bytes(rb: &rewind_m::Rollback<SavedDraft>, seen_bytes: &mut HashSet<usize>) -> usize {
    let mut total = opt_str_bytes(rb.revert.as_ref())
        .saturating_add(rb.stopped.capacity().saturating_mul(size_of::<String>()))
        .saturating_add(
            rb.draft
                .as_ref()
                .map_or(0, |d| saved_draft_bytes(d, seen_bytes)),
        )
        .saturating_add(
            rb.left
                .as_ref()
                .map_or(0, |d| saved_draft_bytes(d, seen_bytes)),
        );
    for s in &rb.stopped {
        total = total.saturating_add(s.capacity());
    }
    total
}

impl ForkState {
    /// Approximate heap bytes owned by the fork dialog and any in-flight fork draft.
    pub fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = self.search.text.capacity();
        if let ForkModal::Open { active, .. } = &self.modal {
            total = total.saturating_add(opt_str_bytes(active.as_ref()));
        }
        if let fork_m::State::Forking {
            session, boundary, ..
        } = &self.machine.state
        {
            total = total.saturating_add(session.capacity());
            if let fork_m::Boundary::Before { message, draft } = boundary {
                total = total
                    .saturating_add(message.capacity())
                    .saturating_add(saved_draft_bytes(draft, seen_bytes));
            }
        }
        total
    }
}

impl RewindState {
    /// Approximate heap bytes owned by per-session rewind/take-back state machines and recalled
    /// refusal keys, deduplicating shared `Attachment` payloads against `seen_bytes`.
    pub fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = hash_table_bytes::<(String, String), rewind_m::SessionRevert<SavedDraft>>(
            self.sessions.capacity(),
        )
        .saturating_add(
            self.taking
                .capacity()
                .saturating_mul(size_of::<tb_m::TakeBack<SavedDraft>>()),
        )
        .saturating_add(hash_table_bytes::<String, ()>(self.recalled.capacity()));
        if let Some((s, m)) = &self.menu {
            total = total
                .saturating_add(s.capacity())
                .saturating_add(m.capacity());
        }
        for ((srv, sid), rev) in &self.sessions {
            total = total
                .saturating_add(srv.capacity().saturating_add(sid.capacity()))
                .saturating_add(
                    rev.echoes_capacity()
                        .saturating_mul(size_of::<Option<String>>()),
                );
            for e in rev.echoes() {
                total = total.saturating_add(opt_str_bytes(e.as_ref()));
            }
            match &rev.state {
                rewind_m::State::Idle => {}
                rewind_m::State::Running { operation, .. } => match operation {
                    rewind_m::Operation::Withdraw { message, draft } => {
                        total = total
                            .saturating_add(message.capacity())
                            .saturating_add(saved_draft_bytes(draft, seen_bytes));
                    }
                    rewind_m::Operation::Rewind {
                        message,
                        prior,
                        draft,
                        restored,
                        rollback,
                    } => {
                        total = total
                            .saturating_add(message.capacity())
                            .saturating_add(opt_str_bytes(prior.as_ref()))
                            .saturating_add(saved_draft_bytes(draft, seen_bytes))
                            .saturating_add(saved_draft_bytes(restored, seen_bytes))
                            .saturating_add(rollback_bytes(rollback, seen_bytes));
                    }
                    rewind_m::Operation::Redo { rollback } => {
                        total = total.saturating_add(rollback_bytes(rollback, seen_bytes));
                    }
                    rewind_m::Operation::UndoRewind { prior, rollback } => {
                        total = total
                            .saturating_add(opt_str_bytes(prior.as_ref()))
                            .saturating_add(rollback_bytes(rollback, seen_bytes));
                    }
                },
                rewind_m::State::Restored {
                    boundary,
                    prior,
                    draft,
                    ..
                } => {
                    total = total
                        .saturating_add(boundary.capacity())
                        .saturating_add(opt_str_bytes(prior.as_ref()))
                        .saturating_add(saved_draft_bytes(draft, seen_bytes));
                }
                rewind_m::State::Doubtful { doubt, .. } => match doubt {
                    rewind_m::Doubt::Rewind {
                        boundary,
                        prior,
                        draft,
                        restored,
                    } => {
                        total = total
                            .saturating_add(boundary.capacity())
                            .saturating_add(opt_str_bytes(prior.as_ref()))
                            .saturating_add(saved_draft_bytes(draft, seen_bytes))
                            .saturating_add(saved_draft_bytes(restored, seen_bytes));
                    }
                    rewind_m::Doubt::Withdraw { message, draft } => {
                        total = total
                            .saturating_add(message.capacity())
                            .saturating_add(saved_draft_bytes(draft, seen_bytes));
                    }
                },
            }
        }
        for tb in &self.taking {
            total = total
                .saturating_add(tb.owner.server.capacity())
                .saturating_add(tb.owner.session.capacity())
                .saturating_add(tb.owner.message.capacity())
                .saturating_add(opt_str_bytes(tb.owner.previous.as_ref()));
            if let tb_m::State::Committing(d) | tb_m::State::HistoryOnly(d) = &tb.state {
                total = total.saturating_add(saved_draft_bytes(d, seen_bytes));
            }
        }
        for key in &self.recalled {
            total = total.saturating_add(key.capacity());
        }
        total
    }
}

impl MessageNav {
    /// Approximate heap bytes owned by the message-stepping cursor.
    pub fn estimated_bytes(&self) -> usize {
        match &self.cursor {
            Cursor::None => 0,
            Cursor::Selected {
                session,
                prompt,
                row,
                ..
            } => session
                .capacity()
                .saturating_add(prompt.capacity())
                .saturating_add(row.capacity()),
        }
    }
}

impl JumpState {
    /// Approximate heap bytes owned by the Jump to message dialog and its loaded prompt history.
    pub fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = self.search.text.capacity();
        if let Some(open) = self.machine.open_data() {
            if !open.server.0.is_empty()
                && seen_bytes.insert(Arc::as_ptr(&open.server.0).cast::<()>().addr())
            {
                total = total.saturating_add(open.server.0.len());
            }
            total = total
                .saturating_add(open.session.capacity())
                .saturating_add(opt_str_bytes(open.active.as_ref()));
        }
        let history = match &self.machine {
            jump_m::State::Ready { history, .. } => Some((history, None)),
            jump_m::State::Opening {
                history, target, ..
            } => Some((history, Some(target))),
            jump_m::State::Closed { .. }
            | jump_m::State::Loading { .. }
            | jump_m::State::Failed { .. } => None,
        };
        if let Some((prompts, target)) = history {
            total = total
                .saturating_add(
                    prompts
                        .capacity()
                        .saturating_mul(size_of::<jump_m::Prompt>()),
                )
                .saturating_add(opt_str_bytes(target));
            for p in prompts {
                total = total
                    .saturating_add(p.id.capacity())
                    .saturating_add(p.text.capacity());
            }
        }
        total
    }
}
