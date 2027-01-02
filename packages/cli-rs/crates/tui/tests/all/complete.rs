//! Exercise completion through key bindings, submitted parts, and persisted recents.

use crate::support::{self, DIRECTORY, Fake, Harness, Log, WAIT, deref_harness, list};

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_api::transport::{BoxFuture, Request, Response, Transport};
use opencode_store::Location;
use opencode_store::location::Catalog;
use opencode_tui::Deps;
use opencode_tui_ui::path::Flavor;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

fn fake() -> Fake {
    Fake::new(|seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/agent") => (
            200,
            list(
                DIRECTORY,
                json!([
                    support::agent("build", "primary", false),
                    support::agent("general", "subagent", false),
                    support::agent("explore", "all", false),
                    support::agent("secret", "subagent", true),
                ]),
            ),
        ),
        ("GET", "/api/command") => {
            (200, list(DIRECTORY, json!([{ "name": "review", "description": "Review changes" }])))
        }
        ("GET", "/api/skill") => (
            200,
            list(
                DIRECTORY,
                json!([
                    {
                        "id": "release-notes", "name": "release-notes", "description": "Write release notes.",
                        "path": "/skills/release-notes/SKILL.md", "content": "",
                    },
                    {
                        "id": "grill-me", "name": "grill-me", "description": "Grill the plan.",
                        "path": "/skills/grill-me/SKILL.md", "content": "",
                    },
                    {
                        "id": "grill-me-html", "name": "grill-me-html", "description": "Grill the plan as HTML.",
                        "path": "/skills/grill-me-html/SKILL.md", "content": "",
                    },
                ]),
            ),
        ),
        ("GET", "/api/reference") => (
            200,
            list(
                DIRECTORY,
                json!([
                    { "name": "docs", "path": "/refs/docs", "source": { "type": "local", "path": "/refs/docs" } },
                    { "name": "hidden", "path": "/refs/h", "hidden": true, "source": { "type": "local", "path": "/refs/h" } },
                ]),
            ),
        ),
        ("GET", "/api/fs/find") => (
            200,
            list(DIRECTORY, json!([{ "path": "src/main.rs", "type": "file" }, { "path": "src", "type": "directory" }])),
        ),
        // The location's directory lists as it is; a subdirectory is `path.resolve`d, `D:\project\packages` on
        // Windows.
        ("GET", "/api/fs/list") => {
            let path = seen.param("path");
            let entries = match path.as_str() {
                "/project" => json!([
                    { "path": "packages", "type": "directory" }, { "path": ".git", "type": "directory" },
                    { "path": "README.md", "type": "file" },
                ]),
                path if path == Flavor::NATIVE.resolve(&["/project/packages"]) => json!([
                    { "path": "packages/tui", "type": "directory" }, { "path": "packages/cli", "type": "directory" },
                ]),
                _ => json!([]),
            };
            (200, list(DIRECTORY, entries))
        }
        ("GET", "/api/vcs") => (200, list(DIRECTORY, json!({ "branch": { "current": "main", "default": "main" } }))),
        ("POST", path) if path.ends_with("/prompt") => {
            (200, support::prompted(seen, seen.body["delivery"].as_str().unwrap_or("steer")))
        }
        ("POST", path) if path.ends_with("/command") || path.ends_with("/move") => (204, Value::Null),
        _ => support::base(seen, DIRECTORY),
    })
}

struct Setup {
    harness: Harness,
    seen: Log,
    home: opencode_util::temp::TempDir,
}

deref_harness!(Setup);

impl Setup {
    fn new() -> Self {
        Self::with_home(opencode_util::temp::tempdir().unwrap())
    }

    fn with_home(home: opencode_util::temp::TempDir) -> Self {
        let fake = fake();
        let seen = fake.log();
        Self::mount(Arc::new(fake), seen, home)
    }

    /// The prompt over `server`'s configured references.
    fn over(server: &Held) -> Self {
        Self::mount(Arc::new(server.clone()), server.fake.log(), opencode_util::temp::tempdir().unwrap())
    }

    fn mount(transport: Arc<dyn Transport>, seen: Log, home: opencode_util::temp::TempDir) -> Self {
        let deps = Deps { roots: support::roots(support::paths(home.path()), "latest"), ..support::deps(transport) };
        let setup = Self { harness: support::mount(90, 30, deps), seen, home };
        setup.wait_for("Model M");
        setup
    }

    /// Each `/api/fs/list` path asked for, with the location directory it was listed in.
    fn listings(&self) -> Vec<(String, String)> {
        let seen = self.seen.lock().unwrap();
        let listings = seen.iter().filter(|seen| seen.path == "/api/fs/list");
        listings.map(|seen| (seen.param("path"), seen.param("location[directory]"))).collect()
    }

    fn listed(&self, path: &str) -> bool {
        self.listings().iter().any(|(listed, _)| listed == path)
    }

    /// Each `/api/fs/find` query asked for.
    fn finds(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        seen.iter().filter(|seen| seen.path == "/api/fs/find").map(|seen| seen.param("query")).collect()
    }

    fn found(&self, query: &str) -> bool {
        self.finds().iter().any(|found| found == query)
    }

    fn sent_files(&self) -> Value {
        self.wait_request("POST", "/api/session/ses_a/prompt", 1)[0].1["files"].clone()
    }

    fn requests(&self, method: &str, suffix: &str) -> Vec<(String, Value)> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|seen| seen.method == method && seen.path.ends_with(suffix))
            .map(|seen| (seen.query.clone(), seen.body.clone()))
            .collect()
    }

    fn wait_request(&self, method: &str, suffix: &str, count: usize) -> Vec<(String, Value)> {
        let found = self.app.wait_until(WAIT, || self.requests(method, suffix).len() >= count);
        assert!(found, "no {method} …{suffix}: {:?}\n{}", self.seen.lock().unwrap(), self.app.text());
        self.requests(method, suffix)
    }

    fn state_file(&self, name: &str) -> String {
        std::fs::read_to_string(self.home.path().join("state").join(name)).unwrap_or_default()
    }

    fn wait_file(&self, name: &str, text: &str) -> String {
        let found = self.app.wait_until(WAIT, || self.state_file(name).contains(text));
        assert!(found, "{name} has {:?}\n{}", self.state_file(name), self.app.text());
        self.state_file(name)
    }
}
#[test]
fn slash_lists_commands_and_enter_runs_one_without_arguments() {
    let setup = Setup::new();
    setup.app.type_text("/");
    let screen = setup.wait_for("/agents");
    for row in ["/btw", "/cd", "/compact", "Change working directory"] {
        assert!(screen.contains(row), "{row:?} missing:\n{screen}");
    }
    setup.app.type_text("re");
    setup.wait_for("Review changes");
    for _ in 0..2 {
        setup.app.press("backspace");
    }
    // One row per command, under the alias the search names.
    setup.app.type_text("resu");
    let screen = setup.wait_for("/resume");
    assert_eq!((screen.matches("Switch session").count(), screen.contains("/sessions")), (1, false), "{screen}");
    setup.app.press("return");
    setup.wait_for("Fix the parser");
    assert_eq!(setup.text(), "");
    assert!(setup.requests("POST", "/prompt").is_empty());
}

/// Commands absent from this fixture's session route. `/find` needs the `session-find`
/// experiment (`find::session_find_is_gated_by_experiment_and_opens_via_keybinds_and_slash`).
const SLASH_ELSEWHERE: &[&str] = &["restart", "update", "highlights", "redo", "terminal", "find"];

// Compare registered slash names and aliases with their declarations in the reference client.
#[test]
fn slash_names_and_aliases_match_the_typescript_sources() {
    let tui = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tui/src");
    let mut expected: Vec<String> = typescript_slashes(&tui);
    expected.sort();
    let setup = Setup::new();
    let mut actual: Vec<String> = setup
        .tui
        .data
        .read(|_| setup.tui.keymap.commands())
        .into_iter()
        .filter_map(|command| {
            let slash = command.slash?;
            let mut aliases = slash.aliases.clone();
            aliases.sort();
            Some(format!("{} /{} {aliases:?}", command.id, slash.name))
        })
        .collect();
    actual.sort();
    actual.dedup();
    let missing: Vec<_> = expected
        .iter()
        .filter(|entry| !actual.contains(entry))
        .filter(|entry| !SLASH_ELSEWHERE.iter().any(|name| entry.contains(&format!(" /{name} "))))
        .collect();
    // Rust's own (X03-automations-dialog).
    let own = "automations.list /automations []";
    let extra: Vec<_> = actual.iter().filter(|entry| !expected.contains(entry) && *entry != own).collect();
    assert!(missing.is_empty() && extra.is_empty(), "TypeScript only: {missing:#?}\nRust only: {extra:#?}");
}

/// Find command IDs and aliases in slash declarations, ignoring lines outside each declaration.
fn typescript_slashes(dir: &Path) -> Vec<String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    entries.sort();
    entries
        .into_iter()
        .flat_map(|path| {
            if path.is_dir() {
                return typescript_slashes(&path);
            }
            if !path.extension().is_some_and(|extension| extension == "ts" || extension == "tsx") {
                return Vec::new();
            }
            let text = std::fs::read_to_string(&path).unwrap();
            text.match_indices("slash: {")
                .map(|(at, _)| {
                    let block = &text[at..at + text[at..].find('}').unwrap()];
                    let name = quoted_after(block, "name: ").unwrap();
                    let mut aliases: Vec<String> = block
                        .find("aliases: [")
                        .map(|start| {
                            let list = &block[start + "aliases: [".len()..];
                            list[..list.find(']').unwrap()].split('"').skip(1).step_by(2).map(str::to_owned).collect()
                        })
                        .unwrap_or_default();
                    aliases.sort();
                    let before = &text[..at];
                    let id = ["id: \"", "name: \""]
                        .iter()
                        .filter_map(|key| before.rfind(key).map(|start| start + key.len() - 1))
                        .max()
                        .and_then(|start| quoted_after(&before[start..], ""))
                        .unwrap();
                    format!("{id} /{name} {aliases:?}")
                })
                .collect()
        })
        .collect()
}

fn quoted_after(text: &str, key: &str) -> Option<String> {
    let rest = &text[text.find(key)? + key.len()..];
    let rest = &rest[rest.find('"')? + 1..];
    Some(rest[..rest.find('"')?].to_owned())
}

#[test]
fn server_commands_complete_then_send_and_can_be_queued() {
    let setup = Setup::new();
    setup.app.type_text("/rev");
    setup.wait_for("Review changes");
    setup.app.press("return");
    assert_eq!(setup.text(), "/review ");
    setup.wait_gone("Review changes");
    setup.app.type_text("now");
    setup.app.press("return");
    let sent = setup.wait_request("POST", "/api/session/ses_a/command", 1);
    assert_eq!(sent[0].1["name"], "review");
    assert_eq!(sent[0].1["text"], "now");
    assert_eq!(sent[0].1["delivery"], "steer");

    // `prompt.queue` (<leader>return) on an open list completes the server command first.
    setup.app.type_text("/rev");
    setup.wait_for("Review changes");
    setup.app.press("ctrl+x");
    setup.app.press("return");
    let sent = setup.wait_request("POST", "/api/session/ses_a/command", 2);
    assert_eq!(sent[1].1["name"], "review");
    assert_eq!(sent[1].1["delivery"], "queue");
}

#[test]
fn agent_mentions_are_one_unit_and_are_sent_as_parts() {
    let setup = Setup::new();
    setup.app.type_text("ask @");
    let screen = setup.wait_for("@general");
    assert!(screen.contains("@explore"), "{screen}");
    assert!(!screen.contains("@build") && !screen.contains("@secret"), "{screen}");
    setup.app.type_text("gen");
    setup.wait_gone("@explore");
    setup.app.press("return");
    assert_eq!(setup.text(), "ask @general ");
    let marks = setup.textarea().extmarks();
    assert_eq!(marks.len(), 1);
    assert_eq!((marks[0].start, marks[0].end), (4, 12));
    assert!(marks[0].options.atomic && marks[0].options.style.is_some());
    setup.app.press("backspace");
    setup.app.press("backspace");
    assert_eq!(setup.text(), "ask ");
    assert!(setup.textarea().extmarks().is_empty());

    // Tab picks too; the part moves with the text typed before it.
    setup.app.type_text("@gen");
    setup.wait_for("@general");
    setup.app.press("tab");
    setup.app.type_text("now");
    setup.app.press("ctrl+a");
    setup.app.type_text("please ");
    setup.app.press("ctrl+e");
    setup.app.press("return");
    let sent = setup.wait_request("POST", "/api/session/ses_a/prompt", 1);
    assert_eq!(sent[0].1["text"], "please ask @general now");
    assert_eq!(
        sent[0].1["agents"],
        json!([{ "name": "general", "mention": { "start": 11, "end": 19, "text": "@general" } }])
    );
    assert_eq!(sent[0].1["files"], json!([]));

    setup.app.press("up");
    assert_eq!(setup.text(), "please ask @general now");
    let marks = setup.textarea().extmarks();
    assert_eq!(marks.len(), 1);
    assert_eq!((marks[0].start, marks[0].end), (11, 19));
}

#[test]
fn a_theme_switch_restyles_mentions_and_the_popup_in_place() {
    support::assert_restyles_in_place(
        Setup::new,
        |setup| {
            setup.app.type_text("ask @gen");
            setup.wait_for("@general");
            setup.app.press("return");
            setup.app.type_text("and @ex");
        },
        |screen| screen.contains("@explore") && screen.contains("ask @general and @ex"),
    );
}

#[test]
fn a_mention_keeps_its_part_through_a_theme_switch() {
    let setup = Setup::new();
    setup.app.type_text("ask @gen");
    setup.wait_for("@general");
    setup.app.press("return");
    let before = setup.textarea().extmarks()[0];
    assert!(setup.tui.theme.borrow_mut().set("tokyonight"));
    setup.tui.theme_changed();
    let after = setup.textarea().extmarks();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].range(), before.range());
    assert!(after[0].options.atomic);
    let style = opencode_tui_ui::code::syntax_theme(&setup.tui.page()).get("extmark.agent");
    assert_eq!(after[0].options.style, style);
    assert_ne!(after[0].options.style, before.options.style);
    setup.app.type_text("now");
    setup.app.press("return");
    let sent = setup.wait_request("POST", "/api/session/ses_a/prompt", 1);
    assert_eq!(sent[0].1["text"], "ask @general now");
    assert_eq!(
        sent[0].1["agents"],
        json!([{ "name": "general", "mention": { "start": 4, "end": 12, "text": "@general" } }])
    );
}

// Undo restores the mention and its attachment (#63989's `rebindChip`).
#[test]
fn undo_brings_a_mention_back_with_its_attachment() {
    let setup = Setup::new();
    setup.app.type_text("ask @gen");
    setup.wait_for("@general");
    setup.app.press("return");
    let mark = setup.textarea().extmarks()[0];
    setup.app.press("backspace");
    setup.app.press("backspace");
    assert_eq!(setup.text(), "ask ");
    setup.app.press("super+z");
    assert_eq!(setup.text(), "ask @general");
    assert_eq!(setup.textarea().extmarks(), [mark]);
    // The space too, which closes the completion the restored mention opened.
    setup.app.press("super+z");
    assert_eq!(setup.text(), "ask @general ");
    setup.wait_gone("@explore");
    setup.app.press("return");
    let sent = setup.wait_request("POST", "/api/session/ses_a/prompt", 1);
    assert_eq!(sent[0].1["text"], "ask @general ");
    assert_eq!(
        sent[0].1["agents"],
        json!([{ "name": "general", "mention": { "start": 4, "end": 12, "text": "@general" } }])
    );
}

#[test]
fn file_mentions_search_record_frecency_and_carry_line_ranges() {
    let setup = Setup::new();
    setup.app.type_text("@ma");
    setup.wait_for("src/main.rs");
    // `m`'s results can show before the search for `ma` goes out.
    let searched = setup.app.wait_until(WAIT, || {
        setup
            .requests("GET", "/api/fs/find")
            .iter()
            .any(|(query, _)| query.contains("query=ma") && query.contains("limit=20"))
    });
    assert!(searched, "{:?}", setup.requests("GET", "/api/fs/find"));
    setup.app.press("return");
    assert_eq!(setup.text(), "@src/main.rs ");
    // Frecency resolves against the working directory: `D:\project\src\main.rs` on Windows, with its drive. The URI
    // names the server's path, by the server's flavour.
    let main = Flavor::NATIVE.resolve(&[DIRECTORY, "src/main.rs"]);
    let frecency = setup.wait_file("frecency.jsonl", &serde_json::to_string(&main).unwrap());
    let line: Value = serde_json::from_str(frecency.lines().next().unwrap()).unwrap();
    assert_eq!(line["path"], main);
    assert_eq!(line["frequency"], 1);

    setup.app.type_text("@src/main.rs#3-5");
    // The list's row, not the typed text: until the search for it lands, Enter picks `#3`.
    setup.wait_for("┃ src/main.rs#3-5 ");
    setup.app.press("return");
    setup.app.type_text("fix");
    setup.app.press("return");
    let sent = setup.wait_request("POST", "/api/session/ses_a/prompt", 1);
    assert_eq!(sent[0].1["text"], "@src/main.rs @src/main.rs#3-5 fix");
    // The range is no part of the search: `src/main.rs` was searched once, and the rows took each range from it.
    let finds = setup.finds();
    assert_eq!(finds.iter().filter(|query| *query == "src/main.rs").count(), 1, "{finds:?}");
    assert!(finds.iter().all(|query| !query.contains('#')), "{finds:?}");
    assert_eq!(
        sent[0].1["files"],
        json!([
            { "uri": "file:///project/src/main.rs", "name": "src/main.rs",
              "mention": { "start": 0, "end": 12, "text": "@src/main.rs" } },
            { "uri": "file:///project/src/main.rs?start=3&end=5", "name": "src/main.rs#3-5",
              "mention": { "start": 13, "end": 29, "text": "@src/main.rs#3-5" } },
        ])
    );
}

#[test]
fn skills_and_references_are_listed_and_sent() {
    let setup = Setup::new();
    setup.app.type_text("@");
    let rows = ["@release-notes", "Write release notes.", "@docs", "/refs/docs", "skill", "reference", "agent"];
    let listed = setup.app.wait_until(WAIT, || {
        let screen = setup.app.text();
        rows.iter().all(|row| screen.contains(row))
    });
    let screen = setup.app.text();
    assert!(listed, "{rows:?} missing:\n{screen}");
    assert!(!screen.contains("@hidden"), "{screen}");
    let finds = setup.requests("GET", "/api/fs/find").len();
    setup.app.type_text("docs");
    setup.wait_gone("@release-notes");
    setup.app.press("return");
    setup.app.type_text("@rel");
    setup.wait_for("@release-notes");
    setup.app.press("return");
    assert_eq!(setup.text(), "@docs @release-notes ");
    assert!(setup.requests("GET", "/api/fs/find").iter().all(|(query, _)| !query.contains("query=docs")), "{finds}");
    setup.app.press("return");
    let sent = setup.wait_request("POST", "/api/session/ses_a/prompt", 1);
    assert_eq!(
        sent[0].1["files"],
        json!([{ "uri": "file:///refs/docs", "name": "docs",
                 "mention": { "start": 0, "end": 5, "text": "@docs" } }])
    );
    assert_eq!(
        sent[0].1["skills"],
        json!([{ "id": "release-notes", "mention": { "start": 6, "end": 20, "text": "@release-notes" } }])
    );
}

#[test]
fn extending_a_picked_skill_attaches_the_longer_skill() {
    let setup = Setup::new();
    setup.app.type_text("@grill-me");
    setup.wait_for("@grill-me-html");
    setup.app.press("return");
    assert_eq!(setup.text(), "@grill-me ");
    setup.app.press("backspace");
    setup.app.type_text("-html");
    setup.app.press("escape");
    assert_eq!(setup.text(), "@grill-me-html");
    setup.app.press("return");
    let sent = setup.wait_request("POST", "/api/session/ses_a/prompt", 1);
    assert_eq!(sent[0].1["text"], "@grill-me-html");
    assert_eq!(
        sent[0].1["skills"],
        json!([{ "id": "grill-me-html", "mention": { "start": 0, "end": 14, "text": "@grill-me-html" } }])
    );
}

#[test]
fn cd_completes_directories_moves_the_session_and_keeps_recents() {
    let setup = Setup::new();
    setup.app.type_text("/cd ");
    let screen = setup.wait_for("packages/");
    assert!(!screen.contains(".git") && !screen.contains("README"), "{screen}");
    let lists = setup.wait_request("GET", "/api/fs/list", 1);
    assert!(lists[0].0.contains("path=%2Fproject"), "{lists:?}");
    // Tab opens the directory; Enter takes the first row (the typed directory itself).
    setup.app.press("tab");
    assert_eq!(setup.text(), "/cd packages/");
    setup.wait_for("packages/tui/");
    setup.app.press("down");
    setup.app.press("return");
    assert_eq!(setup.text(), "/cd packages/tui/");
    setup.wait_gone("packages/cli/");
    setup.app.press("return");
    let moves = setup.wait_request("POST", "/api/session/ses_a/move", 1);
    assert_eq!(moves[0].1["directory"], "packages/tui/");
    let tui = Flavor::NATIVE.resolve(&[DIRECTORY, "packages/tui/"]);
    let recents = setup.wait_file("latest/tui/directory-recents.json", &serde_json::to_string(&tui).unwrap());
    let recents: Value = serde_json::from_str(&recents).unwrap();
    assert_eq!(recents["projects"]["project"][0]["directory"], tui);

    // An empty argument lists recents first; Ctrl+D twice forgets one.
    setup.app.type_text("/cd ");
    setup.wait_for("recent");
    setup.app.press("ctrl+d");
    setup.wait_for("Press ctrl+d to confirm");
    setup.app.press("ctrl+d");
    setup.wait_gone("recent");
    setup.wait_file("latest/tui/directory-recents.json", "\"project\":[]");
}

#[test]
fn an_open_cd_picker_shows_the_recents_a_write_merges_back() {
    use opencode_local::lock;

    let home = opencode_util::temp::tempdir().unwrap();
    let state = home.path().join("state");
    std::fs::create_dir_all(state.join("latest/tui")).unwrap();
    std::fs::write(
        state.join("latest/tui/directory-recents.json"),
        r#"{"projects":{"project":[{"directory":"/legacy-dir","usedAt":1}]}}"#,
    )
    .unwrap();
    let acquire =
        |locks: &Path, file: &Path| lock::acquire(locks, &file.to_string_lossy(), &lock::Options::default()).unwrap();
    // The startup load waits on the frecency file first, so the touch runs before it reads the recents.
    let frecency = acquire(&state.join("locks"), &state.join("frecency.jsonl"));
    let setup = Setup::with_home(home);
    let recents = acquire(&state.join("latest/locks"), &state.join("latest/tui/directory-recents.json"));
    setup.tui.prompt.complete.touch(&setup.tui, "project", "/new-dir");
    frecency.release().unwrap();
    setup.app.type_text("/cd ");
    setup.wait_for("packages/");
    let screen = setup.wait_for("/new-dir");
    assert!(!screen.contains("/legacy-dir"), "{screen}");
    recents.release().unwrap();
    setup.wait("the merged recents show", || setup.tui.prompt.complete.recents("project").len() == 2);
    setup.wait_for("/legacy-dir");
}

#[test]
fn the_hidden_autocomplete_popup_mounts_no_option_rows() {
    let setup = Setup::new();
    setup.app.type_text("/theme");
    setup.wait_for("Switch theme");
    let marker = std::rc::Rc::new(());
    support::mark_at(&setup.app, "Switch theme", 1, &marker);
    assert!(std::rc::Rc::strong_count(&marker) > 1, "expected option rows to mount while visible");

    setup.app.press("escape");
    setup.wait_gone("Switch theme");
    setup.app.render();
    assert_eq!(std::rc::Rc::strong_count(&marker), 1, "hidden autocomplete popup still has mounted option rows");

    setup.app.press("backspace");
    setup.wait_for("Switch theme");
    setup.app.press("return");
    setup.wait_for("Search themes");
}

#[test]
fn escape_hides_and_ctrl_c_dismisses_the_command() {
    let setup = Setup::new();
    setup.app.type_text("/xyz");
    setup.wait_for("No matching commands");
    setup.app.press("escape");
    setup.wait_gone("No matching commands");
    assert_eq!(setup.text(), "/xyz");
    setup.app.press("backspace");
    setup.wait_for("No matching commands");
    setup.app.press("ctrl+c");
    setup.wait_gone("No matching commands");
    assert_eq!(setup.text(), "");
    // Up wraps to the last command and scrolls to it; Down wraps back to the first.
    setup.app.type_text("/");
    setup.wait_for("/agents");
    setup.app.press("up");
    setup.wait_gone("/agents");
    assert!(setup.app.text().contains("/variants"), "{}", setup.app.text());
    setup.app.press("down");
    setup.wait_for("/agents");
}

#[test]
fn an_open_list_stays_open_when_the_route_mounts_again() {
    let setup = Setup::new();
    setup.app.type_text("/se");
    setup.wait_for("/sessions");
    setup.app.press("down");
    let before = setup.app.render().text();
    opencode_plugin::Host::remount(&*opencode_tui::plugins::host::host(&setup.tui));
    assert_eq!(setup.app.render().text(), before);
    setup.app.type_text("ssions");
    setup.wait_for("/sessions");
    setup.app.press("return");
    setup.wait_for("Fix the parser");
    assert_eq!(setup.text(), "");
}

#[test]
fn a_list_typed_before_a_remounted_composer_lays_out_shows_every_row() {
    let screen = |remount: bool| {
        let setup = Setup::new();
        setup.app.render();
        if remount {
            opencode_plugin::Host::remount(&*opencode_tui::plugins::host::host(&setup.tui));
        }
        setup.app.type_text("/se");
        setup.wait_for("Open settings");
        setup.app.render();
        setup.app.advance(Duration::from_millis(50));
        setup.app.render().text()
    };
    let twin = screen(false);
    assert!(twin.contains("/sessions") && twin.contains("/settings"), "{twin}");
    assert_eq!(screen(true), twin);
}

#[test]
fn the_replay_settles_a_list_typed_before_its_composer_laid_out() {
    let screen = |remount: bool| {
        let setup = Setup::new();
        setup.app.render();
        if remount {
            opencode_plugin::Host::remount(&*opencode_tui::plugins::host::host(&setup.tui));
        }
        setup.app.type_text("/se");
        setup.wait_for("Open settings");
        let settled = crate::app::settle(&setup.app, &|| 0, None, |_| true);
        (settled, setup.app.render().text())
    };
    let (twin, text) = screen(false);
    assert!(text.contains("/sessions") && text.contains("/settings"), "{text}");
    let (remounted, after) = screen(true);
    assert!(remounted == twin, "{after}\nthe twin:\n{text}");
}

#[test]
fn an_open_list_keeps_its_height_across_two_remounts_in_one_turn() {
    let setup = Setup::new();
    setup.app.type_text("/se");
    setup.wait_for("/sessions");
    setup.app.press("down");
    let before = setup.app.render().text();
    let host = opencode_tui::plugins::host::host(&setup.tui);
    opencode_plugin::Host::remount(&*host);
    opencode_plugin::Host::remount(&*host);
    assert_eq!(setup.app.render().text(), before);
}

#[test]
fn a_dialog_over_an_open_list_keeps_its_keys_across_a_remount() {
    let setup = Setup::new();
    let remount = || opencode_plugin::Host::remount(&*opencode_tui::plugins::host::host(&setup.tui));
    setup.app.type_text("/se");
    setup.wait_for("/sessions");
    for close in ["escape", "ctrl+c"] {
        setup.dispatch("plugins.list");
        setup.wait_for("show internal");
        remount();
        assert_eq!(setup.tui.keymap.mode(), "modal", "{close}");
        setup.app.press(close);
        assert!(!setup.tui.dialogs.is_open(), "{close} left the dialog open:\n{}", setup.app.text());
        assert!(!setup.app.app().is_quitting(), "{close} ended the client");
        setup.wait_for("/sessions");
        assert_eq!(setup.text(), "/se");
    }
}

#[test]
fn a_file_list_keeps_its_results_and_selection_across_a_remount() {
    let picked = |remount: bool| {
        let setup = Setup::new();
        setup.app.type_text("@ma");
        let searched = setup.app.wait_until(WAIT, || {
            setup.requests("GET", "/api/fs/find").iter().any(|(query, _)| query.contains("query=ma"))
        });
        assert!(searched, "{:?}", setup.requests("GET", "/api/fs/find"));
        setup.wait_for("src/main.rs");
        let searches = setup.requests("GET", "/api/fs/find").len();
        setup.app.press("down");
        if remount {
            opencode_plugin::Host::remount(&*opencode_tui::plugins::host::host(&setup.tui));
        }
        let again =
            setup.app.wait_until(Duration::from_millis(200), || setup.requests("GET", "/api/fs/find").len() > searches);
        assert!(!again, "searched again: {:?}", setup.requests("GET", "/api/fs/find"));
        setup.app.press("return");
        setup.text()
    };
    let twin = picked(false);
    assert_ne!(twin, "@src/main.rs ", "row 1 is another row than the first");
    assert_eq!(picked(true), twin);
}

fn mention_main(setup: &Setup) {
    setup.app.type_text("@ma");
    setup.wait_for("src/main.rs");
    setup.app.press("return");
    setup.app.press("ctrl+c");
}

#[test]
fn frecency_file_is_shared_with_typescript() {
    let Some(root) = support::ts_root() else { return };
    let setup = Setup::new();
    mention_main(&setup);
    mention_main(&setup);
    let rust = setup.wait_file("frecency.jsonl", "\"frequency\":2");
    assert_eq!(rust.lines().count(), 2, "{rust}");
    let state = setup.home.path().join("state");
    let main = Flavor::NATIVE.resolve(&[DIRECTORY, "src/main.rs"]);
    let readme = Flavor::NATIVE.resolve(&[DIRECTORY, "README.md"]);

    // The last frequency line for a path wins.
    let frequencies = support::solid_oracle(
        "E.3-frecency.ts",
        &root,
        &[&state, Path::new(DIRECTORY)],
        &json!(["src/main.rs", "README.md"]),
    );
    assert_eq!(frequencies, json!({ (main.as_str()): 3, (readme): 1 }));
    let typescript = std::fs::read_to_string(state.join("frecency.jsonl")).unwrap();
    assert_eq!(typescript.lines().next(), rust.lines().nth(1));
    assert_eq!(typescript.lines().count(), 3, "{typescript}");

    let home = opencode_util::temp::TempDir::new().unwrap();
    std::fs::create_dir_all(home.path().join("state")).unwrap();
    std::fs::copy(state.join("frecency.jsonl"), home.path().join("state/frecency.jsonl")).unwrap();
    let again = Setup::with_home(home);
    mention_main(&again);
    let written = again.wait_file("frecency.jsonl", "\"frequency\":4");
    let last: Value = serde_json::from_str(written.lines().last().unwrap()).unwrap();
    assert_eq!((last["path"].clone(), last["frequency"].clone()), (json!(main), json!(4)));
    assert_eq!(written.lines().count(), 3, "{written}");
}

/// The configured references of `prompt-reference-autocomplete.test.tsx` and their listings, in the location `/project`
/// (`C:\proj` for the Windows reference). Without `home`, its root fails to list.
fn references(home: bool) -> Fake {
    Fake::new(move |seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/api/reference") => (
            200,
            list(
                &seen.param("location[directory]"),
                json!([
                    { "name": "home", "path": "/refs/home", "source": { "type": "local", "path": "/refs/home" } },
                    { "name": "winref", "path": "C:\\Users\\dev\\docs",
                      "source": { "type": "local", "path": "C:\\Users\\dev\\docs" } },
                    { "name": "remote", "path": "/cache/github.com/owner/repo",
                      "source": { "type": "git", "repository": "https://github.com/owner/repo" } },
                    { "name": "secret", "path": "/refs/secret", "hidden": true,
                      "source": { "type": "local", "path": "/refs/secret" } },
                ]),
            ),
        ),
        ("GET", "/api/fs/find") => (200, list(DIRECTORY, json!([{ "path": "src/homepage.tsx", "type": "file" }]))),
        ("GET", "/api/fs/list") => {
            let path = seen.param("path");
            let (directory, data) = match path.as_str() {
                "/refs/home" if seen.param("location[directory]") == "/project-b" => {
                    ("/project-b", json!([{ "path": "../refs/home/b-only.md", "type": "file" }]))
                }
                "/refs/home" if home => (
                    DIRECTORY,
                    json!([
                        { "path": "../refs/home/guides/", "type": "directory" },
                        { "path": "../refs/home/notes/", "type": "directory" },
                        { "path": "../refs/home/README.md", "type": "file" },
                        { "path": "../refs/outside.txt", "type": "file" },
                    ]),
                ),
                "/refs/home/guides" => (DIRECTORY, json!([{ "path": "../refs/home/guides/intro.md", "type": "file" }])),
                "C:\\Users\\dev\\docs" => {
                    ("C:\\proj", json!([{ "path": "..\\Users\\dev\\docs\\src\\", "type": "directory" }]))
                }
                "C:\\Users\\dev\\docs\\src" => {
                    ("C:\\proj", json!([{ "path": "..\\Users\\dev\\docs\\src\\app.ts", "type": "file" }]))
                }
                "/cache/github.com/owner/repo" => {
                    (DIRECTORY, json!([{ "path": "../cache/github.com/owner/repo/index.ts", "type": "file" }]))
                }
                _ => {
                    return (
                        404,
                        json!({ "_tag": "FileNotFoundError", "path": path, "message": "Directory not found" }),
                    );
                }
            };
            (200, list(directory, data))
        }
        _ => support::base(seen, DIRECTORY),
    })
}

/// A server that holds the responses it is told to, by `/api/fs/list` path or request path, until their gate opens.
#[derive(Clone)]
struct Held {
    fake: Arc<Fake>,
    gates: Arc<Mutex<HashMap<String, Arc<Semaphore>>>>,
    /// How many held responses went through their gate.
    served: Arc<AtomicUsize>,
}

impl Held {
    fn new(fake: Fake) -> Self {
        Self { fake: Arc::new(fake), gates: Arc::default(), served: Arc::default() }
    }

    fn served(&self) -> usize {
        self.served.load(Ordering::SeqCst)
    }

    /// Holds the responses for `key` asked for from now on, until the gate returned gets a permit.
    fn hold(&self, key: &str) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        self.gates.lock().unwrap().insert(key.to_owned(), gate.clone());
        gate
    }
}

impl Transport for Held {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        let key = match request.url.path() {
            "/api/fs/list" => {
                request.url.query_pairs().find(|(name, _)| name == "path").unwrap_or_default().1.into_owned()
            }
            path => path.to_owned(),
        };
        let gate = self.gates.lock().unwrap().get(&key).cloned();
        let response = self.fake.send(request);
        Box::pin(async move {
            // The permit goes back, so one opens the gate for good.
            let Some(gate) = gate else { return response.await };
            drop(gate.acquire().await.map_err(|error| error.to_string())?);
            let response = response.await;
            self.served.fetch_add(1, Ordering::SeqCst);
            response
        })
    }
}

#[test]
fn a_bare_reference_stays_selectable_and_tab_walks_it_in_the_active_location() {
    let setup = Setup::over(&Held::new(references(true)));
    setup.app.type_text("@home");
    setup.wait_for_all(&["@home", "reference"]);
    assert!(setup.listings().is_empty(), "{:?}", setup.listings());
    setup.app.press("return");
    assert_eq!(setup.text(), "@home ");

    // Tab opens the reference as `@home/` and lists it in the active location, never the reference's own.
    setup.app.type_text("@home");
    setup.wait_for("reference");
    setup.app.press("tab");
    assert_eq!(setup.text(), "@home @home/");
    let screen = setup.wait_for_all(&["home/guides/", "home/notes/", "home/README.md"]);
    assert!(!screen.contains("outside.txt"), "{screen}");
    assert!(setup.listed("/refs/home"));
    assert!(setup.listings().iter().all(|(_, directory)| directory == DIRECTORY), "{:?}", setup.listings());

    // A listed directory opens without doubling its `/`.
    setup.app.press("tab");
    assert_eq!(setup.text(), "@home @home/guides/");
    setup.wait_for("home/guides/intro.md");
    setup.app.press("return");
    assert_eq!(setup.text(), "@home @home/guides/intro.md ");
    setup.app.press("return");
    assert_eq!(
        setup.sent_files(),
        json!([
            { "uri": "file:///refs/home", "name": "home", "mention": { "start": 0, "end": 5, "text": "@home" } },
            { "uri": "file:///refs/home/guides/intro.md", "name": "home/guides/intro.md",
              "mention": { "start": 6, "end": 27, "text": "@home/guides/intro.md" } },
        ])
    );
}

#[test]
fn reference_line_ranges_apply_without_listing_again_and_never_to_directories() {
    let server = Held::new(references(true));
    let setup = Setup::over(&server);
    setup.app.type_text("@home/guides/in");
    setup.wait_for("home/guides/intro.md");
    // Every new listing starts at the reference's root; held, it would clear the rows for good.
    let gate = server.hold("/refs/home");
    let listings = setup.listings().len();
    setup.app.type_text("#");
    assert!(setup.app.text().contains("┃ home/guides/intro.md "), "{}", setup.app.text());
    setup.app.type_text("10-20");
    assert!(setup.app.text().contains("┃ home/guides/intro.md#10-20 "), "{}", setup.app.text());
    assert_eq!(setup.listings().len(), listings);
    gate.add_permits(1);
    setup.app.press("return");
    assert_eq!(setup.text(), "@home/guides/intro.md#10-20 ");

    setup.app.type_text("@home/notes#5");
    let screen = setup.wait_for("┃ home/notes/");
    assert!(!screen.contains("home/notes/#5"), "{screen}");
    setup.app.press("return");
    assert_eq!(setup.text(), "@home/guides/intro.md#10-20 @home/notes/ ");

    setup.app.type_text("@home/README#9-");
    setup.wait_for("home/README.md#9-");
    setup.app.press("return");
    assert_eq!(setup.text(), "@home/guides/intro.md#10-20 @home/notes/ @home/README.md#9- ");
    setup.app.press("return");
    assert_eq!(
        setup.sent_files(),
        json!([
            { "uri": "file:///refs/home/guides/intro.md?start=10&end=20", "name": "home/guides/intro.md#10-20",
              "mention": { "start": 0, "end": 27, "text": "@home/guides/intro.md#10-20" } },
            { "uri": "file:///refs/home/notes/", "name": "home/notes/",
              "mention": { "start": 28, "end": 40, "text": "@home/notes/" } },
            { "uri": "file:///refs/home/README.md?start=9", "name": "home/README.md#9-",
              "mention": { "start": 41, "end": 59, "text": "@home/README.md#9-" } },
        ])
    );
}

#[test]
fn windows_and_git_references_keep_their_alias_and_send_the_servers_uri() {
    let setup = Setup::over(&Held::new(references(true)));
    setup.app.type_text("@winref/src/app");
    setup.wait_for("winref/src/app.ts");
    assert!(setup.listed("C:\\Users\\dev\\docs\\src"), "{:?}", setup.listings());
    setup.app.press("return");
    assert_eq!(setup.text(), "@winref/src/app.ts ");

    setup.app.type_text("@remote/");
    setup.wait_for("remote/index.ts");
    setup.app.press("return");
    assert_eq!(setup.text(), "@winref/src/app.ts @remote/index.ts ");
    assert!(setup.listings().iter().all(|(_, directory)| directory == DIRECTORY), "{:?}", setup.listings());
    setup.app.press("return");
    assert_eq!(
        setup.sent_files(),
        json!([
            { "uri": "file:///C:/Users/dev/docs/src/app.ts", "name": "winref/src/app.ts",
              "mention": { "start": 0, "end": 18, "text": "@winref/src/app.ts" } },
            { "uri": "file:///cache/github.com/owner/repo/index.ts", "name": "remote/index.ts",
              "mention": { "start": 19, "end": 35, "text": "@remote/index.ts" } },
        ])
    );
}

#[test]
fn hidden_references_and_longer_names_search_the_workspace_and_a_failed_listing_shows_no_workspace_files() {
    let setup = Setup::over(&Held::new(references(false)));
    setup.app.type_text("@secret/");
    setup.wait("the workspace search for secret/", || setup.found("secret/"));
    assert!(!setup.listed("/refs/secret"), "{:?}", setup.listings());

    (0..8).for_each(|_| setup.app.press("backspace"));
    setup.app.type_text("@homepage");
    setup.wait_for("src/homepage.tsx");
    (0..4).for_each(|_| setup.app.press("backspace"));
    setup.app.type_text("/");
    let screen = setup.wait_for("Could not search files");
    assert!(!screen.contains("src/homepage.tsx"), "{screen}");
}

#[test]
fn leaving_a_failed_reference_listing_and_coming_back_lists_it_again() {
    let setup = Setup::over(&Held::new(references(false)));
    setup.app.type_text("@home/");
    setup.wait_for("Could not search files");
    setup.app.press("backspace");
    setup.wait_for("reference");
    setup.app.type_text("/");
    let listed = || setup.listings().iter().filter(|(path, _)| path == "/refs/home").count();
    setup.wait("a second listing of /refs/home", || listed() == 2);
    setup.wait_for("Could not search files");
}

#[test]
fn a_reference_listing_in_flight_shows_no_workspace_files() {
    let server = Held::new(references(true));
    let gate = server.hold("/refs/home");
    let setup = Setup::over(&server);
    setup.app.type_text("@hom");
    setup.wait_for("src/homepage.tsx");
    setup.app.type_text("e/");
    setup.wait("the listing of /refs/home", || setup.listed("/refs/home"));
    let screen = setup.wait_for("Searching…");
    assert!(!screen.contains("src/homepage.tsx"), "{screen}");
    gate.add_permits(1);
    setup.wait_for("home/README.md");
}

#[test]
fn opening_a_reference_directory_clears_the_parent_rows_while_it_lists() {
    let server = Held::new(references(true));
    let gate = server.hold("/refs/home/guides");
    let setup = Setup::over(&server);
    setup.app.type_text("@home/");
    setup.wait_for_all(&["home/guides/", "home/README.md"]);
    setup.app.press("tab");
    assert_eq!(setup.text(), "@home/guides/");
    setup.wait("the listing of /refs/home/guides", || setup.listed("/refs/home/guides"));
    let screen = setup.wait_for("Searching…");
    assert!(!screen.contains("home/README.md"), "{screen}");
    // Enter has no parent row to pick.
    setup.app.press("return");
    assert_eq!(setup.text(), "@home/guides/");
    gate.add_permits(1);
    setup.wait_for("home/guides/intro.md");
}

#[test]
fn another_references_rows_never_show_while_it_lists() {
    let server = Held::new(references(true));
    let setup = Setup::over(&server);
    setup.app.type_text("@home/");
    setup.wait_for("home/README.md");
    // Held, the searches on the way leave `home`'s listing the last that landed, at the same subquery.
    let _searches = server.hold("/api/fs/find");
    let gate = server.hold("/cache/github.com/owner/repo");
    (0..5).for_each(|_| setup.app.press("backspace"));
    setup.app.type_text("remote/");
    let screen = setup.wait_for("Searching…");
    assert!(!screen.contains("home/README.md"), "{screen}");
    gate.add_permits(1);
    setup.wait_for("remote/index.ts");
}

#[test]
fn a_listing_hidden_in_flight_never_shows_when_the_list_opens_again() {
    let server = Held::new(references(true));
    let first = server.hold("/refs/home");
    let setup = Setup::over(&server);
    setup.app.type_text("@home/");
    setup.wait("the first listing", || setup.listed("/refs/home"));
    setup.app.press("escape");
    setup.wait_gone("Searching…");
    // The dropped listing lands while the list is hidden.
    let second = server.hold("/refs/home");
    first.add_permits(1);
    setup.wait("the dropped listing", || server.served() == 1);
    setup.app.press("backspace");
    setup.app.type_text("/");
    setup.wait("the second listing", || setup.listings().len() == 2);
    let screen = setup.wait_for("Searching…");
    assert!(!screen.contains("home/README.md"), "{screen}");
    second.add_permits(1);
    setup.wait_for("home/README.md");
}

#[test]
fn a_moved_session_lists_its_new_location_and_never_shows_the_old_rows() {
    let server = Held::new(references(true));
    let setup = Setup::over(&server);
    // The new location's references are read already, as after a visit.
    let moved = Location::new("/project-b");
    setup.app.app().spawn(setup.tui.data.catalog_sync(Catalog::Reference, Some(&moved)), |_, _| {});
    let read =
        || setup.tui.data.read(|state| state.location(Some(&moved)).is_some_and(|data| data.reference.is_some()));
    setup.wait("the references of /project-b", read);
    setup.app.type_text("@home/");
    setup.wait_for("home/README.md");
    let gate = server.hold("/refs/home");
    let data = json!({ "sessionID": "ses_a", "location": { "directory": "/project-b" }, "projectID": "project" });
    setup.tui.data.apply(vec![support::event("ses_a", "session.moved", 1, data)]);
    setup.wait("the listing in /project-b", || setup.listings().iter().any(|(_, directory)| directory == "/project-b"));
    let screen = setup.wait_for("Searching…");
    assert!(!screen.contains("home/README.md"), "{screen}");
    gate.add_permits(1);
    setup.wait_for("home/b-only.md");
}

#[test]
fn references_that_load_late_route_a_query_typed_before() {
    let server = Held::new(references(true));
    let gate = server.hold("/api/reference");
    let setup = Setup::over(&server);
    setup.app.type_text("@home/");
    setup.wait("the workspace search for home/", || setup.found("home/"));
    gate.add_permits(1);
    setup.wait_for("home/README.md");
}
