//! Native Rune UI for browser prompt bars (blocked pop-ups, site permissions) and in-pane modal
//! dialogs (JS alert/confirm/prompt, "Leave site?", HTTP auth), matching official `e51247f626`
//! (`packages/gui-plugins/src/browser/prompts.tsx`).

mod bars;

pub use bars::view_bars;

use browser_pane::prompts::DialogGate;
use browser_pane::DialogKind;
use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Elevate;
use rune::{El, KeyEvent, Tx, col, el, icon, row, text};
use rune_kit::{ButtonVariant, TextInput};
use rune_theme_opencode::icons as ic;

use super::keys::{dismiss_modal, handle_modal_key};
use opencode_ui::palette::{Pal, kit};
use opencode_ui::style::{UI_MED, UI_SMALL};
use super::super::host::{BrowserSurfaceHost, browser_panel_key};
use super::{
    AUTH_CANCEL_KEY, AUTH_CARD_KEY, AUTH_PASS_KEY, AUTH_SUBMIT_KEY, AUTH_USER_KEY,
    PROMPT_CANCEL_KEY, PROMPT_CARD_KEY, PROMPT_INPUT_KEY, PROMPT_OK_KEY, PROMPT_STOP_KEY,
    active_open_browser_tab_id, clear_auth_for_tab, pane_modal_key,
};

fn toggle_dialog_stop(app: &mut dyn BrowserSurfaceHost, tab_id: u64, dialog_id: u64, tx: &mut Tx) {
    activate_prompt_tab(app, tab_id, tx);
    if app.prompts_untracked().dialogs.get(&tab_id).is_some_and(|f| f.id == dialog_id)
        && let Some(form) = app.prompts_mut().dialogs.get_mut(&tab_id)
    {
        form.stop = !form.stop;
    }
}

mod ops {
    use rune::{El, TextEdit, Tx, col};
    use rune_kit::ButtonVariant;

    use super::{
        AUTH_PASS_KEY, AUTH_USER_KEY, BrowserSurfaceHost, PROMPT_INPUT_KEY, Pal,
        answer_auth_if_armed, answer_dialog_if_armed, modal_frame, pane_modal_key, prompt_input,
        toggle_dialog_stop,
    };

    pub(super) struct ModalBtn<'a> {
        pub k: &'a rune_kit::Kit,
        pub label: &'a str,
        pub variant: ButtonVariant,
        pub tab_id: u64,
        pub id: u64,
    }

    pub(super) trait ModalOps: 'static {
        fn msg_scroller(&self, p: &Pal, tab_id: u64, content: El) -> El;
        fn dialog_input(&self, edit: &TextEdit, label: &str, pk: (&Pal, &rune_kit::Kit), ids: (u64, u64)) -> El;
        fn auth_user_input(&self, edit: &TextEdit, label: &str, pk: (&Pal, &rune_kit::Kit), ids: (u64, u64)) -> El;
        fn auth_pass_input(&self, edit: &TextEdit, label: &str, pk: (&Pal, &rune_kit::Kit), ids: (u64, u64)) -> El;
        fn wire_stop_toggle(&self, toggle: El, tab_id: u64, dialog_id: u64) -> El;
        fn dialog_btn(&self, btn: ModalBtn<'_>, accept: bool, read_input: bool) -> El;
        fn auth_btn(&self, btn: ModalBtn<'_>, submit: bool) -> El;
        fn frame(&self, p: &Pal, tab_id: u64, keys: (&'static str, &'static str), title: String, body: El) -> El;
    }

    const _: Option<&dyn ModalOps> = None;

    impl<H: BrowserSurfaceHost + 'static> ModalOps for H {
        fn msg_scroller(&self, p: &Pal, tab_id: u64, content: El) -> El {
            opencode_ui::scroller::scroller(pane_modal_key("browser-prompt-msg", tab_id))
                .build::<H>(p, col().w_full().max_h(160.0), content)
        }
        fn dialog_input(&self, edit: &TextEdit, label: &str, pk: (&Pal, &rune_kit::Kit), (tab_id, dialog_id): (u64, u64)) -> El {
            prompt_input(
                edit, label, false,
                move |app: &mut H| {
                    if !app.prompts_untracked().dialogs.get(&tab_id).is_some_and(|f| f.id == dialog_id) {
                        return None;
                    }
                    app.prompts_mut().dialogs.get_mut(&tab_id).map(|f| &mut f.input)
                },
                move |app: &mut H, _: &mut Tx| answer_dialog_if_armed(app, tab_id, dialog_id, true, true),
                pk, (tab_id, PROMPT_INPUT_KEY),
            )
        }
        fn auth_user_input(&self, edit: &TextEdit, label: &str, pk: (&Pal, &rune_kit::Kit), (tab_id, auth_id): (u64, u64)) -> El {
            prompt_input(
                edit, label, false,
                move |app: &mut H| {
                    if !app.prompts_untracked().auths.get(&tab_id).is_some_and(|f| f.id == auth_id) {
                        return None;
                    }
                    app.prompts_mut().auths.get_mut(&tab_id).map(|f| &mut f.user)
                },
                move |_: &mut H, tx: &mut Tx| {
                    tx.focus(pane_modal_key(AUTH_PASS_KEY, tab_id), true);
                },
                pk, (tab_id, AUTH_USER_KEY),
            )
        }
        fn auth_pass_input(&self, edit: &TextEdit, label: &str, pk: (&Pal, &rune_kit::Kit), (tab_id, auth_id): (u64, u64)) -> El {
            prompt_input(
                edit, label, true,
                move |app: &mut H| {
                    if !app.prompts_untracked().auths.get(&tab_id).is_some_and(|f| f.id == auth_id) {
                        return None;
                    }
                    app.prompts_mut().auths.get_mut(&tab_id).map(|f| &mut f.pass)
                },
                move |app: &mut H, _: &mut Tx| answer_auth_if_armed(app, tab_id, auth_id, true),
                pk, (tab_id, AUTH_PASS_KEY),
            )
        }
        fn wire_stop_toggle(&self, toggle: El, tab_id: u64, dialog_id: u64) -> El {
            toggle.on_press(move |app: &mut H, tx: &mut Tx| toggle_dialog_stop(app, tab_id, dialog_id, tx))
        }
        fn dialog_btn(&self, btn: ModalBtn<'_>, accept: bool, read_input: bool) -> El {
            let (tab_id, dialog_id) = (btn.tab_id, btn.id);
            opencode_ui::widgets::button(btn.label, btn.variant)
                .on_press(move |app: &mut H| answer_dialog_if_armed(app, tab_id, dialog_id, accept, read_input))
                .build(btn.k)
        }
        fn auth_btn(&self, btn: ModalBtn<'_>, submit: bool) -> El {
            let (tab_id, auth_id) = (btn.tab_id, btn.id);
            opencode_ui::widgets::button(btn.label, btn.variant)
                .on_press(move |app: &mut H| answer_auth_if_armed(app, tab_id, auth_id, submit))
                .build(btn.k)
        }
        fn frame(&self, p: &Pal, tab_id: u64, (key, refocus_key): (&'static str, &'static str), title: String, body: El) -> El {
            modal_frame::<H>(p, tab_id, key, refocus_key, title, body)
        }
    }
}

/// Centered in-pane modal (JS dialog or HTTP auth) rendered over the page surface.
#[inline]
pub fn view_modal<H: BrowserSurfaceHost + 'static>(s: &H, p: &Pal, tab_id: u64) -> Option<El> {
    view_modal_inner(s, s, p, tab_id)
}

#[inline(never)]
fn view_modal_inner(s: &dyn BrowserSurfaceHost, ops: &dyn ops::ModalOps, p: &Pal, tab_id: u64) -> Option<El> {
    let tab = s.browser().host.tab(tab_id)?;
    let k = &kit(p);
    let ui = s.prompts();

    if let DialogGate::Open { dialog, queue, repeat, .. } = &tab.prompts.dialog {
        let dialog_id = dialog.id;
        let kind = dialog.kind;
        let leave = kind == DialogKind::Leave;
        let waiting = queue.len();
        let dialog_form = ui.dialogs.get(&tab_id).filter(|f| f.id == dialog_id);
        let title = if leave {
            t!("rune.browser.prompt.leave.title").to_owned()
        } else {
            prompt_site(&dialog.origin, &tab.url)
        };
        let message = if leave {
            t!("rune.browser.prompt.leave.description").to_owned()
        } else {
            dialog.message.clone()
        };

        let mut body = col()
            .w_full()
            .gap(12.0)
            .child(text(title.clone()).font(UI_MED).color(p.text).wrap());
        if !message.is_empty() {
            if leave {
                body = body.child(text(message).font(opencode_ui::widgets::BODY).color(p.muted).wrap());
            } else {
                // Scrollable bounded page text (`prompts.tsx:434`: `max-h-[160px] overflow-y-auto`).
                body = body.child(ops.msg_scroller(
                    p,
                    tab_id,
                    text(message)
                        .font(opencode_ui::widgets::BODY)
                        .color(p.text)
                        .wrap_anywhere()
                        .selectable(true)
                        .selection_style(p.field_selection),
                ));
            }
        }
        if kind == DialogKind::Prompt {
            let fallback;
            let edit = match dialog_form {
                Some(form) => &form.input,
                None => {
                    fallback = rune::TextEdit::default();
                    &fallback
                }
            };
            body = body.child(ops.dialog_input(edit, t!("rune.browser.prompt.value"), (p, k), (tab_id, dialog_id)));
        }

        let mut start = row().gap(8.0).center_y().grow(1.0).shrink().min_w(0.0);
        if *repeat && !leave {
            let checked = dialog_form.is_some_and(|f| f.stop);
            let toggle = ops
                .wire_stop_toggle(
                    row()
                        .key(pane_modal_key(PROMPT_STOP_KEY, tab_id))
                        .role("checkbox")
                        .checked(checked)
                        .focusable(true)
                        .focus_default(p)
                        .radius(4.0).label_static(t!("rune.browser.prompt.stop")).gap(8.0).center_y(),
                    tab_id,
                    dialog_id,
                )
                .child(
                    el().w(14.0).h(14.0).radius(3.0)
                        .border(1.0, if checked { p.q.submit } else { p.border })
                        .fill(if checked { p.q.submit } else { p.bg_base })
                        .center()
                        .children(checked.then(|| icon(&ic::CHECK_SMALL, 12.0).color(p.q.submit_text))),
                )
                .child(text(t!("rune.browser.prompt.stop")).font(UI_SMALL).color(p.muted).wrap().grow(1.0).shrink().min_w(0.0));
            start = start.child(toggle);
        }
        start = start.children(waiting_badge(p, waiting));

        let mut footer = row().w_full().gap(8.0).pt(4.0).center_y().child(start);
        if kind != DialogKind::Alert {
            let cancel_label = if leave { t!("rune.browser.prompt.leave.stay") } else { t!("rune.browser.prompt.cancel") };
            footer = footer.child(
                ops.dialog_btn(ops::ModalBtn { k, label: cancel_label, variant: ButtonVariant::Ghost, tab_id, id: dialog_id }, false, false)
                    .key(pane_modal_key(PROMPT_CANCEL_KEY, tab_id)),
            );
        }
        let ok_label = if leave { t!("rune.browser.prompt.leave.leave") } else { t!("rune.browser.prompt.ok") };
        footer = footer.child(
            ops.dialog_btn(ops::ModalBtn { k, label: ok_label, variant: ButtonVariant::Contrast, tab_id, id: dialog_id }, true, kind == DialogKind::Prompt)
                .key(pane_modal_key(PROMPT_OK_KEY, tab_id)),
        );
        body = body.child(footer);

        let refocus = match kind {
            DialogKind::Prompt => PROMPT_INPUT_KEY,
            DialogKind::Alert => PROMPT_CARD_KEY,
            DialogKind::Confirm | DialogKind::Leave => PROMPT_CANCEL_KEY,
        };
        return Some(ops.frame(p, tab_id, (PROMPT_CARD_KEY, refocus), title, body));
    }

    if let Some(queued) = tab.prompts.auth.active() {
        let auth_id = queued.challenge.id;
        let failed = queued.attempt > 1;
        let waiting = tab.prompts.auth.waiting_count();
        let origin_host = short_host(&queued.challenge.origin);
        let host = if origin_host.is_empty() {
            queued.challenge.host.clone()
        } else {
            origin_host
        };
        let title = t!("rune.browser.prompt.auth.title", host = host);
        let mut body = col()
            .w_full()
            .gap(12.0)
            .child(text(title.clone()).font(UI_MED).color(p.text).wrap());
        if failed {
            body = body.child(
                text(t!("rune.browser.prompt.auth.failed"))
                    .font(opencode_ui::widgets::BODY)
                    .color(p.danger)
                    .wrap(),
            );
        }
        if !queued.challenge.realm.is_empty() {
            // First-strong isolates keep RTL realms from reordering surrounding copy (`prompts.tsx:335`).
            let isolated = format!("\u{2068}{}\u{2069}", queued.challenge.realm);
            body = body.child(
                text(t!("rune.browser.prompt.auth.realm", realm = isolated))
                    .font(opencode_ui::widgets::BODY)
                    .color(p.muted)
                    .wrap_anywhere(),
            );
        }
        let fallback;
        let (user_edit, pass_edit) = match ui.auths.get(&tab_id).filter(|f| f.id == auth_id) {
            Some(form) => (&form.user, &form.pass),
            None => {
                fallback = rune::TextEdit::default();
                (&fallback, &fallback)
            }
        };
        let user_field = ops.auth_user_input(user_edit, t!("rune.browser.prompt.auth.username"), (p, k), (tab_id, auth_id));
        let pass_field = ops.auth_pass_input(pass_edit, t!("rune.browser.prompt.auth.password"), (p, k), (tab_id, auth_id));
        let start = row().gap(8.0).center_y().grow(1.0).shrink().min_w(0.0).children(waiting_badge(p, waiting));
        let footer = row()
            .w_full().gap(8.0).pt(4.0).center_y()
            .child(start)
            .child(
                ops.auth_btn(ops::ModalBtn { k, label: t!("rune.browser.prompt.cancel"), variant: ButtonVariant::Ghost, tab_id, id: auth_id }, false)
                    .key(pane_modal_key(AUTH_CANCEL_KEY, tab_id)),
            )
            .child(
                ops.auth_btn(ops::ModalBtn { k, label: t!("rune.browser.prompt.auth.signIn"), variant: ButtonVariant::Contrast, tab_id, id: auth_id }, true)
                    .key(pane_modal_key(AUTH_SUBMIT_KEY, tab_id)),
            );
        body = body.child(user_field).child(pass_field).child(footer);

        return Some(ops.frame(p, tab_id, (AUTH_CARD_KEY, AUTH_USER_KEY), title, body));
    }

    None
}

fn waiting_badge(p: &Pal, waiting: usize) -> Option<El> {
    (waiting > 0).then(|| text(t!("rune.browser.prompt.waiting", count = waiting)).font(UI_SMALL).color(p.muted))
}

fn activate_prompt_tab(app: &mut dyn BrowserSurfaceHost, tab_id: u64, tx: &mut Tx) -> bool {
    if active_open_browser_tab_id(app) == Some(tab_id) {
        return false;
    }
    let key = browser_panel_key(tab_id);
    app.select_side_tab(&key, tx);
    app.focus_browser_page(tab_id);
    active_open_browser_tab_id(app) == Some(tab_id)
}

fn prompt_input<H: BrowserSurfaceHost + 'static>(
    edit: &rune::TextEdit,
    label: &str,
    secure: bool,
    on_edit: impl for<'a> Fn(&'a mut H) -> Option<&'a mut rune::TextEdit> + 'static,
    on_submit: impl Fn(&mut H, &mut Tx) + 'static,
    (p, k): (&Pal, &rune_kit::Kit),
    (tab_id, key): (u64, &'static str),
) -> El {
    let input = TextInput::new(edit).large().width(None).placeholder(label.to_owned()).label(label.to_owned()).selection_style(p.field_selection);
    let input = if secure { input.secure() } else { input };
    input
        .on_edit_opt(on_edit)
        .on_focus_change(move |app: &mut H, focused: bool, tx: &mut Tx| {
            if focused && activate_prompt_tab(app, tab_id, tx) {
                super::sync_ui(app, tx);
                tx.focus(pane_modal_key(key, tab_id), tx.focus_visible());
            }
        })
        .on_submit(on_submit)
        .build(k)
        .key(pane_modal_key(key, tab_id))
}

fn answer_dialog_if_armed(app: &mut dyn BrowserSurfaceHost, tab_id: u64, dialog_id: u64, accept: bool, read_input: bool) {
    let armed = app.browser().host.tab(tab_id).is_some_and(|t| {
        t.prompts.dialog.armed() && t.prompts.dialog.open().is_some_and(|d| d.id == dialog_id)
    });
    if armed {
        let (val, stop) = match app.prompts()
            .dialogs
            .get(&tab_id)
            .filter(|f| f.id == dialog_id)
        {
            Some(form) => (
                if read_input { form.input.text.clone() } else { String::new() },
                form.stop,
            ),
            None => (String::new(), false),
        };
        app.browser_mut().host.answer_dialog(tab_id, dialog_id, accept, val, stop);
    }
}

fn answer_auth_if_armed(app: &mut dyn BrowserSurfaceHost, tab_id: u64, auth_id: u64, submit: bool) {
    let armed = app.browser().host.tab(tab_id).is_some_and(|t| {
        t.prompts.auth.armed() && t.prompts.auth.active().is_some_and(|a| a.challenge.id == auth_id)
    });
    if armed {
        let creds = if submit {
            let Some(form) = app.prompts()
                .auths
                .get(&tab_id)
                .filter(|f| f.id == auth_id)
            else {
                return;
            };
            Some((form.user.text.clone(), form.pass.text.clone()))
        } else {
            None
        };
        clear_auth_for_tab(app, tab_id);
        app.browser_mut().host.answer_auth(tab_id, auth_id, creds);
    }
}

#[inline]
fn starts_with_ascii_icase(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn modal_frame<H: BrowserSurfaceHost + 'static>(
    p: &Pal,
    tab_id: u64,
    key: &'static str,
    refocus_key: &'static str,
    title: String,
    body: El,
) -> El {
    let mut card = col()
        .key(pane_modal_key(key, tab_id))
        .role("alertdialog")
        .focusable(true)
        // The card holds focus for its keys but draws no ring (`prompts.tsx:198` `outline: none`).
        .no_focus_ring()
        .label(title)
        .w_full()
        .max_w(480.0) // dialog-size: ok (in-pane browser prompt card matching upstream #63002 prompts.tsx width: min(100%, 480px))
        .padding(16.0)
        .radius(12.0)
        .fill(p.layer1)
        .elevate(p.overlay)
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| {
            handle_modal_key(s, tab_id, ev, tx, true)
        })
        .child(body);
    if !matches!(refocus_key, PROMPT_INPUT_KEY | AUTH_USER_KEY) {
        // Without a text input, keep modal initial focus on the dialog card rather than the backdrop.
        card = card.autofocus();
    }
    col()
        .key(pane_modal_key("browser-prompt-backdrop", tab_id))
        // Keep the backdrop out of the a11y tree (no extra unnamed `dialog` around `alertdialog`)
        // and out of Tab order, while scoping `.modal` here so its `on_press` stays clickable.
        .role("none")
        .tab_index(-1)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .padding(16.0)
        .fill(p.scrim)
        .modal(false, move |s: &mut H| dismiss_modal(s, tab_id))
        .modal_scope("browser-page-stack")
        // Swallow clicks on the dimmed page and keep keyboard focus inside the dialog (`prompts.tsx:174`).
        .on_press(move |app: &mut H, tx: &mut Tx| {
            if activate_prompt_tab(app, tab_id, tx) {
                super::sync_ui(app, tx);
                tx.focus(pane_modal_key(refocus_key, tab_id), false);
            } else if !super::is_modal_key(tx.focused()) {
                tx.focus(pane_modal_key(refocus_key, tab_id), false);
            }
        })
        .child(card)
}

/// UTF-8 safe left-elided authority display (up to 64 characters, keeping the registrable tail),
/// with bidi overrides and control characters stripped.
fn short_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.find(['/', '?', '#']).map_or(rest, |i| &rest[..i]);
    let clean = browser_pane::prompts::sanitize_single_line_prompt(authority, 256);
    if clean.len() <= 64 {
        return clean;
    }
    let tail_start = if clean.is_ascii() {
        Some(clean.len() - 63)
    } else {
        let mut rci = clean.char_indices().rev();
        rci.nth(62).and_then(|(idx, _)| rci.nth(1).map(|_| idx))
    };
    let Some(tail_start) = tail_start else {
        return clean;
    };
    let tail = &clean[tail_start..];
    let mut out = String::with_capacity('…'.len_utf8() + tail.len());
    out.push('…');
    out.push_str(tail);
    out
}

fn prompt_site(origin: &str, top_url: &str) -> String {
    if starts_with_ascii_icase(origin, "file:") || starts_with_ascii_icase(origin, "oc-preview:") {
        return t!("rune.browser.prompt.site.file").to_owned();
    }
    let orig = browser_pane::destination_origin(origin);
    let top = browser_pane::destination_origin(top_url);
    let embedded = if orig.is_some() {
        orig != top
    } else {
        // Empty, `about:srcdoc`, `data:`, or `blob:` dialog origins on a web page come from an
        // embedded/sandboxed frame rather than the top-level site (`review-rd-engine.md`).
        top.is_some() || (!origin.is_empty() && origin != top_url)
    };
    if let Some(o) = orig {
        let host = short_host(&o);
        return if embedded {
            t!("rune.browser.prompt.site.embedded", host = host)
        } else {
            t!("rune.browser.prompt.site.web", host = host)
        };
    }
    if embedded {
        t!("rune.browser.prompt.site.embeddedPage").to_owned()
    } else {
        t!("rune.browser.prompt.site.page").to_owned()
    }
}
