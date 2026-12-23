//! Working-directory actions and clipboard export.

use crate::prelude::*;

pub fn install(tui: &Rc<Tui>) {
    let command = TuiCommand::new(
        "workspace.directory",
        bind!(tui, |tui, input: Option<&str>, _| match input {
            Some(directory) => show(&tui, directory),
            None => show(&tui, &crate::features::location::active(&tui).directory),
        }),
    )
    .title("Working directory")
    .group("Session")
    .palette()
    .bind(Bind::Off);
    tui.keymap.install("working-directory", [KeymapLayer::global(vec![command])]);
}

/// `openMenu`: does nothing while text is selected, so finishing a drag over the location does not open it.
pub fn show(tui: &Tui, directory: &str) {
    path_menu(tui, "Working directory", directory, Some(directory), true);
}

/// `usePathActions`' menu: copy `path`, open `folder` in the system file manager when this machine has it, and move
/// the session when `moves`.
pub fn path_menu(tui: &Tui, title: &str, path: &str, folder: Option<&str>, moves: bool) {
    if tui.app.selected_text().is_some() {
        return;
    }
    let (title, path, folder) = (title.to_owned(), path.to_owned(), folder.map(str::to_owned));
    tui.dialogs.replace(
        bind!(tui, |tui, cx| {
            let mut props = SelectProps::new(title.clone(), options(&tui, &path, folder.as_deref(), moves));
            props.render_filter = false;
            select::select(cx, props).0
        }, else View::new(&cx.app)),
        None,
        DialogOptions::default(),
    );
}

/// Copies `path`, as the menu's first entry does. Returns whether it was copied.
pub fn copy_path(tui: &Tui, path: &str) -> bool {
    let copied = crate::features::selection::write(tui, path);
    if copied {
        tui.toasts.show(ToastOptions::new(Variant::Info, "Path copied to clipboard"));
    }
    copied
}

fn options(tui: &Rc<Tui>, path: &str, folder: Option<&str>, moves: bool) -> Vec<SelectOption<String>> {
    let action = |run: fn(&Tui, &str), value: &str| {
        let (weak, value) = (tui.weak(), value.to_owned());
        bind!(weak, |tui, _: &opencode_tui_ui::dialog::Dialogs| run(&tui, &value))
    };
    let mut options =
        vec![SelectOption::new("Copy path", "location.copy".to_owned()).description(path).on_select(action(
            |tui, path| {
                // Close only on a successful copy.
                if crate::features::selection::write(tui, path) {
                    tui.dialogs.clear();
                    tui.toasts.show(ToastOptions::new(Variant::Info, "Path copied to clipboard"));
                }
            },
            path,
        ))];
    if let Some(folder) = folder {
        options.push(
            SelectOption::new("Reveal folder", "location.open".to_owned())
                .description("in system file manager")
                .on_select(action(
                    |tui, folder| {
                        tui.dialogs.clear();
                        if let Err(error) = crate::features::links::open_path(folder) {
                            tui.toasts.error(error);
                        }
                    },
                    folder,
                )),
        );
    }
    if moves {
        options.push(
            SelectOption::new("Workspaces", "session.move".to_owned())
                .description("to another working directory")
                .on_select(action(
                    |tui, _| {
                        tui.keymap.dispatch("session.move", None);
                    },
                    path,
                )),
        );
    }
    options
}
