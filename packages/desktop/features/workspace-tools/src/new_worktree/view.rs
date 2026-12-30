//! Trigger and base-branch picker views for creating a new worktree.

use opencode_ui::dialog as dlg;
use opencode_ui::focus::FocusExt as _;
use opencode_ui::keymap::Bind;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::style::UI;
use rune::{Align, Color, El, Side, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::{
    CHECKOUT, NewWorktreeHost, TRIGGER, TriggerBranch, active_branch, branch_rows, draft_base,
    source_dir, toggle_branch_picker,
};

mod picker_ops {
    use std::marker::PhantomData;

    use opencode_ui::palette::Pal;
    use rune::{El, Tx};

    use super::super::{
        NewWorktreeHost, branch_picker_key, branch_search_changed, choose_branch,
        clear_branch_search, close_branch_picker, close_branch_picker_outside, hover_branch,
    };

    pub(super) struct Wire<H>(PhantomData<fn(&mut H)>);

    pub(super) const fn wire<H: NewWorktreeHost + 'static>() -> Wire<H> {
        Wire(PhantomData)
    }

    pub(super) trait PickerOps: 'static {
        fn wire_input(&self, input: El) -> El;
        fn wire_clear(&self, btn: El) -> El;
        fn wire_row(&self, row: El, branch: String) -> El;
        fn wire_surface(&self, surface: El) -> El;
        fn build_scroll(&self, p: &Pal, vp: El, list: El) -> El;
        fn wire_scrim(&self, scrim: El) -> El;
    }

    const _: Option<&dyn PickerOps> = None;

    impl<H: NewWorktreeHost + 'static> PickerOps for Wire<H> {
        fn wire_input(&self, input: El) -> El {
            input
                .on_edit(|s: &mut H| &mut s.new_worktree_mut().picker.search)
                .on_input_change(|s: &mut H, tx: &mut Tx| branch_search_changed(s, tx))
                .on_input_key(|s: &mut H, ev, tx| branch_picker_key(s, ev, tx))
        }

        fn wire_clear(&self, btn: El) -> El {
            btn.on_press(|s: &mut H, tx: &mut Tx| clear_branch_search(s, tx))
        }

        fn wire_row(&self, row: El, branch: String) -> El {
            let hover = branch.clone();
            row.on_hover_change(move |s: &mut H, inside, tx: &mut Tx| hover_branch(s, &hover, inside, tx))
                .on_press(move |s: &mut H, tx: &mut Tx| choose_branch(s, branch.clone(), tx))
        }

        fn wire_surface(&self, surface: El) -> El {
            surface
                .on_escape(|s: &mut H, tx: &mut Tx| close_branch_picker(s, tx))
                .modal_tx(true, |s: &mut H, tx: &mut Tx| close_branch_picker_outside(s, tx))
                .on_background_press(|_: &mut H| {})
        }

        fn build_scroll(&self, p: &Pal, vp: El, list: El) -> El {
            opencode_ui::scroller::scroller("branch-picker-scroll")
                .bar(opencode_ui::scroller::Bar::MenuScroll)
                .build::<H>(p, vp, list)
        }

        fn wire_scrim(&self, scrim: El) -> El {
            scrim.on_background_press(|s: &mut H, tx: &mut Tx| close_branch_picker_outside(s, tx))
        }
    }
}

fn trigger_shell(host: &dyn NewWorktreeHost, p: &Pal, current: TriggerBranch<'_>) -> El {
    let open = host.new_worktree().picker.is_open();
    let display = draft_base(host).map_or(current, TriggerBranch::Branch);
    branch_trigger(p, display, open)
}

pub fn branch_trigger(p: &Pal, display: TriggerBranch<'_>, open: bool) -> El {
    let label = match display {
        TriggerBranch::Branch(branch) => Some(opencode_i18n::t!("session.new.workspace.fromBranch", branch = branch)),
        TriggerBranch::Unresolved => Some(opencode_i18n::t!("rune.branch.choose").to_owned()),
        TriggerBranch::Pending | TriggerBranch::Skeleton => None,
    };
    let skeleton = matches!(display, TriggerBranch::Skeleton)
        .then(|| el().key("branch-skeleton").size(48.0, 8.0).radius(4.0).fill(p.layer2).a11y_hidden());
    let el = row()
        .key(TRIGGER).role("button").label_static(opencode_i18n::t!("rune.branch.choose")).expanded(open)
        .focus_inset(p)
        .hover_group().h(28.0).max_w(220.0).shrink().min_w(0.0).px(6.0).gap(6.0).center_y().radius(4.0)
        .fill(if open { p.pressed } else { Color::TRANSPARENT })
        .hover(if open { Color::TRANSPARENT } else { p.hover })
        .busy(matches!(display, TriggerBranch::Skeleton))
        .child(icon(&ic::BRANCH_OUT, 16.0).color(p.icon_muted))
        .children(label.map(|label| text(label).font(UI).color(if open { p.text } else { p.muted }).group_color(p.text).truncate_fade()))
        .children(skeleton)
        .child(icon(&ic::CHEVRON_DOWN, 14.0).ml(-2.0).color(p.icon_muted));
    if open {
        return el;
    }
    // Two commands, each with its shortcut: Choose worktree, then Choose branch (official
    // `new-session/workspace/selector.tsx` `BaseBranchPicker`, opencode#66097).
    el.help(opencode_i18n::t!("session.location.worktree")).help_keys(Bind::LocationSelect.keycaps())
        .help_row(opencode_i18n::t!("command.session.branch.choose")).help_keys(Bind::BranchChoose.keycaps())
}

/// The branch beside a new worktree (`selector.tsx:159-176`): `from <branch>` after the
/// branch-out glyph and before a small chevron, muted until the pointer is over it or its
/// picker is open, its 4 pt corners lit with the hover overlay (the pressed one while open).
pub fn trigger<H: NewWorktreeHost + 'static>(s: &H, p: &Pal, current: TriggerBranch<'_>) -> El {
    trigger_shell(s, p, current).on_press(|s: &mut H, tx: &mut Tx| toggle_branch_picker(s, tx))
}

fn picker_row_shell(p: &Pal, b: &str, active: Option<&str>, stale: bool, selected: Option<&str>, checkout_branch: &str) -> El {
    let checkout = b == CHECKOUT;
    let title = if checkout { opencode_i18n::t!("session.new.workspace.useMainCheckout") } else { b };
    row()
        .key(format!("branch-{b}")).role("option").label(title.to_owned()).focus_selected(active == Some(b))
        .w_full().h(28.0).px(8.0).gap(8.0).center_y().radius(4.0)
        .fill(if active == Some(b) { p.hover } else { Color::TRANSPARENT })
        // Rows the pending query hasn't confirmed (`opacity-50`).
        .opacity(if stale { 0.5 } else { 1.0 })
        .child(if checkout { text(title.to_owned()).font(UI).color(p.text).truncate() }
            else { text(title.to_owned()).font(UI).color(p.text).shrink().min_w(0.0).truncate() })
        .children(checkout.then(|| text(checkout_branch.to_owned()).font(UI).color(p.muted).shrink().min_w(0.0).truncate()))
        .child(rune::spacer())
        .children((selected == Some(b)).then(|| icon(&ic::CHECK, 14.0).color(p.icon_muted)))
}

#[inline(never)]
fn picker_inner(host: &dyn NewWorktreeHost, p: &Pal, ops: &dyn picker_ops::PickerOps) -> Option<[El; 2]> {
    if !host.new_worktree().picker.is_open() || host.draft_id().is_none() {
        return None;
    }
    let picker = &host.new_worktree().picker;
    let rows = branch_rows(host);
    let stale = picker.typeahead.stale;
    let active = active_branch(host, &rows);
    let source = source_dir(host);
    let checkout_branch = host.checkout_branch(source).unwrap_or("");
    let selected = draft_base(host).map(str::to_owned).or_else(|| host.checkout_branch(source).map(str::to_owned));
    // The search row: 32 tall, 12 in and 8 from the end, the glyph 8 before the field.
    let placeholder = opencode_i18n::t!("session.new.workspace.branch.search.placeholder");
    let input = ops.wire_input(dlg::combobox_field(
        dlg::compact_search_field_colored(&picker.search, p, "branch-picker-input", placeholder, p.faint).label_static(placeholder),
        active.as_deref().map(|b| format!("branch-{b}")),
    ));
    let clear = (!picker.search.text.is_empty()).then(|| {
        ops.wire_clear(
            dlg::compact_icon_button(p, "branch-picker-clear", opencode_i18n::t!("ui.list.clearFilter"), icon(&ic::CIRCLE_XMARK, 14.0).color(p.icon_faint))
                .focus_inset(p),
        )
    });
    let search = dlg::compact_search_row("branch-picker-search", dlg::SearchRowMetrics { h: 32.0, pl: 12.0, pr: 8.0, gap: 8.0 }, icon(&ic::MAGNIFYING_GLASS, 14.0).color(p.icon_muted), input, clear);
    let mut list = col().key("branch-picker-rows").role("listbox").label_static(placeholder).w_full().padding(4.0);
    let list_h = 8.0 + if rows.is_empty() { 36.0 } else { 28.0 * rows.len() as f32 };
    if rows.is_empty() {
        let words = if picker.typeahead.failed() { opencode_i18n::t!("rune.branch.loadFailed") } else { opencode_i18n::t!("palette.empty") };
        list = list.child(row().key("branch-picker-empty").h(36.0).mx(4.0).px(8.0).py(4.0).center_y().child(text(words).font(UI).color(p.faint)));
    }
    for (idx, b) in rows.iter().enumerate() {
        list = list.child(ops.wire_row(
            picker_row_shell(p, b, active.as_deref(), stale, selected.as_deref(), checkout_branch).position_in_set(idx + 1, rows.len()),
            b.clone(),
        ));
    }
    // `w-[243px] rounded-lg bg-layer-01`, `--v2-elevation-floating`, 4 pt under the trigger.
    let surface = ops
        .wire_surface(
            col()
                .key("branch-picker")
                .role("dialog")
                .label_static(opencode_i18n::t!("rune.branch.choose"))
                .focus_return(TRIGGER)
                .w(243.0).radius(8.0).fill(p.layer1).elevate(p.floating).clip_soft(0.0)
                .transition(Transition::none()).motion(rune::Spring::NONE),
        )
        .child(search)
        .child(el().key("branch-picker-divider").h(0.5).w_full().fill(p.border))
        // The location dialog's `MenuScroll` (`new-session/location/dialog.tsx:335`).
        .child(ops.build_scroll(p, col().w_full().h(list_h.min(224.0)), list));
    let scrim = ops.wire_scrim(
        el().key("branch-picker-scrim").a11y_hidden().absolute(0.0, 0.0).w_full().h_full().transition(Transition::none()),
    );
    Some([scrim, surface.anchored_fit(TRIGGER.to_owned(), Side::Bottom, Align::Start, 4.0)])
}

/// The open picker under its trigger, and the layer that closes it.
#[inline]
pub fn picker<H: NewWorktreeHost + 'static>(s: &H, p: &Pal) -> Option<[El; 2]> {
    picker_inner(s, p, &picker_ops::wire::<H>())
}
