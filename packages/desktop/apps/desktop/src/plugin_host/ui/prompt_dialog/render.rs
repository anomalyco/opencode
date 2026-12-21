//! Draws the active host prompt dialog: its buttons, the select list and the filter field.

use opencode_ui::dialog::DialogSize;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::virtual_key::with_u64_key;
use opencode_ui::widgets::{BODY, Fit, button, dialog_window, sized_modal};
use rune::{Cx, El, TextStyle, Tx, col, el, row, spacer, text};
use rune_kit::{ButtonVariant, Kit, TextInput};

use super::machine::{PromptDialogEvent, PromptDialogState};
use super::model::{ActivePromptDialog, ActivePromptDialogKind, filtered_indices};
use super::{CANCEL_BTN_KEY, PROMPT_DIALOG, PROMPT_INPUT_KEY, SELECT_FILTER_KEY, dismiss, dispatch, key};
use crate::App;

const DIALOG_TITLE: TextStyle = TextStyle::new(15.0, 530.0).lh(20.0).tracking(-0.13);
const OPTION_LABEL: TextStyle = TextStyle::new(13.0, 500.0).lh(18.0);
const OPTION_DESC: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0);
const GROUP_LABEL: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0).tracking(0.05);

fn cancel_btn(label: String, k: &Kit) -> El {
    button(label, ButtonVariant::Ghost)
        .on_press(|s: &mut App, tx: &mut Tx| dismiss(s, tx))
        .build(k)
        .key(CANCEL_BTN_KEY)
}

fn accept_btn(label: String, variant: ButtonVariant, disabled: bool, autofocus: bool, btn_key: &'static str, k: &Kit) -> El {
    let btn = button(label, variant)
        .disabled(disabled)
        .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, PromptDialogEvent::Accept, Some(tx)))
        .build(k)
        .key(btn_key);
    if autofocus { btn.autofocus() } else { btn }
}

fn footer_row(cancel: Option<El>, primary: El) -> El {
    row().key("plugin-prompt-footer").w_full().padding(16.0).gap(8.0).child(spacer()).children(cancel).child(primary)
}

/// Renders the active host prompt dialog using `DialogSize::Normal`.
pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let PromptDialogState::Open { active, .. } = &s.kernel.slots.get(&PROMPT_DIALOG).state else {
        return Vec::new();
    };
    let k = &kit(p);
    let title = &active.meta.title;
    let body = active.meta.body.as_deref();
    let content = match &active.kind {
        ActivePromptDialogKind::Confirm(spec) => {
            let variant = if spec.destructive { ButtonVariant::Danger } else { ButtonVariant::Contrast };
            let cancel = cancel_btn(spec.cancel_label.clone(), k);
            let confirm = accept_btn(spec.confirm_label.clone(), variant, false, true, "plugin-prompt-confirm", k);
            vec![footer_row(Some(cancel), confirm)]
        }
        ActivePromptDialogKind::Alert(spec) => {
            let ok = accept_btn(spec.ok_label.clone(), ButtonVariant::Contrast, false, true, "plugin-prompt-ok", k);
            vec![footer_row(None, ok)]
        }
        ActivePromptDialogKind::Prompt { spec, input } => {
            let mut input_builder = TextInput::new(input)
                .large()
                .width(None)
                .placeholder(spec.placeholder.clone())
                .label(title.clone())
                .selection_style(p.field_selection)
                .on_edit_opt(|s: &mut App| {
                    if !s.kernel.slots.try_untracked(&PROMPT_DIALOG).is_some_and(|d| {
                        matches!(
                            &d.state,
                            PromptDialogState::Open {
                                active: ActivePromptDialog { kind: ActivePromptDialogKind::Prompt { .. }, .. },
                                ..
                            }
                        )
                    }) {
                        return None;
                    }
                    match &mut s.kernel.slots.get_mut(&PROMPT_DIALOG).state {
                        PromptDialogState::Open {
                            active: ActivePromptDialog { kind: ActivePromptDialogKind::Prompt { input, .. }, .. },
                            ..
                        } => Some(input.as_mut()),
                        _ => None,
                    }
                })
                .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, PromptDialogEvent::Accept, Some(tx)));
            if spec.secret {
                input_builder = input_builder.secure().dir(rune::Direction::Ltr);
            }
            let field = input_builder.build(k).key(PROMPT_INPUT_KEY).autofocus();
            let field_wrap = col().key("plugin-prompt-field-wrap").w_full().px(16.0).pt(4.0).pb(4.0).child(field);
            let cancel = cancel_btn(spec.cancel_label.clone(), k);
            let confirm = accept_btn(spec.confirm_label.clone(), ButtonVariant::Contrast, false, false, "plugin-prompt-confirm", k);
            vec![field_wrap, footer_row(Some(cancel), confirm)]
        }
        ActivePromptDialogKind::Select { spec, selected, filter } => {
            let visible = filtered_indices(&spec.options, filter.as_deref());
            let active_idx = if visible.contains(selected) { Some(*selected) } else { visible.first().copied() };
            let mut list = col().key("plugin-prompt-options").w_full().gap(2.0);
            let mut last_group: Option<&str> = None;
            for idx in visible.iter().copied() {
                let opt = &spec.options[idx];
                let grp = opt.group.as_deref().filter(|g| !g.is_empty());
                if grp != last_group {
                    last_group = grp;
                    if let Some(g) = grp {
                        let label = text(g.to_owned()).font(GROUP_LABEL).color(p.faint);
                        list = list.child(
                            with_u64_key("plugin-prompt-grp-", idx as u64, |k| row().key(k))
                                .w_full()
                                .px(10.0)
                                .pt(8.0)
                                .pb(2.0)
                                .child(label),
                        );
                    }
                }
                let mut item = with_u64_key("plugin-prompt-opt-", idx as u64, |k| col().key(k))
                    .role("option")
                    .label(opt.label.clone())
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .gap(2.0)
                    .radius(6.0)
                    .hover(p.hover)
                    .press(p.pressed)
                    .on_press(move |s: &mut App, tx: &mut Tx| dispatch(s, PromptDialogEvent::ChooseIndex(idx), Some(tx)))
                    .child(text(opt.label.clone()).font(OPTION_LABEL).color(p.text).w_full());
                if Some(idx) == active_idx {
                    item = item.fill(p.row_active);
                }
                if let Some(desc) = opt.description.as_ref().filter(|d| !d.is_empty()) {
                    item = item.child(text(desc.clone()).font(OPTION_DESC).color(p.muted).wrap().w_full());
                }
                list = list.child(item);
            }
            let scroll = session_view::scroller::scroller("plugin-prompt-select-scroll")
                .build::<App>(p, col().w_full().max_h(220.0).px(12.0), list);
            let cancel = cancel_btn(opencode_i18n::t!("common.cancel").to_owned(), k);
            let ok = opencode_i18n::t!("common.ok").to_owned();
            let confirm = accept_btn(ok, ButtonVariant::Contrast, visible.is_empty(), false, "plugin-prompt-confirm", k);
            let mut content = Vec::new();
            if let (Some(ph), Some(ed)) = (spec.placeholder.as_ref(), filter.as_deref()) {
                let search = TextInput::new(ed)
                    .width(None)
                    .placeholder(ph.clone())
                    .label(title.clone())
                    .selection_style(p.field_selection)
                    .on_edit_opt(|s: &mut App| {
                        if !s.kernel.slots.try_untracked(&PROMPT_DIALOG).is_some_and(|d| {
                            matches!(
                                &d.state,
                                PromptDialogState::Open {
                                    active: ActivePromptDialog { kind: ActivePromptDialogKind::Select { filter: Some(_), .. }, .. },
                                    ..
                                }
                            )
                        }) {
                            return None;
                        }
                        match &mut s.kernel.slots.get_mut(&PROMPT_DIALOG).state {
                            PromptDialogState::Open {
                                active: ActivePromptDialog { kind: ActivePromptDialogKind::Select { filter: Some(ed), .. }, .. },
                                ..
                            } => Some(ed.as_mut()),
                            _ => None,
                        }
                    })
                    .on_key(|s: &mut App, ev, tx| key(s, ev, tx))
                    .on_submit(|s: &mut App, tx: &mut Tx| dispatch(s, PromptDialogEvent::Accept, Some(tx)))
                    .build(k)
                    .key(SELECT_FILTER_KEY)
                    .autofocus();
                content.push(col().key("plugin-prompt-filter-wrap").w_full().px(16.0).pb(8.0).child(search));
            }
            content.push(el().key("plugin-prompt-select-wrap").w_full().child(scroll));
            content.push(footer_row(Some(cancel), confirm));
            content
        }
    };
    let card = shell_card(p, title, body, content);
    sized_modal("plugin-prompt-dialog", p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.effective_zoom()), card)
}

fn shell_card(p: &Pal, title: &str, body: Option<&str>, content: Vec<El>) -> El {
    let mut header = col()
        .key("plugin-prompt-header")
        .w_full()
        .padding(16.0)
        .gap(4.0)
        .child(text(title.to_owned()).font(DIALOG_TITLE).color(p.text).wrap().w_full());
    if let Some(body) = body.filter(|b| !b.is_empty()) {
        header = header.child(text(body.to_owned()).font(BODY).color(p.muted).wrap().w_full());
    }
    let inner = col().w_full().clip_rounded(6.0).child(header).children(content);
    col()
        .key("plugin-prompt-card")
        .role("dialog")
        .label(title.to_owned())
        .radius(6.0)
        .fill(p.layer1)
        .elevate(p.overlay)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| dismiss(s, tx))
        .child(inner)
}
