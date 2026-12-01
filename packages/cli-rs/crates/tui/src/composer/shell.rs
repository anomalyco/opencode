//! Shell tab and its output dialog.

use super::{Inner, Page, Row, RowState, Tab, window};
use opencode_api::generated::{LocationQueryInput, SessionMessageShellStatus, ShellRemoveInput};
use opencode_store::Shell;

use crate::prelude::*;

#[derive(Default)]
pub(super) struct State {
    entries: Vec<Shell>,
    selected: usize,
    offset: usize,
}

impl State {
    fn settle(&mut self) {
        if self.selected >= self.entries.len() {
            self.selected = self.entries.len().saturating_sub(1);
        }
        let height = self.entries.len().min(super::ROWS) as isize;
        let y = self.selected as isize - self.offset as isize;
        if y >= height || y < 0 {
            self.offset = super::clamp_offset(self.offset as isize + y - height / 2, self.entries.len());
        }
    }
}

pub(super) fn update(inner: &Rc<Inner>, tui: &Tui) {
    let entries = tui.data.read(|state| {
        state
            .session_shells(&inner.session)
            .into_iter()
            .filter(|shell| shell.info.status == SessionMessageShellStatus::Running)
            .cloned()
            .collect()
    });
    let mut state = inner.shell.borrow_mut();
    state.entries = entries;
    if inner.is_active(Tab::Shell) {
        state.settle();
    }
}

pub(super) fn commands(inner: &Rc<Inner>) -> Vec<TuiCommand> {
    vec![
        inner.command("composer.shell.up", "Previous shell", |inner, tui| {
            {
                let mut state = inner.shell.borrow_mut();
                if state.selected == 0 {
                    drop(state);
                    inner.close(tui);
                    return;
                }
                state.selected -= 1;
                state.settle();
            }
            inner.refresh(tui);
        }),
        inner.command("composer.shell.down", "Next shell", |inner, tui| {
            {
                let mut state = inner.shell.borrow_mut();
                if state.entries.is_empty() {
                    return;
                }
                state.selected = (state.selected + 1) % state.entries.len();
                state.settle();
            }
            inner.refresh(tui);
        }),
        inner.command("composer.shell.select", "View shell output", |inner, tui| open(inner, tui)),
        inner.command("composer.shell.kill", "Kill shell command", |inner, tui| {
            let Some(shell) = selected(inner) else { return };
            let client = tui.data.client().clone();
            tui.app.runtime().spawn(async move {
                let input = ShellRemoveInput {
                    id: shell.info.id,
                    location: Some(LocationQueryInput { directory: Some(shell.location.directory) }),
                };
                if let Err(error) = client.shell_remove(&input).await {
                    log::warn!("failed to kill the shell command: {error}");
                }
            });
        }),
    ]
}

fn selected(inner: &Inner) -> Option<Shell> {
    let state = inner.shell.borrow();
    state.entries.get(state.selected).cloned()
}

fn open(inner: &Inner, tui: &Tui) {
    if let Some(shell) = selected(inner) {
        crate::dialogs::shell_output::show(tui, shell.info, shell.location);
    }
}

pub(super) fn hover(inner: &Rc<Inner>, tui: &Tui, slot: usize) {
    let changed = {
        let mut state = inner.shell.borrow_mut();
        let range = window(&state.entries, state.offset);
        let index = range.start + slot;
        index < range.end && std::mem::replace(&mut state.selected, index) != index
    };
    if changed {
        inner.redraw_later(tui);
    }
}

pub(super) fn click(inner: &Rc<Inner>, tui: &Tui, slot: usize) {
    {
        let mut state = inner.shell.borrow_mut();
        let range = window(&state.entries, state.offset);
        let index = range.start + slot;
        if index >= range.end {
            return;
        }
        state.selected = index;
    }
    tui.app.defer(bind!(inner, |inner, _| {
        if let Some(tui) = inner.tui.upgrade() {
            open(&inner, &tui);
        }
    }));
}

pub(super) fn page(inner: &Rc<Inner>, tui: &Tui) -> Page {
    let (entries, selected, offset) = {
        let state = inner.shell.borrow();
        (state.entries.clone(), state.selected, state.offset)
    };
    let empty = entries.is_empty().then(|| " No shell commands".to_owned());
    let rows = window(&entries, offset)
        .map(|index| {
            let command = entries[index].info.command.split('\n').next().unwrap_or_default();
            Row {
                state: if index == selected { RowState::Focused } else { RowState::Base },
                text: command.to_owned(),
                status: None,
                clickable: true,
            }
        })
        .collect();
    let hints = if entries.get(selected).is_none() {
        Vec::new()
    } else {
        vec![
            ("output".to_owned(), tui.keymap.shortcut("composer.shell.select").unwrap_or_default()),
            ("kill".to_owned(), tui.keymap.shortcut("composer.shell.kill").unwrap_or_default()),
        ]
    };
    Page { empty, rows, hints }
}
