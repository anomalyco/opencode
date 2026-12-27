//! Restore or delete stashed prompts.

use opencode_tui_ui::select::{Select, SelectAction};
use opencode_util::time::Zone;

use crate::prelude::*;

pub type OnSelect = Rc<dyn Fn(&Value)>;

pub fn show(tui: &Tui, on_select: OnSelect) {
    let list = Rc::new(List { tui: tui.weak(), select: RefCell::new(None), to_delete: RefCell::new(None) });
    let built = list.clone();
    tui.dialogs.replace(
        move |cx| {
            let list = built.clone();
            let weak = Rc::downgrade(&list);
            let mut props = SelectProps::new("Stash", list.options());
            props.on_move = Some(Rc::new(bind!(weak, |list, _: &SelectOption<Value>| {
                if list.to_delete.take().is_some() {
                    list.refresh_later();
                }
            })));
            props.on_select = Some(Rc::new({
                let on_select = on_select.clone();
                // The entry, not its row: another terminal may have moved or taken it since the list opened.
                bind!(weak, |list, option: &SelectOption<Value>| {
                    let Some(tui) = list.tui.upgrade() else { return };
                    let on_select = on_select.clone();
                    let taken = bind!(tui, |tui, taken: Result<Option<Value>, String>| {
                        match taken {
                            Ok(Some(entry)) => on_select(&entry),
                            Err(message) => tui.toasts.error(message),
                            Ok(None) => {}
                        }
                        tui.dialogs.clear();
                    });
                    tui.prompt.stash.remove(&tui.app, option.value.clone(), taken);
                })
            }));
            props.actions = vec![SelectAction::new(
                "stash.delete",
                "delete",
                bind!(weak, |list, option: &SelectOption<Value>| list.delete(&option.value)),
            )];
            let (view, select) = select::select(cx, props);
            *list.select.borrow_mut() = Some(select);
            // Left in place on close: it does nothing once the select is gone, and the next list replaces it.
            if let Some(tui) = list.tui.upgrade() {
                tui.prompt.stash.on_change(Rc::new(bind!(weak, |list| list.refresh_later())));
            }
            cx.on_close(opentui::keymap::Disposer::new(move || {
                list.select.borrow_mut().take();
            }));
            view
        },
        None,
        DialogOptions::new(DialogSize::Medium),
    );
}

struct List {
    tui: Weak<Tui>,
    select: RefCell<Option<Select<Value>>>,
    /// The entry the first delete press marked.
    to_delete: RefCell<Option<Value>>,
}

impl List {
    fn options(&self) -> Vec<SelectOption<Value>> {
        let Some(tui) = self.tui.upgrade() else { return Vec::new() };
        let theme = tui.page().surface(opencode_tui_ui::theme::Surface::Dialog);
        let key = tui.keymap.shortcut("stash.delete").unwrap_or_default();
        let now = crate::dialogs::session_list::now_ms();
        let deleting = self.to_delete.borrow();
        let mut options: Vec<SelectOption<Value>> = tui
            .prompt
            .stash
            .list()
            .into_iter()
            .map(|entry| {
                let text = entry["prompt"]["text"].as_str().unwrap_or_default();
                let lines = text.matches('\n').count() + 1;
                let marked = deleting.as_ref() == Some(&entry);
                let title = if marked { format!("Press {key} again to confirm") } else { preview(text) };
                let description = relative_time(entry["timestamp"].as_f64().unwrap_or(0.0), now);
                let mut option = SelectOption::new(title, entry).description(description);
                if lines > 1 {
                    option.footer = Some(format!("~{lines} lines"));
                }
                if marked {
                    option.bg = Some(theme.background.action.destructive.focused);
                    option.fg = Some(theme.text.action.destructive.focused);
                }
                option
            })
            .collect();
        options.reverse();
        options
    }

    fn delete(self: &Rc<Self>, entry: &Value) {
        let Some(tui) = self.tui.upgrade() else { return };
        if self.to_delete.borrow().as_ref() == Some(entry) {
            let failed = bind!(tui, |tui, taken: Result<Option<Value>, String>| {
                if let Err(message) = taken {
                    tui.toasts.error(message);
                }
            });
            tui.prompt.stash.remove(&tui.app, entry.clone(), failed);
            self.to_delete.replace(None);
        } else {
            self.to_delete.replace(Some(entry.clone()));
        }
        self.refresh_later();
    }

    /// Refreshes after the current select handler returns.
    fn refresh_later(self: &Rc<Self>) {
        let Some(tui) = self.tui.upgrade() else { return };
        tui.app.defer(bind!(self, |list, _| {
            let select = list.select.borrow().clone();
            if let Some(select) = select {
                select.set_options(list.options());
            }
        }));
    }
}

/// `stashPreview`: the first nonblank line, trimmed, at most 50 characters.
fn preview(text: &str) -> String {
    let line = text.split('\n').map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    select::truncate(line, 50)
}

fn relative_time(timestamp: f64, now: f64) -> String {
    let seconds = ((now - timestamp) / 1000.0).floor();
    let minutes = (seconds / 60.0).floor();
    let hours = (minutes / 60.0).floor();
    let days = (hours / 24.0).floor();
    if seconds < 60.0 {
        return "just now".to_owned();
    }
    if minutes < 60.0 {
        return format!("{minutes}m ago");
    }
    if hours < 24.0 {
        return format!("{hours}h ago");
    }
    if days < 7.0 {
        return format!("{days}d ago");
    }
    datetime(timestamp)
}

fn datetime(timestamp: f64) -> String {
    let date = Zone::Local.at(timestamp as i64).map(|date| date.numeric_date()).unwrap_or_default();
    format!("{} · {date}", crate::dialogs::timeline::time(timestamp))
}

#[cfg(test)]
mod tests {
    use super::preview;

    #[test]
    fn preview_uses_the_first_nonblank_line() {
        assert_eq!(preview("Review payouts\nsecond line"), "Review payouts");
        assert_eq!(preview("\nReview payouts"), "Review payouts");
        assert_eq!(preview("    \nCheck the ledger"), "Check the ledger");
        assert_eq!(preview("\r\n  \t \r\n  Check the ledger  \r\n"), "Check the ledger");
        assert_eq!(preview(" \n\t\n"), "");
        assert_eq!(preview(&format!("\n{}", "a".repeat(60))).chars().count(), 50);
    }
}
