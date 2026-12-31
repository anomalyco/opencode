//! Clipboard images that must be converted to PNG on a worker thread before they can attach.

use std::sync::mpsc::{self, Receiver};

use opencode_kernel::Slot;
use rune::Tx;
use session_view::composer::attachments::{self, FallbackText};

use crate::App;

/// In-flight background PNG conversion awaiting UI-thread delivery.
struct PendingPaste {
    rx: Receiver<Option<Vec<u8>>>,
    draft: Option<String>,
    require_focused: bool,
    fallback: Option<FallbackText>,
}

/// Kernel slot holding in-flight clipboard image conversions (`0` new `App` fields).
#[derive(Default)]
pub(crate) struct PendingClipboard {
    in_flight: Vec<PendingPaste>,
}

pub(crate) static PENDING: Slot<PendingClipboard> = Slot::new();

/// Runs `png` on a worker thread and attaches the PNG it returns on a later tick (or pastes
/// `fallback` text if it returns `None`).
pub(crate) fn spawn(
    s: &mut App,
    name: &'static str,
    png: impl FnOnce() -> Option<Vec<u8>> + Send + 'static,
    draft: Option<String>,
    require_focused: bool,
    fallback: Option<FallbackText>,
    tx: &mut Tx,
) {
    let waker = rune::Tracked::untracked(&s.composer_ext.attach.store).waker.clone();
    let (send, recv) = mpsc::channel();
    let spawned = rune::task::spawn(name, move || {
        send.send(png()).ok();
        if let Some(wake) = waker {
            wake();
        }
    });
    if spawned.is_ok() {
        s.kernel.slots.get_mut(&PENDING).in_flight.push(PendingPaste {
            rx: recv,
            draft,
            require_focused,
            fallback,
        });
    } else if let Some(fb) = fallback {
        fb.apply(s, tx);
    }
}

/// Drains finished background conversions into the composer.
pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut settled: Vec<(usize, Option<Vec<u8>>)> = Vec::new();
    for (idx, item) in s.kernel.slots.untracked(&PENDING).in_flight.iter().enumerate() {
        match item.rx.try_recv() {
            Ok(png) => settled.push((idx, png)),
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => settled.push((idx, None)),
        }
    }
    if settled.is_empty() {
        return false;
    }
    let mut ready = Vec::with_capacity(settled.len());
    let in_flight = &mut s.kernel.slots.get_mut(&PENDING).in_flight;
    for (idx, png) in settled.into_iter().rev() {
        let item = in_flight.remove(idx);
        ready.push((item.draft, item.require_focused, png, item.fallback));
    }
    if in_flight.is_empty() {
        *in_flight = Vec::new();
    }
    ready.reverse();
    let mut changed = false;
    for (draft, require_focused, png, fallback) in ready {
        if !crate::type_to_compose::can_paste_in(s, &draft, require_focused) {
            continue;
        }
        if session_view::composer::ComposerHost::composer_shell_mode(s) {
            if let Some(fb) = fallback {
                fb.apply(s, tx);
                changed = true;
            }
            continue;
        }
        if let Some(png) = png {
            match attachments::try_attach_pasted_image(s, "image/png", "png", png) {
                attachments::PasteOutcome::Attached => {
                    tx.animated();
                    tx.follow_edge();
                    changed = true;
                }
                attachments::PasteOutcome::Rejected => {
                    tx.instant();
                    changed = true;
                }
                attachments::PasteOutcome::Unhandled => {
                    if let Some(fb) = fallback {
                        fb.apply(s, tx);
                        changed = true;
                    }
                }
            }
        } else if let Some(fb) = fallback {
            fb.apply(s, tx);
            changed = true;
        }
    }
    changed
}
