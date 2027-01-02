//! Sourced synthetic inputs share the console's scrolling, selection and copy controls.

use std::sync::Arc;

use opencode_kit::model::{self, Message, NoticeKind, Transcript};
use rune::{Direction, El, SurfaceFit, Tx, col, el, row, text, text_static};

use super::{ConsoleFold, Part, console_shell, log, section};
use crate::TimelineHost;
use crate::disclosure;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{TOOL_CODE, UI, UI_MED, arrow};

fn attribution(p: &Pal, prefix: &'static str, description: &str) -> El {
    row().key("trigger").center_y().gap(6.0).h(28.0).shrink().min_w(0.0)
        .child(text_static(prefix).key("prefix").font(UI).color(p.muted))
        .child(text(description).key("description").font(UI).color(p.text)
            .dir(Direction::Auto).shrink().min_w(0.0).truncate_fade().help(description))
}

pub(crate) fn pending_wake(p: &Pal, input: &model::ExternalInput) -> El {
    // Reserve the disclosure slot so the description stays put on delivery.
    let label = attribution(p, opencode_i18n::t!("ui.message.pending"), &input.description);
    row().w_full().justify_end().child(label.child(el().w(16.0)))
}

pub(crate) fn wake<S: TimelineHost>(s: &S, p: &Pal, t: &Transcript, row_key: &str, n: &model::Notice) -> El {
    let NoticeKind::External(input) = &n.kind else { return col() };
    let description = &input.description;
    // Delivery can also steer a running session. Only an explicit idle boundary
    // establishes a resume, even when the beginning of history hasn't loaded.
    let resumed = t.hot_index_of(&n.id).is_some_and(|i| {
        let idle = t.messages[..i].iter().rev().find_map(|m| match m {
            Message::Notice(n) => match n.kind {
                NoticeKind::Agent { .. } | NoticeKind::Model { .. } | NoticeKind::Moved { .. } | NoticeKind::Instructions { .. } => None,
                _ => Some(n.is_idle()),
            },
            _ => Some(false),
        });
        if idle != Some(true) { return false; }
        // A held watch can arrive with the user's next prompt. The saved
        // message has no resume flag, so don't credit it for that run.
        let next = t.messages[i + 1..].iter().find(|m| !matches!(m, Message::Notice(n) if !n.is_idle()));
        !matches!(next, Some(Message::User { .. }))
    });
    let prefix = if resumed { opencode_i18n::t!("rune.wake.resumed") } else { opencode_i18n::t!("rune.wake.received") };
    let key = format!("ev-{}", n.id);
    let open = s.expanded().contains(&key);
    let shutting = disclosure::is_shutting(s, &key);
    let trigger = attribution(p, prefix, description)
        .role("button").focusable(true).focus_default(p).expanded(open)
        .label(format!("{prefix} {description}"))
        .child(arrow(p, open))
        .on_press(disclosure::set_in_row::<S>(key, false, row_key.to_owned(), format!("{row_key}/wake/head/trigger"), 0.0));
    let root = col().key("wake").w_full().min_w(0.0).child(row().key("head").w_full().justify_end().child(trigger));
    if !open && !shutting { return root; }
    if input.oversized() {
        let note = text_static(opencode_i18n::t!("rune.wake.tooLarge")).font(UI).color(p.muted);
        let card = console_shell(p, col().w_full().px(12.0).py(12.0).child(note), ConsoleFold::Static, false);
        let body = disclosure::reveal(s.knobs(), col().w_full().pt(8.0).child(card));
        return root.child(disclosure::body_slot(body, shutting));
    }
    let view = View::current(s.expanded(), &n.id);
    let mut header = row().key("views").w_full().px(12.0).min_h(44.0).gap(16.0).center_y().flex_wrap();
    if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
        header = header.dir(Direction::Rtl);
    }
    for choice in [View::Payload, View::Input, View::Message] {
        header = header.child(choice.button::<S>(p, &t.session, &n.id, view));
    }
    if let Some(button) = preview(s, p, &n.id, input) {
        header = header.child(el().grow(1.0)).child(button);
    }

    // A delivered message is immutable. Keep its formatted output through streaming
    // redraws, but let the header update independently as the preview loads.
    let ver = (
        &t.session, &n.id, input.created, view.key(),
        (p.dark, p.theme, p.generation, p.readable, p.forced, rune::theme::blends_srgb()),
        opencode_i18n::locale().id(), rune::text::font_epoch(), opencode_ui::readability::stamp(),
        crate::scroller::device_scale().to_bits(), crate::copied::stamp_containing(s, &n.id),
    );
    let output = rune::memo(view.key(), ver, || {
        let Some(saved) = input.message(&n.id) else { return col() };
        let raw: Arc<str> = match view {
            View::Payload => {
                let payload = model::ExternalInput::event_payload(&saved);
                let data = payload.as_ref().unwrap_or(&saved["metadata"]);
                model::ExternalInput::formatted(data).into()
            }
            View::Input => saved["text"].as_str().unwrap_or_default().into(),
            View::Message => model::ExternalInput::formatted(&saved).into(),
        };
        // No link detection or terminal escape processing on untrusted event data.
        let words = log::visible_shared::<S>(p, &raw, Some(raw.clone()), TOOL_CODE, p.muted, false, 20.0);
        let part = Part { name: view.key(), fill: p.layer1, label: opencode_i18n::t!("ui.message.copy"), rule: true };
        section(s, p, &n.id, part, words, move |_| Some(raw.to_string()))
    });
    let stack = col().key("bash-body").w_full().child(header).child(output);
    let card = console_shell(p, stack, ConsoleFold::Static, false);
    let body = disclosure::reveal(s.knobs(), col().w_full().pt(8.0).child(card));
    root.child(disclosure::body_slot(body, shutting))
}

#[derive(Clone, Copy, PartialEq)]
enum View { Payload, Input, Message }

impl View {
    fn key(self) -> &'static str {
        match self { Self::Payload => "payload", Self::Input => "input", Self::Message => "message" }
    }

    fn current(expanded: &disclosure::Disclosures, id: &str) -> Self {
        [("wake-input-", Self::Input), ("wake-message-", Self::Message)].into_iter()
            .find_map(|(prefix, view)| expanded.get_prefixed(prefix, id)?.is_open().then_some(view))
            .unwrap_or(Self::Payload)
    }

    fn select(self, expanded: &mut disclosure::Disclosures, session: &str, id: &str) {
        let current = Self::current(expanded, id);
        if current == self { return; }
        if current != Self::Payload {
            expanded.remove_for(Some(session), &format!("wake-{}-{id}", current.key()));
        }
        if self != Self::Payload {
            expanded.insert_for(Some(session), format!("wake-{}-{id}", self.key()));
        }
    }

    fn button<S: TimelineHost>(self, p: &Pal, session: &str, id: &str, current: Self) -> El {
        let label = match self {
            Self::Payload => opencode_i18n::t!("rune.wake.payload"),
            Self::Input => opencode_i18n::t!("rune.wake.input"),
            Self::Message => opencode_i18n::t!("rune.wake.message"),
        };
        let (session, id) = (session.to_owned(), id.to_owned());
        let active = self == current;
        row().key(self.key()).role("radio").label_static(label).checked(active).focusable(true).focus_default(p)
            .h(32.0).center_y()
            .child(text_static(label).font(if active { UI_MED } else { UI }).color(if active { p.text } else { p.muted }))
            .on_press(move |s: &mut S, tx: &mut Tx| {
                self.select(s.expanded_mut(), &session, &id);
                tx.instant();
            })
    }
}

fn preview<S: TimelineHost>(s: &S, p: &Pal, id: &str, input: &model::ExternalInput) -> Option<El> {
    let file = input.image()?.clone();
    let image = s.media_store().image_sized(&file, 42.0).filter(|i| i.is_ready() && i.error().is_none())?;
    let label = opencode_i18n::t!("rune.wake.image");
    let key = format!("wake-image-{id}");
    Some(row().key("preview").role("button").label_static(label).focusable(true).focus_default(p)
        .center_y().gap(7.0).h(32.0)
        .child(el().size(42.0, 24.0).radius(4.0).pixels_fit(image.pixels(), SurfaceFit::Fill))
        .child(text_static(label).font(UI).color(p.muted))
        .on_press(move |s: &mut S, tx: &mut Tx| {
            crate::images::view_image(s, &key, std::slice::from_ref(&file), 0, tx);
        }))
}
