use opencode_parity::assert_fixture;
use opencode_tui_ui::dialog::{DialogKeymap, Dialogs, route_keys};
use opencode_tui_ui::keymap::{Keybinds, Options};
use opencode_tui_ui::keymap::{KeymapLayer, TuiCommand};
use opencode_tui_ui::select::{self, SelectAction, SelectOption, SelectProps};
use opencode_tui_ui::theme::{Catalog, Theme, ThemeError, ThemeMode};
use opencode_tui_ui::{alert, confirm, fuzzy, help, palette, path, prompt, toast};
use opentui::prelude::*;
use opentui::testing::TestApp;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

struct Kit {
    app: TestApp,
    dialogs: Dialogs,
    keymap: Rc<DialogKeymap>,
}

fn theme() -> Theme {
    Catalog::default().load("opencode", ThemeMode::Dark).unwrap().theme
}

// Clear the test app to the page color so translucent dialog backdrops blend against the right background.
fn kit(width: u16, height: u16) -> Kit {
    let app = TestApp::with_options(
        width,
        height,
        AppOptions {
            theme: opentui::theme::Theme { background: theme().background.base, ..opentui::theme::Theme::default() },
            light_theme: None,
            ..AppOptions::default()
        },
    );
    let keymap = Rc::new(DialogKeymap::new(Keybinds::defaults(), Options::default()));
    route_keys(&app, keymap.clone());
    let dialogs = Dialogs::new(&app, keymap.clone(), theme());
    Kit { app, dialogs, keymap }
}

#[test]
fn alert_matches_typescript() {
    let kit = kit(60, 12);
    alert::show(
        &kit.dialogs,
        alert::AlertProps { title: "Heads up".into(), message: "The session was compacted.".into(), on_confirm: None },
    );
    assert_eq!(kit.keymap.mode(), "modal");
    assert_fixture(&kit.app.render(), "U.3/alert");
}

#[test]
fn alert_confirms_on_enter_and_closes() {
    let kit = kit(60, 12);
    let confirmed = Rc::new(RefCell::new(0));
    let count = confirmed.clone();
    alert::show(
        &kit.dialogs,
        alert::AlertProps {
            title: "Heads up".into(),
            message: "Done.".into(),
            on_confirm: Some(Rc::new(move || *count.borrow_mut() += 1)),
        },
    );
    kit.app.press("return");
    assert_eq!(*confirmed.borrow(), 1);
    assert!(!kit.dialogs.is_open());
    assert_eq!(kit.keymap.mode(), "base");
    assert!(kit.app.render().text().trim().is_empty());
}

#[test]
fn a_confirm_can_dismiss_on_escape_and_start_on_cancel() {
    for (dismiss, cancel_first, key, chosen) in [
        (true, false, "escape", &[][..]),
        (false, false, "escape", &["cancel"][..]),
        (false, true, "return", &["cancel"][..]),
        (true, true, "return", &["cancel"][..]),
        (false, false, "return", &["confirm"][..]),
    ] {
        let kit = kit(70, 16);
        let log: Rc<RefCell<Vec<&'static str>>> = Rc::default();
        let (yes, no) = (log.clone(), log.clone());
        kit.dialogs.replace(
            move |cx| {
                let (yes, no) = (yes.clone(), no.clone());
                confirm::confirm(
                    cx,
                    confirm::ConfirmProps {
                        title: "Run it?".into(),
                        on_confirm: Some(Rc::new(move || yes.borrow_mut().push("confirm"))),
                        on_cancel: Some(Rc::new(move || no.borrow_mut().push("cancel"))),
                        dismiss,
                        cancel_first,
                        ..confirm::ConfirmProps::default()
                    },
                )
            },
            None,
            Default::default(),
        );
        kit.app.press(key);
        assert_eq!(log.borrow().as_slice(), chosen, "dismiss {dismiss}, cancel first {cancel_first}, {key}");
        assert!(!kit.dialogs.is_open());
    }
}

fn open_confirm(kit: &Kit, log: &Rc<RefCell<Vec<&'static str>>>) {
    let (yes, no) = (log.clone(), log.clone());
    kit.dialogs.replace(
        move |cx| {
            let (yes, no) = (yes.clone(), no.clone());
            confirm::confirm(
                cx,
                confirm::ConfirmProps {
                    title: "Delete session".into(),
                    message: "This permanently deletes the session.".into(),
                    confirm_label: Some("delete".into()),
                    on_confirm: Some(Rc::new(move || yes.borrow_mut().push("confirm"))),
                    on_cancel: Some(Rc::new(move || no.borrow_mut().push("cancel"))),
                    ..confirm::ConfirmProps::default()
                },
            )
        },
        None,
        Default::default(),
    );
}

#[test]
fn confirm_matches_typescript_and_enter_runs_the_active_button() {
    let kit = kit(70, 16);
    let log = Rc::default();
    open_confirm(&kit, &log);
    assert_fixture(&kit.app.render(), "U.3/confirm");
    kit.app.press("left");
    assert_fixture(&kit.app.render(), "U.3/confirm-left");
    kit.app.press("return");
    assert_eq!(*log.borrow(), ["cancel"]);
    assert!(!kit.dialogs.is_open());
}

#[test]
fn confirm_keys_toggle_the_active_button() {
    // Each key toggles between the two buttons, which start on Confirm.
    for (keys, chosen) in [
        (&["right"][..], "cancel"),
        (&["tab"], "cancel"),
        (&["shift+tab"], "cancel"),
        (&["left", "right"], "confirm"),
        (&["tab", "shift+tab"], "confirm"),
    ] {
        let kit = kit(70, 16);
        let log = Rc::default();
        open_confirm(&kit, &log);
        for key in keys {
            kit.app.press(key);
        }
        kit.app.press("return");
        assert_eq!(*log.borrow(), [chosen], "{keys:?}");
    }
}

#[test]
fn escape_closes_the_dialog_and_calls_its_close_handler() {
    let kit = kit(70, 16);
    let log = Rc::new(RefCell::new(Vec::new()));
    let closed = log.clone();
    kit.dialogs.replace(
        |cx| alert::alert(cx, alert::AlertProps { title: "A".into(), message: "B".into(), on_confirm: None }),
        Some(Box::new(move || closed.borrow_mut().push("closed"))),
        Default::default(),
    );
    kit.app.press("escape");
    assert_eq!(*log.borrow(), ["closed"]);
    assert!(!kit.dialogs.is_open());
    assert_eq!(kit.keymap.mode(), "base");
}

#[test]
fn replace_closes_the_previous_dialog_and_restores_focus_after_the_last() {
    let kit = kit(70, 16);
    let input = Input::new(&kit.app);
    kit.app.root().add(&input);
    input.focus();
    let log = Rc::new(RefCell::new(Vec::new()));
    for name in ["first", "second"] {
        let closed = log.clone();
        kit.dialogs.replace(
            |cx| alert::alert(cx, alert::AlertProps { title: name.into(), message: String::new(), on_confirm: None }),
            Some(Box::new(move || closed.borrow_mut().push(name))),
            Default::default(),
        );
        assert!(!input.is_focused());
    }
    assert_eq!(*log.borrow(), ["first"]);
    assert_eq!(kit.dialogs.len(), 1);
    kit.dialogs.clear();
    assert_eq!(*log.borrow(), ["first", "second"]);
    assert!(input.is_focused());
}

#[test]
fn a_release_frees_the_open_dialog_without_its_close_handler() {
    for name in ["alert", "prompt"] {
        let kit = kit(70, 16);
        let closed = Rc::new(RefCell::new(0));
        let count = closed.clone();
        kit.dialogs.replace(
            move |cx| match name {
                "alert" => {
                    alert::alert(cx, alert::AlertProps { title: "A".into(), message: "B".into(), on_confirm: None })
                }
                _ => prompt::prompt(cx, prompt::PromptProps { title: "A".into(), ..Default::default() }).0,
            },
            Some(Box::new(move || *count.borrow_mut() += 1)),
            Default::default(),
        );
        kit.dialogs.release();
        let keymap = Rc::downgrade(&kit.keymap);
        drop(kit);
        assert_eq!(keymap.strong_count(), 0, "the keymap outlived the {name}");
        assert_eq!(*closed.borrow(), 0, "the release ran the {name}'s close handler");
    }
}

/// A fitting dialog finds its place in the next frame after it replaces another (TS #70034) or the terminal resizes,
/// also when its panel keeps its height and whether or not a frame was drawn at each step. Its panel is `rows` plus a
/// padding row; the label sits on the row after the top gap, or on row 0 once the dialog is tight.
#[test]
fn a_fitting_dialog_measures_itself_after_a_replace_or_resize() {
    let open = |kit: &Kit, label: &'static str, rows: u32, fit: bool| {
        kit.dialogs.replace(
            move |cx| {
                cx.dialogs.set_fit(fit);
                View::new(&cx.app).height(rows).child(&Text::new(&cx.app, label))
            },
            None,
            Default::default(),
        );
    };
    // (the rows of the dialog it replaces and whether that one fits, rows, the terminal's heights, the label's row)
    for ((before, fit), rows, heights, want) in [
        ((20, false), 20, &[12][..], 0),
        ((20, true), 20, &[12], 0),
        // Tight at 20 rows, then 19 and a padding row.
        ((20, true), 19, &[12], 0),
        ((10, true), 10, &[12], 3),
        ((10, false), 10, &[12, 11], 2),
        ((10, false), 10, &[12, 10], 0),
        // As tall as the one before, so the panel keeps its 11 rows until both resizes are laid out.
        ((10, true), 10, &[12, 10, 9], 0),
        ((10, false), 10, &[11, 12], 3),
        ((20, true), 10, &[10, 12], 3),
    ] {
        for frames in [true, false] {
            let kit = kit(60, heights[0]);
            open(&kit, "BEFORE", before, fit);
            kit.app.render();
            open(&kit, "FITTING", rows, true);
            for &height in &heights[1..] {
                if frames {
                    kit.app.render();
                }
                kit.app.resize(60, height);
            }
            let screen = kit.app.render().text();
            let row = screen.lines().position(|line| line.contains("FITTING"));
            let case = format!("{rows} rows after {before} (fit {fit}), {heights:?} high, frames {frames}");
            assert_eq!(row, Some(want), "{case}:\n{screen}");
            assert_eq!(kit.app.render().text(), screen, "{case} settles in one frame");
        }
    }
}

fn toasts(kit: &Kit) -> toast::Toasts {
    toast::Toasts::new(&kit.app, theme(), &kit.app.root())
}

#[test]
fn theme_error_toast_matches_typescript() {
    let kit = kit(70, 12);
    let toasts = toasts(&kit);
    toasts.theme_error(ThemeError {
        name: "mine".into(),
        message: "Color reference \"missing\" not found in defs or theme".into(),
    });
    assert_fixture(&kit.app.render(), "U.3/toast-theme");
}

#[test]
fn toast_without_title_wraps_as_typescript_does() {
    let kit = kit(50, 10);
    let toasts = toasts(&kit);
    toasts.show(toast::ToastOptions::new(
        toast::Variant::Success,
        "Copied the session link to the clipboard so you can share it",
    ));
    assert_fixture(&kit.app.render(), "U.3/toast");
}

#[test]
fn toasts_time_out_queue_while_paused_and_run_their_action() {
    let kit = kit(70, 12);
    let toasts = toasts(&kit);
    toasts.show(toast::ToastOptions::new(toast::Variant::Info, "one"));
    // Showing while nothing waits replaces the current toast, as in TypeScript.
    toasts.show(toast::ToastOptions::new(toast::Variant::Info, "two").title("Two"));
    assert_eq!(toasts.current().unwrap().message, "two");
    assert_eq!(toasts.pending(), 0);
    kit.app.advance(Duration::from_millis(4999));
    assert!(toasts.current().is_some());
    kit.app.advance(Duration::from_millis(1));
    assert!(toasts.current().is_none());

    let ran = Rc::new(RefCell::new(0));
    let count = ran.clone();
    toasts.show(
        toast::ToastOptions::new(toast::Variant::Warning, "first")
            .duration(Duration::from_millis(1000))
            .action("Open", move || *count.borrow_mut() += 1),
    );
    kit.app.advance(Duration::from_millis(400));
    toasts.pause();
    toasts.show(toast::ToastOptions::new(toast::Variant::Info, "second"));
    assert_eq!(toasts.pending(), 1);
    assert!(kit.app.render().text().contains("+1 more"));
    kit.app.advance(Duration::from_secs(10));
    assert_eq!(toasts.current().unwrap().message, "first");
    toasts.resume();
    kit.app.advance(Duration::from_millis(599));
    assert_eq!(toasts.current().unwrap().message, "first");
    toasts.activate();
    assert_eq!(*ran.borrow(), 1);
    assert_eq!(toasts.current().unwrap().message, "second");
    kit.app.advance(Duration::from_millis(5000));
    assert!(toasts.current().is_none());
    assert!(kit.app.render().text().trim().is_empty());
}

#[test]
fn a_drag_over_a_toast_selects_its_text_without_running_the_action() {
    let kit = kit(70, 12);
    let toasts = toasts(&kit);
    let ran = Rc::new(RefCell::new(0));
    let count = ran.clone();
    toasts.show(
        toast::ToastOptions::new(toast::Variant::Info, "copy this message")
            .action("Open", move || *count.borrow_mut() += 1),
    );
    let screen = kit.app.render().text();
    let (y, line) = screen.lines().enumerate().find(|(_, line)| line.contains("copy this message")).unwrap();
    let x = line[..line.find("copy").unwrap()].chars().count() as u16;
    kit.app.drag((x, y as u16), (x + 8, y as u16));
    kit.app.render();
    assert_eq!(*ran.borrow(), 0);
    assert_eq!(kit.app.app().selected_text().as_deref(), Some("copy this"));
    // Hovering restyles the action in place.
    let action = line[..line.find('›').unwrap()].chars().count() as u16;
    kit.app.hover(action, y as u16);
    let capture = kit.app.render();
    let cell = capture.cell(action.into(), y as u32).unwrap();
    assert!(cell.attributes.contains(opentui::style::Attributes::BOLD));
    // A plain click still runs it.
    kit.app.advance(Duration::from_millis(600));
    kit.app.click(x, y as u16);
    kit.app.render();
    assert_eq!(*ran.borrow(), 1);
}

fn models() -> Vec<SelectOption<&'static str>> {
    let mut disabled = SelectOption::new("Disabled", "off").category("Anthropic");
    disabled.disabled = true;
    let mut gpt5 = SelectOption::new("GPT-5", "gpt5").category("OpenAI");
    gpt5.details = vec!["/a/very/long/path/that/gets/cut/in/the/middle/model.json".into()];
    vec![
        SelectOption::new("Claude Sonnet", "sonnet").category("Anthropic").footer("Free"),
        SelectOption::new("Claude Opus", "opus").category("Anthropic").description("best"),
        SelectOption::new("Claude Haiku", "haiku").category("Anthropic"),
        disabled,
        gpt5,
        SelectOption::new("GPT-5 mini", "gpt5-mini").category("OpenAI").footer("$0.25"),
        SelectOption::new("o4", "o4").category("OpenAI"),
        SelectOption::new("Codex", "codex").category("OpenAI").search_text("code"),
    ]
}

fn open_models(kit: &Kit) -> Rc<RefCell<Option<select::Select<&'static str>>>> {
    let handle = Rc::new(RefCell::new(None));
    let slot = handle.clone();
    kit.dialogs.replace(
        move |cx| {
            let mut props = SelectProps::new("Select model", models());
            props.current = Some("haiku");
            props.actions = vec![SelectAction::new("model.dialog.favorite", "favorite", |_| {})];
            let (view, select) = select::select(cx, props);
            *slot.borrow_mut() = Some(select);
            view
        },
        None,
        Default::default(),
    );
    kit.app.render();
    handle
}

#[test]
fn select_matches_typescript_when_opened_moved_and_filtered() {
    let kit = self::kit(72, 30);
    let handle = open_models(&kit);
    assert_fixture(&kit.app.render(), "U.3/select");
    kit.app.press("down");
    kit.app.press("down");
    assert_fixture(&kit.app.render(), "U.3/select-down");
    assert_eq!(handle.borrow().as_ref().unwrap().selected().unwrap().value, "gpt5-mini");

    let kit = self::kit(72, 30);
    open_models(&kit);
    kit.app.type_text("gpt");
    assert_fixture(&kit.app.render(), "U.3/select-filter");

    let kit = self::kit(72, 30);
    open_models(&kit);
    kit.app.type_text("zzz");
    assert_fixture(&kit.app.render(), "U.3/select-empty");
}

fn open_long(kit: &Kit) {
    let options: Vec<_> = ["Alpha", "Beta", "Gamma"]
        .iter()
        .enumerate()
        .flat_map(|(c, category)| {
            (0..10).map(move |i| {
                let mut option = SelectOption::new(format!("{category} {}", i + 1), c * 10 + i).category(*category);
                if c == 1 && i == 3 {
                    option.details = vec!["/a/detail/row".into()];
                }
                option
            })
        })
        .collect();
    kit.dialogs.replace(
        move |cx| select::select(cx, SelectProps::new("Long list", options.clone())).0,
        None,
        Default::default(),
    );
    kit.app.render();
}

// Sends `key` `count` times, drawing a frame after each when `frames` is set.
fn press(kit: &Kit, key: &str, count: usize, frames: bool) {
    for _ in 0..count {
        kit.app.press(key);
        if frames {
            kit.app.render();
        }
    }
}

#[test]
fn select_scrolls_as_typescript() {
    for count in [5, 10, 20] {
        for frames in [false, true] {
            let kit = self::kit(72, 30);
            open_long(&kit);
            press(&kit, "down", count, frames);
            // Five presses before a frame scroll past the start, which OpenTUI's Rust scroll box does not keep
            // (parity/deviations/OT2278-scroll-by-floor.md), so they land where five presses with frames do.
            let suffix = if frames || count == 5 { "-frames" } else { "" };
            assert_fixture(&kit.app.render(), &format!("U.3/select-scroll-{count}{suffix}"));
        }
    }

    let kit = self::kit(72, 30);
    open_long(&kit);
    press(&kit, "down", 20, false);
    kit.app.render();
    press(&kit, "up", 8, false);
    assert_fixture(&kit.app.render(), "U.3/select-scroll-up");

    let kit = self::kit(72, 30);
    open_long(&kit);
    press(&kit, "down", 20, true);
    press(&kit, "up", 8, true);
    assert_fixture(&kit.app.render(), "U.3/select-scroll-up-frames");
}

#[test]
fn palette_scrolls_as_typescript_at_80x20() {
    for (fixture, moves) in [("U.3/palette-20", 0), ("U.3/palette-20-end", 5)] {
        let kit = kit(80, 20);
        palette_commands(&kit);
        kit.dialogs.replace(|cx| palette::palette(cx, Vec::new(), None, None).0, None, Default::default());
        kit.app.render();
        press(&kit, "down", moves, false);
        assert_fixture(&kit.app.render(), fixture);
    }
}

#[test]
fn fuzzy_order_matches_fuzzysort() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../../parity/fixtures/U.3/fuzzy.json")).unwrap();
    let options: Vec<[String; 3]> = fixture["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| ["title", "category", "searchText"].map(|key| option[key].as_str().unwrap().to_owned()))
        .collect();
    let mut failures = Vec::new();
    for case in fixture["cases"].as_array().unwrap() {
        let query = case["query"].as_str().unwrap();
        let threshold = case["threshold"].as_f64().unwrap();
        let expected: Vec<usize> =
            case["results"].as_array().unwrap().iter().map(|index| index.as_u64().unwrap() as usize).collect();
        let actual = fuzzy::go(
            &query.to_lowercase(),
            &options,
            |option| option.each_ref().map(|key| Some(key.as_str())),
            |scores| scores[0] * 2.0 + scores[1] + scores[2],
            threshold,
        );
        if actual != expected {
            failures.push(format!("{query:?} @ {threshold}: expected {expected:?}\n  actual {actual:?}"));
        }
    }
    assert!(failures.is_empty(), "{} cases differ:\n{}", failures.len(), failures.join("\n"));
}

fn palette_commands(kit: &Kit) -> Rc<RefCell<Vec<String>>> {
    let ran = Rc::new(RefCell::new(Vec::new()));
    let command = |id: &str, title: &str, group: &str| {
        let ran = ran.clone();
        let name = id.to_owned();
        TuiCommand::new(id, move |_, _| ran.borrow_mut().push(name.clone())).title(title).group(group)
    };
    let layer = kit.keymap.layer(KeymapLayer {
        mode: Some("global".into()),
        commands: vec![
            command("command.palette.show", "Show command palette", "System"),
            command("session.new", "New session", "Session").palette().suggested(true),
            command("session.list", "Switch session", "Session").palette(),
            command("session.rename", "Rename session", "Session").description("Give the session a name").palette(),
            command("theme.switch", "Switch theme", "System").palette(),
            command("app.exit", "Exit the app", "System").palette(),
        ],
        ..KeymapLayer::default()
    });
    layer.unwrap().forget();
    ran
}

#[test]
fn palette_matches_typescript_and_runs_the_chosen_command() {
    let kit = kit(80, 36);
    let ran = palette_commands(&kit);
    kit.dialogs.replace(|cx| palette::palette(cx, Vec::new(), None, None).0, None, Default::default());
    assert_fixture(&kit.app.render(), "U.3/palette");
    kit.app.type_text("rename");
    assert!(kit.app.render().text().contains("Rename session"));
    kit.app.press("return");
    assert!(!kit.dialogs.is_open());
    assert_eq!(*ran.borrow(), ["session.rename"]);
}

#[test]
fn help_matches_typescript() {
    let kit = kit(80, 14);
    palette_commands(&kit);
    help::show(&kit.dialogs);
    assert_fixture(&kit.app.render(), "U.3/help");
    kit.app.press("return");
    assert!(!kit.dialogs.is_open());
}

fn open_prompt(kit: &Kit, props: prompt::PromptProps) -> Rc<RefCell<Option<prompt::Prompt>>> {
    let handle = Rc::new(RefCell::new(None));
    let slot = handle.clone();
    kit.dialogs.replace(
        move |cx| {
            let (view, prompt) = prompt::prompt(cx, props.clone());
            *slot.borrow_mut() = Some(prompt);
            view
        },
        None,
        Default::default(),
    );
    handle
}

#[test]
fn prompt_matches_typescript_and_submits_on_enter() {
    let kit = kit(70, 16);
    let submitted = Rc::new(RefCell::new(Vec::<String>::new()));
    let generated = Rc::new(RefCell::new(0));
    let (log, count) = (submitted.clone(), generated.clone());
    open_prompt(
        &kit,
        prompt::PromptProps {
            title: "Rename session".into(),
            value: Some("My session".into()),
            actions: vec![prompt::PromptAction {
                title: "generate".into(),
                command: "dialog.worktree.generate".into(),
                command_title: None,
                run: Rc::new(move |prompt| {
                    *count.borrow_mut() += 1;
                    prompt.set_value("generated");
                }),
            }],
            on_confirm: Some(Rc::new(move |value| log.borrow_mut().push(value.to_owned()))),
            ..Default::default()
        },
    );
    assert_fixture(&kit.app.render(), "U.3/prompt");
    kit.app.type_text("!");
    kit.app.press("return");
    assert_eq!(*submitted.borrow(), ["My session!"]);
    kit.app.press("tab");
    assert_eq!(*generated.borrow(), 1);
    kit.app.press("return");
    assert_eq!(*submitted.borrow(), ["My session!", "generated"]);
    // Ctrl+C clears the text first, then closes.
    kit.app.press("ctrl+c");
    assert!(kit.dialogs.is_open());
    kit.app.press("ctrl+c");
    assert!(!kit.dialogs.is_open());
}

#[test]
fn prompt_placeholder_and_busy_match_typescript() {
    let kit = kit(70, 16);
    open_prompt(
        &kit,
        prompt::PromptProps {
            title: "Worktree name".into(),
            placeholder: Some("feature-branch".into()),
            ..Default::default()
        },
    );
    assert_fixture(&kit.app.render(), "U.3/prompt-empty");

    let kit = self::kit(70, 16);
    let submitted = Rc::new(RefCell::new(0));
    let count = submitted.clone();
    let handle = open_prompt(
        &kit,
        prompt::PromptProps {
            title: "Connecting".into(),
            value: Some("token".into()),
            busy: true,
            busy_text: Some("Checking…".into()),
            on_confirm: Some(Rc::new(move |_| *count.borrow_mut() += 1)),
            ..Default::default()
        },
    );
    assert_fixture(&kit.app.render(), "U.3/prompt-busy");
    kit.app.press("return");
    assert_eq!(*submitted.borrow(), 0);
    handle.borrow().as_ref().unwrap().set_busy(false);
    kit.app.press("return");
    assert_eq!(*submitted.borrow(), 1);
}

#[test]
fn path_formatting_matches_typescript() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../../parity/fixtures/U.3/path.json")).unwrap();
    let mut failures = Vec::new();
    for case in fixture.as_array().unwrap() {
        let text = |key: &str| case[key].as_str().unwrap();
        let (input, base, home) = (text("input"), text("base"), text("home"));
        let forward = case["forwardSlashes"].as_bool().unwrap();
        let format = path::format_path(input, base, (!home.is_empty()).then_some(home), forward);
        if format != text("format") {
            failures.push(format!(
                "format {input:?} base {base:?} home {home:?} /{forward}: {:?} != {format:?}",
                text("format")
            ));
        }
        let windows_home = home.starts_with("\\\\") || home.get(1..2) == Some(":");
        let rooted = if windows_home {
            input.starts_with(['/', '\\']) || input.get(1..2) == Some(":")
        } else {
            input.starts_with('/')
        };
        if !forward && (rooted || home.is_empty()) {
            let abbreviate = path::abbreviate_home(input, home);
            if abbreviate != text("abbreviate") {
                failures
                    .push(format!("abbreviate {input:?} home {home:?}: {:?} != {abbreviate:?}", text("abbreviate")));
            }
        }
    }
    assert!(failures.is_empty(), "{} cases differ:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn clicks_select_rows_and_the_backdrop_closes_the_dialog() {
    let kit = kit(72, 30);
    let chosen = Rc::new(RefCell::new(Vec::new()));
    let log = chosen.clone();
    kit.dialogs.replace(
        move |cx| {
            let mut props = SelectProps::new("Select model", models());
            let log = log.clone();
            props.on_select = Some(Rc::new(move |option| log.borrow_mut().push(option.value)));
            select::select(cx, props).0
        },
        None,
        Default::default(),
    );
    let screen = kit.app.render();
    let row = (0..30u16).find(|&y| screen.row(y as u32).contains("Claude Opus")).unwrap();
    // A right button's release over a row does not choose it.
    kit.app.mouse(MouseEventKind::Down(MouseButton::Right), 20, row);
    kit.app.mouse(MouseEventKind::Up(MouseButton::Right), 20, row);
    kit.app.advance(Duration::from_millis(1));
    assert!(chosen.borrow().is_empty(), "{:?}", chosen.borrow());
    kit.app.click(20, row);
    assert_eq!(*chosen.borrow(), ["opus"]);
    assert!(kit.dialogs.is_open());
    kit.app.click(0, 0);
    assert!(!kit.dialogs.is_open());
}

// Opens a select of `options` with a footer action, and returns its handle.
fn open_select(kit: &Kit, options: Vec<SelectOption<usize>>) -> select::Select<usize> {
    let handle = Rc::new(RefCell::new(None));
    let slot = handle.clone();
    kit.dialogs.replace(
        move |cx| {
            let mut props = SelectProps::new("Pick", options.clone());
            props.actions = vec![SelectAction::new("model.dialog.favorite", "favorite", |_| {})];
            let (view, select) = select::select(cx, props);
            *slot.borrow_mut() = Some(select);
            view
        },
        None,
        Default::default(),
    );
    kit.app.render();
    handle.take().unwrap()
}

fn numbered(count: usize, title: impl Fn(usize) -> String) -> Vec<SelectOption<usize>> {
    (0..count).map(|i| SelectOption::new(title(i), i)).collect()
}

#[test]
fn a_select_opens_and_resizes_in_a_twelve_row_terminal() {
    let kit = kit(72, 12);
    open_models(&kit);
    kit.app.press("down");
    kit.app.render();
    let kit = self::kit(72, 30);
    open_models(&kit);
    kit.app.resize(72, 12);
    kit.app.press("down");
    kit.app.render();
    // A move while the list has no rows shows the selection once the terminal grows, not the list's end.
    let kit = self::kit(72, 30);
    open_select(&kit, numbered(30, |i| format!("Item {i:02}.")));
    kit.app.resize(1, 1);
    kit.app.render();
    kit.app.press("pagedown");
    kit.app.render();
    kit.app.resize(40, 18);
    kit.app.render();
    let screen = kit.app.render().text();
    assert!(screen.contains("Item 10."), "{screen}");
}

// A long list mounts the rows near the view and stands in for the others at their height: whatever moved it, the
// view shows a run of consecutive rows with the selection among them, and the list holds a page or so of rows.
#[test]
fn a_long_select_mounts_only_the_rows_near_the_view() {
    let kit = kit(72, 30);
    // Headers every 7 options and a second line every 5, so entries differ in height.
    let options = (0..2_000)
        .map(|i| {
            let title = if i % 5 == 0 { format!("Item {i:04}\nmore") } else { format!("Item {i:04}") };
            // Multi-line descriptions and headers take their rows too.
            let header = if i / 7 % 4 == 0 { "\nmore" } else { "" };
            let option = SelectOption::new(title, i).category(format!("Group {:03}{header}", i / 7));
            if i % 3 == 0 { option.description("a\nb") } else { option }
        })
        .collect();
    let select = open_select(&kit, options);
    // The items on screen, and the screen row of the first.
    fn shown(kit: &Kit) -> (Vec<usize>, u16) {
        let screen = kit.app.render().text();
        let items = screen.split("Item ").skip(1).filter_map(|rest| rest.get(..4)?.parse().ok()).collect();
        (items, screen.lines().position(|line| line.contains("Item ")).unwrap_or(0) as u16)
    }
    type Step = fn(&Kit);
    let steps: [(&str, Step); 8] = [
        ("down", |kit| press(kit, "down", 25, false)),
        ("page down", |kit| press(kit, "pagedown", 40, true)),
        ("end", |kit| press(kit, "end", 1, false)),
        ("wrap to the start", |kit| press(kit, "down", 1, false)),
        ("wrap to the end", |kit| press(kit, "up", 1, false)),
        ("filter", |kit| kit.app.type_text("Item 07")),
        ("clear the filter", |kit| press(kit, "backspace", 7, false)),
        ("wheel", |kit| (0..60).for_each(|_| kit.app.scroll(30, shown(kit).1, true))),
    ];
    for (step, run) in steps {
        run(&kit);
        let ((items, _), screen) = (shown(&kit), kit.app.text());
        // A filter lists its matches by score.
        assert!(step == "filter" || items.windows(2).all(|pair| pair[1] == pair[0] + 1), "{step}: {items:?}\n{screen}");
        if step != "wheel" {
            let selected = select.selected().unwrap().value;
            assert!(items.contains(&selected), "{step}: {selected} not in {items:?}\n{screen}");
        }
        assert!(select.mounted() < 40, "{step}: {} rows mounted", select.mounted());
    }
    // A row the wheel brought into view takes a click.
    let (items, row) = shown(&kit);
    assert!(items[0] > 20, "{items:?}");
    kit.app.click(30, row);
    kit.app.advance(Duration::from_millis(1));
    assert_eq!(select.selected().unwrap().value, items[0]);
}

#[test]
fn options_prepended_before_a_kept_selection_show_it_in_the_same_frame() {
    let kit = kit(72, 30);
    let slot = Rc::new(RefCell::new(None));
    let handle = slot.clone();
    let open = move |cx: &_| {
        let mut props = SelectProps::new("Pick", numbered(30, |i| format!("Item {i:03}.")));
        props.preserve_selection = true;
        let (view, select) = select::select(cx, props);
        *handle.borrow_mut() = Some(select);
        view
    };
    kit.dialogs.replace(open, None, Default::default());
    kit.app.render();
    let options = (0..130).map(|i| SelectOption::new(format!("Item {i:03}."), (i + 30) % 130)).collect();
    slot.take().unwrap().set_options(options);
    let screen = kit.app.render().text();
    assert!(screen.contains("Item 100."), "{screen}");
}

/// Options that land for a filter that matched none show from the top, with the first one selected and in view, though
/// the list was scrolled before the filter emptied it (TS remounts the scroll box).
#[test]
fn options_for_a_filter_that_matched_none_show_from_the_top() {
    let kit = kit(72, 30);
    let slot = Rc::new(RefCell::new(None));
    let handle = slot.clone();
    kit.dialogs.replace(
        move |cx| {
            let mut props = SelectProps::new("Pick", numbered(30, |i| format!("Item {i:02}.")));
            props.preserve_selection = true;
            let (view, select) = select::select(cx, props);
            *handle.borrow_mut() = Some(select);
            view
        },
        None,
        Default::default(),
    );
    kit.app.render();
    let select = slot.take().unwrap();
    press(&kit, "down", 25, true);
    assert!(select.scroll_top() > 0.0);
    kit.app.type_text("Older");
    assert!(kit.app.render().text().contains("No results found"));
    let older = (0..20).map(|i| SelectOption::new(format!("Older {i:02}."), 100 + i));
    select.set_options(numbered(30, |i| format!("Item {i:02}.")).into_iter().chain(older).collect());
    let screen = kit.app.render().text();
    let first = select.filtered()[0].title.clone();
    assert_eq!(select.selected().map(|option| option.title), Some(first.clone()));
    assert!(screen.lines().any(|line| line.contains("┃") && line.contains(&first)), "{first} not shown:\n{screen}");
}

#[test]
fn a_select_follows_a_terminal_resize() {
    for ((width, height), (to_width, to_height)) in [((80, 50), (48, 22)), ((48, 22), (80, 50))] {
        let fresh = self::kit(to_width, to_height);
        open_select(&fresh, numbered(30, |i| format!("Item {i}")));
        let expected = fresh.app.render().text();
        let kit = self::kit(width, height);
        open_select(&kit, numbered(30, |i| format!("Item {i}")));
        kit.app.resize(to_width, to_height);
        assert_eq!(kit.app.render().text(), expected);
    }
}

#[test]
fn multi_line_titles_scroll_by_the_rows_they_draw() {
    let kit = kit(72, 30);
    let select = open_select(
        &kit,
        numbered(
            15,
            |i| if i == 0 { format!("{}{}", "x".repeat(65), "\nmore".repeat(10)) } else { format!("Item {i}") },
        ),
    );
    kit.app.press("down");
    let screen = kit.app.render().text();
    assert!(screen.contains("Item 1"), "{screen}");
    assert_eq!(select.scroll_top(), 0.0);

    let kit = self::kit(72, 30);
    open_select(&kit, numbered(15, |i| format!("Item {i}\nsecond\nthird")));
    for _ in 0..5 {
        kit.app.press("down");
        kit.app.render();
    }
    // An overflowing list cuts off rather than giving its last row to a `…` (#64934).
    let screen = kit.app.render().text();
    assert!(!screen.contains('…'), "{screen}");
    assert!(screen.contains("Item 5"), "{screen}");
}

#[test]
fn a_theme_change_restyles_the_open_dialog_in_place() {
    let light = Catalog::default().load("opencode", ThemeMode::Light).unwrap().theme;
    type Open = fn(&Kit);
    let cases: [(&str, Open); 3] = [
        ("select", |kit| {
            open_long(kit);
            kit.app.type_text("a");
            press(kit, "down", 12, true);
        }),
        ("prompt", |kit| {
            open_prompt(kit, prompt::PromptProps { title: "Rename".into(), ..prompt::PromptProps::default() });
            kit.app.type_text("new name");
            kit.app.press("left");
        }),
        ("confirm", |kit| {
            open_confirm(kit, &Rc::default());
            kit.app.press("left");
        }),
    ];
    for (name, open) in cases {
        let kit = kit(72, 30);
        open(&kit);
        let dark = kit.app.render();
        kit.dialogs.set_theme(light.clone());
        let restyled = kit.app.render();
        assert_ne!(restyled, dark, "{name}");
        let fresh = self::kit(72, 30);
        fresh.dialogs.set_theme(light.clone());
        open(&fresh);
        assert_eq!(restyled, fresh.app.render(), "{name}");
        // The kept state still works: typing goes on where the cursor was.
        kit.app.type_text("x");
        fresh.app.type_text("x");
        assert_eq!(kit.app.render(), fresh.app.render(), "{name} after typing");
    }
}

// Expected: TS keeps `busy` through a theme change, so a prompt built again in a new theme while it saves stays busy
// and does not submit twice.
#[test]
fn a_prompt_rebuilt_while_saving_stays_busy() {
    let light = Catalog::default().load("opencode", ThemeMode::Light).unwrap().theme;
    let kit = kit(72, 30);
    let submitted = Rc::new(RefCell::new(0));
    let count = submitted.clone();
    let handle = open_prompt(
        &kit,
        prompt::PromptProps {
            title: "Rename".into(),
            value: Some("name".into()),
            busy_text: Some("Saving…".into()),
            on_confirm: Some(Rc::new(move |_| *count.borrow_mut() += 1)),
            ..Default::default()
        },
    );
    kit.app.press("return");
    assert_eq!(*submitted.borrow(), 1);
    handle.borrow().as_ref().unwrap().set_busy(true);
    kit.dialogs.set_theme(light);
    let screen = kit.app.render().text();
    assert!(screen.contains("Saving…"), "{screen}");
    let rebuilt = handle.borrow().clone().unwrap();
    assert!(rebuilt.busy());
    kit.app.press("return");
    assert_eq!(*submitted.borrow(), 1);
    rebuilt.set_busy(false);
    kit.app.press("return");
    assert_eq!(*submitted.borrow(), 2);
}

#[test]
fn a_queued_toast_keeps_the_selection_and_a_resize_narrows_the_toast() {
    let kit = kit(70, 12);
    let toasts = toasts(&kit);
    toasts.show(toast::ToastOptions::new(toast::Variant::Info, "copy this message"));
    let screen = kit.app.render().text();
    let (y, line) = screen.lines().enumerate().find(|(_, line)| line.contains("copy this message")).unwrap();
    let x = line[..line.find("copy").unwrap()].chars().count() as u16;
    kit.app.drag((x, y as u16), (x + 8, y as u16));
    kit.app.render();
    toasts.show(toast::ToastOptions::new(toast::Variant::Info, "second"));
    assert!(kit.app.render().text().contains("+1 more"));
    assert_eq!(kit.app.app().selected_text().as_deref(), Some("copy this"));

    let message = "A sixty-column toast message that wraps at the narrow width";
    let narrow = self::kit(40, 12);
    let narrow_toasts = self::toasts(&narrow);
    narrow_toasts.show(toast::ToastOptions::new(toast::Variant::Info, message));
    let expected = narrow.app.render().text();
    let kit = self::kit(80, 12);
    let toasts = self::toasts(&kit);
    toasts.show(toast::ToastOptions::new(toast::Variant::Info, message));
    kit.app.render();
    kit.app.resize(40, 12);
    assert_eq!(kit.app.render().text(), expected);
}

#[test]
fn keeps_rows_mounted_while_the_filter_changes() {
    let kit = kit(80, 30);
    let options = vec![
        SelectOption::new("alpha one", "alpha-one").category("A"),
        SelectOption::new("alpha two", "alpha-two").category("A"),
        SelectOption::new("beta one", "beta-one").category("B"),
    ];
    kit.dialogs.replace(
        move |cx| {
            let mut props = SelectProps::new("Pick", options.clone());
            props.flat = true;
            select::select(cx, props).0
        },
        None,
        Default::default(),
    );
    let screen = kit.app.render().text();
    assert!(screen.contains("beta one"), "{screen}");

    // Each option's Text sits inside: inner row -> option_row (bar + inner) -> row.view -> scroll content.
    let row_view = |needle: &str| {
        let screen = kit.app.text();
        let (y, line) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} not on screen:\n{screen}"));
        let x = line[..line.find(needle).unwrap()].chars().count() as u16;
        let chain: Vec<AnyWidget> =
            std::iter::successors(kit.app.app().widget_at(x, y as u16), |widget| widget.parent()).collect();
        (chain[3].id(), chain[4].id())
    };
    let (alpha_one, list_id) = row_view("alpha one");
    let (alpha_two, list_two) = row_view("alpha two");
    let (_, list_beta) = row_view("beta one");
    assert_eq!(list_id, list_two);
    assert_eq!(list_id, list_beta);

    kit.app.type_text("alpha");
    let screen = kit.app.render().text();
    assert!(screen.contains("alpha two") && !screen.contains("beta one"), "{screen}");
    assert_eq!(row_view("alpha one"), (alpha_one, list_id));
    assert_eq!(row_view("alpha two"), (alpha_two, list_id));

    kit.app.type_text(" t");
    let screen = kit.app.render().text();
    assert!(!screen.contains("alpha one"), "{screen}");
    assert_eq!(row_view("alpha two"), (alpha_two, list_id));

    for _ in 0.."alpha t".len() {
        kit.app.press("backspace");
    }
    let screen = kit.app.render().text();
    assert!(screen.contains("beta one"), "{screen}");
    // The row that stayed listed is kept when the list goes back to its groups.
    assert_eq!(row_view("alpha two"), (alpha_two, list_id));
}

#[test]
fn search_description_and_empty_search_footer_apply_only_while_flattened() {
    let kit = kit(80, 20);
    let mut option = SelectOption::new("Model One", "m1").category("Free");
    option.search_description = Some("OpenCode".into());
    option.search_footer = Some(String::new());
    kit.dialogs.replace(
        move |cx| {
            let mut props = SelectProps::new("Models", vec![option.clone()]);
            props.flat = true;
            select::select(cx, props).0
        },
        None,
        Default::default(),
    );
    let screen = kit.app.render().text();
    assert!(screen.contains("Free") && screen.contains("Model One") && !screen.contains("OpenCode"), "{screen}");

    kit.app.type_text("Model");
    let screen = kit.app.render().text();
    assert!(screen.contains("Model One OpenCode"), "{screen}");
    assert!(!screen.contains("Free"), "empty search_footer must suppress category fallback:\n{screen}");
}
