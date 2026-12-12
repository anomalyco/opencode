//! The storybook's Long tool group story (Timeline › Long tool group): a turn that used 40
//! tools, its group near the timeline's end as in Kit's capture (t988). O opens or shuts it, the
//! end held as Desktop's pinned timeline keeps it; S scrolls into the open group so its header sticks to the top;
//! R replays open, scroll, then shut from the stuck header.

use opencode_kit::model::{Assistant, Message, Part, ToolPayload, ToolStatus};
use rune::{Play, Tx};

use crate::App;
use crate::stories::{Trigger, replay, sid};

#[path = "tool_group/drip.rs"] mod tool_group_drip;

pub const KEYS: &[Trigger] = &[
    replay(open),
    Trigger { key: 'o', label: "Open or shut the group", run: |s, tx| flip(s, tx) },
    Trigger { key: 'a', label: "Add live action", run: |s, _| add_next_step(s) },
    Trigger { key: 's', label: "Scroll into the group", run: |s, tx| scroll(s, tx) },
];

/// The group's row key (`turns::fold` keys a group by its first tool's id).
pub const GROUP: &str = "c-call_fold_00";
const TOOLS: usize = 40;
const LIVE_TOOLS: usize = 50;
/// The tall group's first tool id, and so its row key (`turns::fold`).
const TALL_GROUP: &str = "c-call_tall_00";
/// A group as long as Kit's capture (64 rows), most a flat Code Mode `execute` drawing its
/// nested calls and output under the trigger.
const TALL_TOOLS: usize = 64;

const GROUP_VARIANTS: &[(&str, usize)] = &[
    ("Settled (40 tools)", 0),
    ("In progress (50 actions)", 1),
    ("Interactive (50 in progress)", 2),
    ("Tall Code Mode (64 actions)", 3),
    ("Settled (40 tools, measured)", 4),
    ("Simultaneous drip", 5),
    ("Settled (400 tools, measured)", 6),
];

/// Ends session `session` with a prompt, a turn that used [`TOOLS`] tools, and its answer.
pub fn add_long_group(s: &mut App, session: &str) {
    add_settled_group(s, session, TOOLS);
}

fn add_settled_group(s: &mut App, session: &str, count: usize) {
    let Some(t) = s.transcripts.get_mut(session) else { return };
    let names = ["read", "grep", "shell", "glob", "read", "execute", "skill"];
    let parts: Vec<Part> = (0..count)
        .map(|k| {
            let name = names[k % names.len()];
            Part::tool(
                format!("call_fold_{k:02}"),
                name,
                ToolStatus::Completed,
                vec![],
                ToolPayload::new(name, serde_json::Value::Null, serde_json::Value::Null),
            )
        })
        .collect();
    t.messages.push(Message::User { id: "msg_zzfold0".into(), text: "Look through the reconnect code again before you merge.".into() });
    t.messages.push(Message::Assistant(Assistant { id: "msg_zzfold1".into(), completed: Some(1).into(), parts: parts.into(), ..Default::default() }));
    let answer = vec![Part::Text { text: "Read it all again: the watchdog and the backoff hold up.".into() }];
    t.messages.push(Message::Assistant(Assistant { id: "msg_zzfold2".into(), completed: Some(2).into(), parts: answer.into(), ..Default::default() }));
}

/// One row of the tall group, keyed `call_tall_{k:02}`: every eighth a compact read, the rest a
/// flat Code Mode `execute` with six nested calls and a dozen output lines.
fn tall_tool_part(k: usize) -> Part {
    let id = format!("call_tall_{k:02}");
    if k % 8 == 7 {
        let input = serde_json::json!({ "path": format!("src/module_{k:02}.rs") });
        return Part::tool(id, "read", ToolStatus::Completed, vec![], ToolPayload::new("read", input, serde_json::Value::Null));
    }
    let calls: Vec<serde_json::Value> = (0..6)
        .map(|n| serde_json::json!({ "tool": "read", "status": "completed", "input": { "path": format!("src/step_{k:02}_{n}.rs") } }))
        .collect();
    let output = (0..12).map(|n| format!("read src/step_{k:02}_{n}.rs")).collect::<Vec<_>>().join("\n");
    let input = serde_json::json!({ "code": format!("for (let n = 0; n < 6; n++) await tools.read({{ path: \"src/step_{k:02}.rs\" }});") });
    let metadata = serde_json::json!({ "toolCalls": calls, "output": output });
    Part::tool(id, "execute", ToolStatus::Completed, vec![], ToolPayload::new("execute", input, metadata))
}

/// Ends `session` with a long history, then the turn whose [`TALL_TOOLS`] rows are mostly flat
/// Code Mode `execute` blocks, as in Kit's capture (Hex annotation `1796882700705`): a group of
/// 64 rows that used to open with a 1-2 frame slam to the top.
fn add_tall_group(s: &mut App, session: &str) {
    // Keep one row per execute: flattening changes the trigger to the first nested call.
    s.settings.new_code_mode_timeline = Some(false);
    let dir = s.session(session).map(|i| i.directory.clone()).filter(|d| !d.is_empty());
    crate::session::meta::flags::set_fixture(s, dir, "full_codemode", true);
    let Some(t) = s.transcripts.get_mut(session) else { return };
    for n in 0..8 {
        t.messages.push(Message::User { id: format!("msg_zztallu{n}"), text: format!("Keep going through the reconnect work, pass {n}.").into() });
        t.messages.push(Message::Assistant(Assistant {
            id: format!("msg_zztalla{n}"),
            completed: Some(n as i64 + 1).into(),
            parts: vec![Part::Text { text: "The watchdog and the backoff hold up; moving on to the next file.".into() }].into(),
            ..Default::default()
        }));
    }
    let parts: Vec<Part> = (0..TALL_TOOLS).map(tall_tool_part).collect();
    t.messages.push(Message::User { id: "msg_zztall0".into(), text: "Now scan and read the rest in one pass.".into() });
    t.messages.push(Message::Assistant(Assistant { id: "msg_zztall1".into(), completed: Some(9).into(), parts: parts.into(), ..Default::default() }));
    let answer = vec![Part::Text { text: "Read them all: nothing else points at the reconnect bug.".into() }];
    t.messages.push(Message::Assistant(Assistant { id: "msg_zztall2".into(), completed: Some(10).into(), parts: answer.into(), ..Default::default() }));
}

fn live_tool_part(k: usize, status: ToolStatus) -> Part {
    let (name, input) = match k % 6 {
        0 => ("shell", serde_json::json!({ "command": format!("cargo check -p crate_{k:02} --all-targets") })),
        1 => ("read", serde_json::json!({ "filePath": format!("crates/session-view/src/module_{k:02}.rs") })),
        2 => ("grep", serde_json::json!({ "pattern": format!("scroll_to_bottom_{k:02}") })),
        3 => ("glob", serde_json::json!({ "pattern": format!("crates/**/step_{k:02}*.rs") })),
        4 => ("execute", serde_json::json!({ "code": format!("await tools.read({{ path: \"src/step_{k:02}.rs\" }});") })),
        _ => ("skill", serde_json::json!({ "name": format!("check-{k:02}") })),
    };
    let payload = ToolPayload::new(name, input, serde_json::Value::Null);
    Part::tool(format!("call_fold_{k:02}"), name, status, vec![], payload)
}

/// Ends session `session` with an in-progress turn that has already run [`LIVE_TOOLS`] actions
/// and is still actively executing the last one.
fn add_live_long_group(s: &mut App, session: &str) {
    let Some(t) = s.transcripts.get_mut(session) else { return };
    let parts: Vec<Part> = (0..LIVE_TOOLS)
        .map(|k| live_tool_part(k, if k + 1 == LIVE_TOOLS { ToolStatus::Running } else { ToolStatus::Completed }))
        .collect();
    t.messages.push(Message::User { id: "msg_zzfold0".into(), text: "Audit every scroll anchor and fold transition across the timeline crates.".into() });
    t.messages.push(Message::Assistant(Assistant { id: "msg_zzfold1".into(), completed: None.into(), parts: parts.into(), ..Default::default() }));
    s.running.insert(session.to_owned());
}

fn push_live_step(s: &mut App, session: &str) {
    let Some(t) = s.transcripts.get_mut(session) else { return };
    let Some(Message::Assistant(a)) = t.messages.last_mut() else { return };
    let mut parts = a.parts.to_vec();
    if let Some(Part::Tool(t)) = parts.last_mut() {
        t.status = ToolStatus::Completed;
    }
    let next = parts.len();
    parts.push(live_tool_part(next, ToolStatus::Running));
    a.parts = parts.into();
}

fn add_next_step(s: &mut App) {
    let id = sid(s);
    push_live_step(s, &id);
}

fn open(s: &mut App, tx: &mut Play<App>) {
    s.finish_stream();
    let id = sid(s);
    match *s.fixture_run.variant {
        1 => {
            add_live_long_group(s, &id);
            let id1 = id.clone();
            tx.after(0.8, |s, tx| flip(s, tx));
            tx.after(2.2, move |s, _| push_live_step(s, &id1));
            tx.after(3.0, |s, tx| flip(s, tx));
            tx.after(3.9, |s, tx| flip(s, tx));
        }
        2 => add_live_long_group(s, &id),
        3 => {
            add_tall_group(s, &id);
            tx.after(0.8, |s, tx| flip(s, tx));
            tx.after(2.2, |s, tx| flip(s, tx));
        }
        4 | 6 => {
            add_settled_group(s, &id, if *s.fixture_run.variant == 6 { 400 } else { TOOLS });
            tx.after(0.6, |s, tx| flip(s, tx));
            tx.after(if *s.fixture_run.variant == 6 { 1.6 } else { 0.95 }, |s, tx| scroll(s, tx));
            tx.after(2.8, |s, tx| flip(s, tx));
        }
        5 => tool_group_drip::open(s, tx, &id),
        _ => {
            add_long_group(s, &id);
            tx.after(0.6, |s, tx| flip(s, tx));
            tx.after(1.6, |s, tx| scroll(s, tx));
            tx.after(2.8, |s, tx| flip(s, tx));
        }
    }
}

/// Opens or shuts the group, as a press on its header does. Variants 3–6 call
/// [`session_view::turns::press_group`] directly to exercise the lazy backward height estimator.
fn flip(s: &mut App, tx: &mut Tx) {
    match *s.fixture_run.variant {
        3 => return crate::turns::press_group(s, tx, &sid(s), TALL_GROUP),
        4..=6 => return crate::turns::press_group(s, tx, &sid(s), GROUP),
        _ => {}
    }
    let count = if matches!(*s.fixture_run.variant, 1 | 2) { LIVE_TOOLS } else { TOOLS };
    crate::disclosure::toggle_group_rows(GROUP.into(), count as f32 * 32.0, count)(s, tx);
}

/// Scrolls into the open group under its stuck header (picking a mounted tail step while rising).
fn scroll(s: &mut App, tx: &mut Tx) {
    let (v, (group, stem, count)) = (*s.fixture_run.variant, match *s.fixture_run.variant { 3 => (TALL_GROUP, "call_tall_", TALL_TOOLS), 6 => (GROUP, "call_fold_", 400), _ => (GROUP, "call_fold_", TOOLS) });
    if s.timeline_fx.expanded.contains(group) {
        let idx = s.timeline_fx.expanded.opening_tail_skip(group).map_or(20, |skip| (skip + 4).min(count - 1));
        let kind = match v { 3 if idx % 8 == 7 => "reads", 1 | 2 | 5 if idx % 6 == 1 => "reads", 1 | 2 | 5 if idx % 6 == 5 => "skills", 0 | 4 | 6 if matches!(idx % 7, 0 | 4) => "reads", _ => "step" };
        tx.scroll_key_to(crate::turns::group_step_path(group, &format!("{kind}-{stem}{idx:02}")), 160.0);
    }
}

const KNOBS: &[rune_knobs::Group] = &[rune_knobs::Group::new("Tool group", "stage", &[crate::disclosure::FOLD_SPEED, crate::knobs::ROW_GROWTH, crate::disclosure::FOLD_FEATHER])];

const EXEC_SHEET_VARIANTS: &[(&str, usize)] = &[
    ("JSON output", 0),
    ("Short scalar (200)", 1),
    ("Long line (x-scroll)", 2),
    ("Long independent scroll", 3),
    ("Failed error", 4),
    ("Running", 5),
];

const EXEC_SHEET_KEYS: &[Trigger] = &[replay(|s, _| execute_sheet_variant(s, *s.fixture_run.variant))];

rune_register::register!(crate::stories::STORY_LIST: crate::stories::Story = [
    crate::stories::Story::session("Timeline/Long tool group", KEYS).knobs(KNOBS).variants(GROUP_VARIANTS),
    crate::stories::Story::session("Timeline/Tool row fold", ROW_KEYS).knobs(ROW_KNOBS),
    crate::stories::Story::session("Dialogs/Execute", EXEC_SHEET_KEYS).variants(EXEC_SHEET_VARIANTS),
]);

// Timeline › Tool row fold (t1484): the tour's shell group open, its Shell and Execute rows
// folding open and shut on the group's fold spring, the rows below sliding with them. O opens
// or shuts the Shell, E the Execute; R replays both.
const ROW_KEYS: &[Trigger] = &[
    replay(open_rows),
    Trigger { key: 'o', label: "Open or shut the Shell", run: |s, tx| press(s, tx, SHELL) },
    Trigger { key: 'e', label: "Open or shut the Execute", run: |s, tx| press(s, tx, EXECUTE) },
];

const SHELL: &str = "call_shell_tour";
const EXECUTE: &str = "call_execute_tour";

fn open_rows(s: &mut App, tx: &mut Play<App>) {
    tour(s, Some("c-call_shell_tour"), &[]);
    tx.after(0.6, |s, tx| press(s, tx, SHELL));
    tx.after(1.5, |s, tx| press(s, tx, EXECUTE));
    tx.after(2.4, |s, tx| press(s, tx, EXECUTE));
    tx.after(3.3, |s, tx| press(s, tx, SHELL));
}

/// Opens or shuts tool `id` (both shut by default in Compact), as a press on its row does.
fn press(s: &mut App, tx: &mut Tx, id: &str) {
    crate::disclosure::toggle(session_view::tools::key(id), format!("tool-{id}"))(s, tx);
}

const ROW_KNOBS: &[rune_knobs::Group] = &[rune_knobs::Group::new("Tool rows", "stage", &[crate::disclosure::FOLD_SPEED, crate::disclosure::FOLD_FEATHER])];

/// The fixture's tour session, which calls every kind of tool once, and the groups its turns
/// fold into (`turns::fold` keys a group by its first tool's id).
const TOUR_GROUPS: &[&str] = &["c-call_list_tour", "c-call_webfetch_tour", "c-call_edit_tour", "c-call_shell_tour", "c-call_shellerr_tour"];

/// The tour with its groups open: `group` alone, the session ending on the turn that holds it,
/// and `open` (tool rows, `tool:{id}`) open inside it. With no group, every group is open and
/// the whole session shows.
fn tour(s: &mut App, group: Option<&str>, open: &[&str]) {
    *s.route = crate::Route::here(crate::stories::fixture_ids::TOUR.into());
    let groups: Vec<&str> = group.map_or_else(|| TOUR_GROUPS.to_vec(), |g| vec![g]);
    s.timeline_fx.expanded.extend(groups.iter().chain(open).map(|k| (*k).to_owned()));
    let Some(first) = group.and_then(|g| g.strip_prefix("c-")) else { return };
    if let Some(t) = s.transcripts.get_mut(crate::stories::fixture_ids::TOUR)
        && let Some(at) = t.messages.iter().position(|m| matches!(m, Message::Assistant(a) if a.parts.iter().any(|p| matches!(p, Part::Tool(t) if &*t.id == first))))
    {
        t.messages.truncate(at + 1);
    }
}

/// The tour's last turn still running: a shell streaming its output, a web search under way and
/// an edit the model is still writing.
fn tour_running(s: &mut App) {
    tour(s, Some("c-call_shell_tour"), &[]);
    let Some(t) = s.transcripts.get_mut(crate::stories::fixture_ids::TOUR) else { return };
    let tool = |id: &str, name: &str, status, input: serde_json::Value, metadata: serde_json::Value| {
        Part::tool(id, name, status, vec![], ToolPayload::new(name, input, metadata))
    };
    let parts = vec![
        tool("call_live_shell", "shell", ToolStatus::Running, serde_json::json!({ "command": "kiln test --all" }), serde_json::json!({ "output": "running 126 tests\ntest cache::tests::evicts_oldest ... ok\ntest graph::tests::cycles_are_errors ... ok\n" })),
        tool("call_live_search", "websearch", ToolStatus::Running, serde_json::json!({ "query": "kiln doctor exit codes" }), serde_json::Value::Null),
        tool("call_live_edit", "edit", ToolStatus::Pending, serde_json::Value::Null, serde_json::Value::Null),
    ];
    t.messages.push(Message::Assistant(Assistant { id: "msg_zztourlive".into(), parts: parts.into(), ..Default::default() }));
    s.running.insert(crate::stories::fixture_ids::TOUR.into());
    s.timeline_fx.expanded.extend(["c-call_live_shell".to_owned(), "tool:call_live_shell".to_owned()]);
}

/// The tour's shell with a command that wraps over several lines, as in Kit's capture of a
/// console whose command and capped output both ran long.
fn long_command(s: &mut App) {
    let Some(t) = s.transcripts.get_mut(crate::stories::fixture_ids::TOUR) else { return };
    let command = "D=/tmp/kiln-shots; perl -e 'alarm 60; exec @ARGV' \"/Applications/Browser.app/Contents/MacOS/Browser\" --headless=new --disable-gpu --no-first-run --user-data-dir=$(mktemp -d) --hide-scrollbars --force-device-scale-factor=1 --window-size=1600,3400 --screenshot=$D/full.png \"file://$D/index.html\" 2>&1 | tail -3; ls -la $D";
    for m in &mut t.messages {
        let Message::Assistant(a) = m else { continue };
        a.parts.update_each(|_, part| {
            if let Part::Tool(t) = part
                && &*t.id == "call_shell_tour"
            {
                let mut input = t.payload.input();
                input["command"] = command.into();
                t.payload = ToolPayload::new(&t.name, input, t.payload.metadata());
                return true;
            }
            false
        });
    }
}

/// The tour's last turn with a shell still running whose output starts with a URL: a link in a
/// tool's output, which opens in the browser.
fn shell_link(s: &mut App) {
    tour(s, Some("c-call_shell_tour"), &[]);
    let Some(t) = s.transcripts.get_mut(crate::stories::fixture_ids::TOUR) else { return };
    let part = Part::tool(
        "call_link_shell",
        "shell",
        ToolStatus::Running,
        vec![],
        ToolPayload::new("shell", serde_json::json!({ "command": "kiln publish --notes" }), serde_json::json!({ "output": "https://kiln.example.com/releases/2026.1.0\npublished kiln 2026.1.0, the notes are at the address above\n" })),
    );
    t.messages.push(Message::Assistant(Assistant { id: "msg_zztourlink".into(), parts: vec![part].into(), ..Default::default() }));
    s.running.insert(crate::stories::fixture_ids::TOUR.into());
    s.timeline_fx.expanded.extend(["c-call_link_shell".to_owned(), "tool:call_link_shell".to_owned()]);
}

/// Headless verification scene for `full_codemode` (`opencode#66509`): an `execute` call with
/// nested calls (one failed), a script file diff in `metadata.files`, and multi-line output.
fn codemode_scene(s: &mut App, full_codemode: bool, separate: bool) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    let session = crate::stories::sid(s);
    let dir = s.session(&session).map(|i| i.directory.clone()).filter(|d| !d.is_empty());
    crate::session::meta::flags::set_fixture(s, dir, "full_codemode", full_codemode);
    s.settings.new_code_mode_timeline = Some(false);
    if separate {
        s.settings.timeline_detail = session_view::detail::PRESETS[0].2;
    }
    let patch = "@@ -1,2 +1,3 @@\n fn main() {\n+    println!(\"flat codemode\");\n }\n";
    let call = Part::tool(
        "call_exec_cm",
        "execute",
        ToolStatus::Completed,
        vec![],
        ToolPayload::new(
            "execute",
            serde_json::json!({ "code": "await tools.read({ path: \"src/main.rs\" });\nreturn \"ok\";" }),
            serde_json::json!({
                "toolCalls": [
                    { "tool": "read", "status": "completed", "input": { "path": "src/main.rs" } },
                    { "tool": "edit", "status": "completed", "input": { "path": "src/main.rs" } }
                ],
                "files": [
                    { "file": "src/main.rs", "status": "modified", "additions": 1, "deletions": 0, "patch": patch }
                ],
                "output": "updated src/main.rs\ndone"
            }),
        ),
    );
    let reply = Assistant {
        id: "msg_zzcodemode".into(),
        completed: Some(1).into(),
        parts: vec![call].into(),
        ..Default::default()
    };
    if let Some(t) = s.transcripts.get_mut(&session)
        && !t.messages.iter().any(|m| m.id() == reply.id)
    {
        t.messages.push(Message::Assistant(reply));
    }
    if !separate {
        s.timeline_fx.expanded.insert("c-call_exec_cm".to_owned());
    }
}

/// Headless verification scene for `opencode#66650`: a `full_codemode` script with `Bun.file`,
/// `grep`, and an ignored `Bun.sleep` step renders its group header as "Explored 1 file, 1 search".
fn codemode_bun_scene(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    let session = crate::stories::sid(s);
    let dir = s.session(&session).map(|i| i.directory.clone()).filter(|d| !d.is_empty());
    crate::session::meta::flags::set_fixture(s, dir, "full_codemode", true);
    let call = Part::tool(
        "call_exec_bun",
        "execute",
        ToolStatus::Completed,
        vec![],
        ToolPayload::new(
            "execute",
            serde_json::json!({ "code": "await Bun.file(\"Cargo.toml\").text();" }),
            serde_json::json!({
                "toolCalls": [
                    { "tool": "Bun", "status": "completed", "input": { "method": "file", "path": "Cargo.toml" } },
                    { "tool": "Bun", "status": "completed", "input": { "method": "sleep" } },
                    { "tool": "grep", "status": "completed", "input": { "pattern": "session-view" } }
                ],
                "output": "done"
            }),
        ),
    );
    let reply = Assistant {
        id: "msg_zzcodemode_bun".into(),
        completed: Some(1).into(),
        parts: vec![call].into(),
        ..Default::default()
    };
    if let Some(t) = s.transcripts.get_mut(&session)
        && !t.messages.iter().any(|m| m.id() == reply.id)
    {
        t.messages.push(Message::Assistant(reply));
    }
}

/// Headless verification scene for collapsed activity summary truncation: a short baseline row,
/// a row with a short main headline plus a long secondary list, and a row with two long edited
/// filenames plus secondary commands.
fn long_summary_scene(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    let session = crate::stories::sid(s);
    let Some(t) = s.transcripts.get_mut(&session) else { return };
    let edit_part = |id: &str, path: &str| {
        Part::tool(id, "edit", ToolStatus::Completed, vec![], ToolPayload::new("edit", serde_json::json!({ "filePath": path }), serde_json::Value::Null))
    };
    let tool_part = |id: &str, name: &str| {
        Part::tool(id, name, ToolStatus::Completed, vec![], ToolPayload::new(name, serde_json::Value::Null, serde_json::Value::Null))
    };
    let mut short_parts: Vec<Part> = (0..3).map(|i| edit_part(&format!("call_ls_a_{i}"), &format!("src/a_{i}.rs"))).collect();
    short_parts.extend((0..2).map(|i| tool_part(&format!("call_ls_ac_{i}"), "shell")));

    let mut overflow_parts: Vec<Part> = (0..5).map(|i| edit_part(&format!("call_ls_b_{i}"), &format!("src/b_{i}.rs"))).collect();
    overflow_parts.extend((0..55).map(|i| tool_part(&format!("call_ls_bc_{i}"), "shell")));
    for (i, name) in ["browser.tabs.open", "browser.wait", "browser.console", "browser.evaluate", "browser.preview", "browser.click"].iter().enumerate() {
        overflow_parts.push(tool_part(&format!("call_ls_bt_{i}"), name));
    }

    let mut long_main_parts = vec![
        edit_part("call_ls_c_0", "crates/session-view/src/very_long_session_timeline_renderer.rs"),
        edit_part("call_ls_c_1", "crates/session-view/src/very_long_activity_summary_header.rs"),
        tool_part("call_ls_cc_0", "shell"),
        tool_part("call_ls_cc_1", "shell"),
    ];
    long_main_parts.push(tool_part("call_ls_cc_2", "browser.tabs.open"));

    t.messages = vec![
        Message::User { id: "msg_ls_u1".into(), text: "Check collapsed summary headers.".into() },
        Message::Assistant(Assistant { id: "msg_ls_a1".into(), completed: Some(1).into(), parts: short_parts.into(), ..Default::default() }),
        Message::Assistant(Assistant { id: "msg_ls_a2".into(), completed: Some(2).into(), parts: vec![Part::Text { text: "Short header baseline above.".into() }].into(), ..Default::default() }),
        Message::User { id: "msg_ls_u2".into(), text: "Run the full browser verification pass.".into() },
        Message::Assistant(Assistant { id: "msg_ls_a3".into(), completed: Some(3).into(), parts: overflow_parts.into(), ..Default::default() }),
        Message::Assistant(Assistant { id: "msg_ls_a4".into(), completed: Some(4).into(), parts: vec![Part::Text { text: "Overflowing secondary tool list above.".into() }].into(), ..Default::default() }),
        Message::User { id: "msg_ls_u3".into(), text: "Update the long filenames too.".into() },
        Message::Assistant(Assistant { id: "msg_ls_a5".into(), completed: Some(5).into(), parts: long_main_parts.into(), ..Default::default() }),
        Message::Assistant(Assistant { id: "msg_ls_a6".into(), completed: Some(6).into(), parts: vec![Part::Text { text: "Long main filenames plus secondary tools above.".into() }].into(), ..Default::default() }),
    ];
}

rune_register::register!(crate::stories::scenes::SCENE_LIST: crate::stories::scenes::Scene = [
    ("tools", |s| tour(s, None, &[])),
    ("tools-list", |s| tour(s, Some("c-call_list_tour"), &["tool:call_list_tour"])),
    ("tools-glob-grep", |s| tour(s, Some("c-call_list_tour"), &["tool:call_glob_tour", "tool:call_grep_tour"])),
    ("tools-read", |s| tour(s, Some("c-call_list_tour"), &[])),
    ("tools-web", |s| tour(s, Some("c-call_webfetch_tour"), &["tool:call_websearch_tour"])),
    ("tools-edit", |s| tour(s, Some("c-call_edit_tour"), &["tool:call_edit_tour/file:scripts/release.sh"])),
    ("tools-write", |s| tour(s, Some("c-call_edit_tour"), &["tool:call_edit_tour/file:ci/toolchain.env"])),
    ("tools-patch", |s| tour(s, Some("c-call_edit_tour"), &["tool:call_edit_tour/file:ci/build.yml", "tool:call_edit_tour/file:docs/toolchain.md"])),
    ("tools-shell", |s| tour(s, Some("c-call_shell_tour"), &["tool:call_shell_tour"])),
    ("tools-execute", |s| tour(s, Some("c-call_shell_tour"), &["tool:call_execute_tour", "tool:call_execute_tour/output"])),
    ("tools-execute-code", |s| execute_sheet_variant(s, 0)),
    ("tools-execute-code-short", |s| execute_sheet_variant(s, 1)),
    ("tools-execute-code-wrapped", |s| execute_sheet_variant(s, 2)),
    ("tools-execute-code-long", |s| execute_sheet_variant(s, 3)),
    ("tools-execute-code-error", |s| execute_sheet_variant(s, 4)),
    ("tools-execute-code-running", |s| execute_sheet_variant(s, 5)),
    ("tools-shell-long", |s| {
        tour(s, Some("c-call_shell_tour"), &["tool:call_shell_tour"]);
        long_command(s);
    }),
    ("tools-error", |s| tour(s, Some("c-call_shellerr_tour"), &["tool:call_shellerr_tour"])),
    ("tools-execute-codemode-off", |s| codemode_scene(s, false, false)),
    ("tools-execute-codemode-on", |s| codemode_scene(s, true, false)),
    ("tools-execute-codemode-standalone", |s| codemode_scene(s, true, true)),
    ("tools-execute-codemode-bun", |s| codemode_bun_scene(s)),
    ("tools-running", tour_running),
    ("tools-shell-link", shell_link),
    ("tools-long-summary", long_summary_scene),
    ("codemode-flattened", codemode_flattened_scene),
    ("codemode-script-cards", codemode_script_cards_scene),
    ("codemode-waiting-shell", codemode_waiting_shell_scene),
    ("codemode-flattened-experiment", codemode_flattened_experiment_scene),
]);

fn codemode_flattened_scene(s: &mut App) {
    use opencode_kit::model::{Assistant, Message, Part, ToolPayload, ToolStatus};
    use serde_json::json;
    let sid = crate::stories::fixture_ids::TOUR;
    tour(s, None, &[]);
    let Some(t) = s.transcripts.get_mut(sid) else { return };
    let flat_exec = Part::tool(
        "call_cm_flat",
        "execute",
        ToolStatus::Error,
        vec![],
        ToolPayload::new(
            "execute",
            json!({ "code": "await search({ namespace: \"figma\" }); await tools.figma.get_frame({ id: \"1:2\" });" }),
            json!({
                "opencode-kit.error": "ReferenceError: frame is not defined",
                "toolCalls": [
                    { "tool": "search", "status": "completed", "input": { "namespace": "figma" } },
                    {
                        "tool": "figma.export_assets",
                        "status": "completed",
                        "input": {
                            "id": "12:34",
                            "configuration_options": "high-dpi",
                            "tags": ["hero", "dark", "v2"],
                            "payload": { "format": "png", "scale": 2, "transparent": true }
                        }
                    },
                    {
                        "tool": "browse.wait_for",
                        "status": "completed",
                        "input": { "tab": 905677, "selector": "form.usertext.cloneable", "timeout": 10000 }
                    },
                    { "tool": "Bun", "status": "completed", "input": { "method": "file", "path": "src/app.ts" } },
                    { "tool": "Bun", "status": "completed", "input": { "method": "file", "path": "src/app.ts" } },
                    { "tool": "Bun", "status": "completed", "input": { "method": "file", "path": "src/app.ts" } },
                    { "tool": "Bun", "status": "completed", "input": { "method": "file", "path": "src/app.ts" } },
                    { "tool": "llm", "status": "completed", "input": { "label": "Summarize frame layout" } }
                ]
            }),
        ),
    );
    let fanout_calls: Vec<_> = (1..=12)
        .map(|i| json!({ "tool": "read", "status": "completed", "input": { "path": format!("src/file_{i}.rs") } }))
        .collect();
    let fanout_exec = Part::tool(
        "call_cm_fanout",
        "execute",
        ToolStatus::Completed,
        vec![],
        ToolPayload::new("execute", json!({ "code": "for (const f of files) await tools.read({ path: f })" }), json!({ "toolCalls": fanout_calls })),
    );
    t.messages = vec![
        Message::User { id: "msg_cm_u1".into(), text: "Inspect Figma frame and scan 12 files.".into() },
        Message::Assistant(Assistant { id: "msg_cm_a1".into(), completed: Some(1).into(), parts: vec![flat_exec].into(), ..Default::default() }),
        Message::Assistant(Assistant { id: "msg_cm_a2".into(), completed: Some(2).into(), parts: vec![Part::Text { text: "Flattened Code Mode calls above.".into() }].into(), ..Default::default() }),
        Message::User { id: "msg_cm_u2".into(), text: "Scan all 12 files in a fan-out loop.".into() },
        Message::Assistant(Assistant { id: "msg_cm_a3".into(), completed: Some(3).into(), parts: vec![fanout_exec].into(), ..Default::default() }),
        Message::Assistant(Assistant { id: "msg_cm_a4".into(), completed: Some(4).into(), parts: vec![Part::Text { text: "Unflattened fan-out Script row above.".into() }].into(), ..Default::default() }),
    ];
    s.timeline_fx.expanded.insert("c-call_cm_flat:call:0".into());
    s.timeline_fx.expanded.insert("tool:call_cm_flat:call:1".into());
    s.timeline_fx.expanded.insert("c-call_cm_fanout".into());
}

/// Headless verification scene for Code Mode timeline parity: expanded MCP params grid with
/// aligned keys/pills/nested JSON, separate rounded script diff cards + consecutive 32 pt
/// bordered counts cards (16 pt gap between every card), and open shell console (10x12 padding).
fn codemode_script_cards_scene(s: &mut App) {
    use opencode_kit::model::{Assistant, Message, Part, ToolPayload, ToolStatus};
    use serde_json::json;
    let sid = crate::stories::fixture_ids::TOUR;
    tour(s, None, &[]);
    let dir = s.session(sid).map(|i| i.directory.clone()).filter(|d| !d.is_empty());
    crate::session::meta::flags::set_fixture(s, dir, "full_codemode", true);
    s.settings.new_code_mode_timeline = Some(false);
    let Some(t) = s.transcripts.get_mut(sid) else { return };
    let patch_a = "--- a/src/config.ts\n+++ b/src/config.ts\n@@ -1,2 +1,3 @@\n export const timeout = 5000;\n+export const retries = 3;\n export const host = \"api\";\n";
    let patch_b = "--- a/src/client.ts\n+++ b/src/client.ts\n@@ -1,2 +1,2 @@\n-export const mode = \"old\";\n+export const mode = \"next\";\n export const ready = true;\n";
    let patch_add = "--- /dev/null\n+++ b/src/helper.ts\n@@ -0,0 +1,2 @@\n+export const version = 2;\n+export const ok = true;\n";
    let exec = Part::tool(
        "call_cm_cards",
        "execute",
        ToolStatus::Completed,
        vec![],
        ToolPayload::new(
            "execute",
            json!({ "code": "await tools.figma.export_assets(...); await updateFiles();" }),
            json!({
                "toolCalls": [
                    {
                        "tool": "figma.export_assets",
                        "status": "completed",
                        "input": {
                            "id": "12:34",
                            "configuration_options": "high-dpi",
                            "tags": ["hero", "dark", "v2"],
                            "payload": { "format": "png", "scale": 2, "transparent": true }
                        }
                    },
                    {
                        "tool": "browse.wait_for",
                        "status": "completed",
                        "input": {
                            "tab": 905677,
                            "selector": "form.usertext.cloneable",
                            "timeout": 10000
                        }
                    },
                    {
                        "tool": "shell",
                        "status": "completed",
                        "input": { "command": "bun test packages/session-ui" }
                    }
                ],
                "opencode-kit.output": "{\"updated\":5,\"ok\":true}",
                "files": [
                    { "file": "src/config.ts", "status": "modified", "additions": 1, "deletions": 0, "patch": patch_a },
                    { "file": "src/client.ts", "status": "modified", "additions": 1, "deletions": 1, "patch": patch_b },
                    { "file": "src/helper.ts", "status": "added", "additions": 2, "deletions": 0, "patch": patch_add },
                    { "file": "assets/banner.png", "status": "added", "additions": 0, "deletions": 0 },
                    { "file": "dist/bundle.min.js", "status": "modified", "additions": 420, "deletions": 18 }
                ]
            }),
        ),
    );
    t.messages = vec![
        Message::User { id: "msg_cmsc_u1".into(), text: "Export assets and update config, client, banner, and bundle.".into() },
        Message::Assistant(Assistant { id: "msg_cmsc_a1".into(), completed: Some(1).into(), parts: vec![exec].into(), ..Default::default() }),
        Message::Assistant(Assistant { id: "msg_cmsc_a2".into(), completed: Some(2).into(), parts: vec![Part::Text { text: "Updated all four files.".into() }].into(), ..Default::default() }),
    ];
    s.timeline_fx.expanded.insert("c-call_cm_cards".into());
}

fn codemode_waiting_shell_scene(s: &mut App) {
    use opencode_kit::model::{Assistant, Message, Part, ToolPayload, ToolStatus};
    use serde_json::json;
    let sid = crate::stories::fixture_ids::TOUR;
    tour(s, None, &[]);
    let Some(t) = s.transcripts.get_mut(sid) else { return };
    let exec = Part::tool(
        "call_cm_wait_shell",
        "execute",
        ToolStatus::Running,
        vec![],
        ToolPayload::new("execute", json!({ "code": "await tools.shell({ command: \"bun test\" })" }), json!({
            "toolCalls": [
                { "tool": "read", "status": "completed", "input": { "path": "src/a.ts" } },
                { "tool": "shell", "status": "running", "input": { "command": "bun test" } }
            ]
        })),
    );
    let trailing_read = Part::tool(
        "call_cm_read_done",
        "read",
        ToolStatus::Completed,
        vec![],
        ToolPayload::new("read", json!({ "path": "src/c.ts" }), json!({})),
    );
    t.messages = vec![
        Message::User { id: "msg_cmws_u1".into(), text: "Run the test suite via Code Mode.".into() },
        Message::Assistant(Assistant { id: "msg_cmws_a1".into(), completed: None.into(), parts: vec![exec, trailing_read].into(), ..Default::default() }),
    ];
    s.running.insert(sid.into());
    s.timeline_fx.expanded.insert("c-call_cm_wait_shell:call:0".into());
}

/// Headless verification scene for `opencode#67515`: `full_codemode = true` + Experimental
/// `New Code Mode timeline` enabled, flattening an `execute` script into native rows (`Read`,
/// `Grep`, MCP `Called`, deduplicated `edit` -> separate file diff card) with hover `</>`
/// `ExecuteDetails` action buttons and 12 pt group spacing.
fn codemode_flattened_experiment_scene(s: &mut App) {
    use opencode_kit::model::{Assistant, Message, Part, ToolPayload, ToolStatus};
    use serde_json::json;
    let sid = crate::stories::fixture_ids::TOUR;
    tour(s, None, &[]);
    let dir = s.session(sid).map(|i| i.directory.clone());
    crate::session::meta::flags::set_fixture(s, dir, "full_codemode", true);
    s.settings.new_code_mode_timeline = Some(true);
    let Some(t) = s.transcripts.get_mut(sid) else { return };
    let exec = Part::tool(
        "call_cm_exp",
        "execute",
        ToolStatus::Completed,
        vec![],
        ToolPayload::new(
            "execute",
            json!({
                "code": "const cfg = await tools.read({ path: \"src/config.ts\" });\nawait tools.grep({ pattern: \"newCodeModeTimeline\" });\nawait tools.edit({ path: \"src/config.ts\", oldString: \"false\", newString: \"true\" });\nawait tools.linear.get_issue({ id: \"ENG-42\" });"
            }),
            json!({
                "output": "ok",
                "toolCalls": [
                    { "tool": "read", "status": "completed", "input": { "path": "src/config.ts" } },
                    { "tool": "grep", "status": "completed", "input": { "pattern": "newCodeModeTimeline" }, "metadata": { "matches": 3 } },
                    { "tool": "edit", "status": "completed", "input": { "path": "src/config.ts" } },
                    { "tool": "linear_get_issue", "status": "completed", "input": { "id": "ENG-42" } }
                ],
                "files": [
                    {
                        "file": "src/config.ts",
                        "status": "modified",
                        "additions": 1,
                        "deletions": 1,
                        "patch": "@@ -1,3 +1,3 @@\n-export const flatten = false\n+export const flatten = true"
                    }
                ]
            }),
        ),
    );
    t.messages = vec![
        Message::User { id: "msg_cmexp_u1".into(), text: "Enable the Code Mode timeline flag and check ENG-42.".into() },
        Message::Assistant(Assistant { id: "msg_cmexp_a1".into(), completed: Some(1).into(), parts: vec![exec].into(), ..Default::default() }),
        Message::Assistant(Assistant { id: "msg_cmexp_a2".into(), completed: Some(2).into(), parts: vec![Part::Text { text: "Updated src/config.ts and fetched ENG-42.".into() }].into(), ..Default::default() }),
    ];
    s.timeline_fx.expanded.insert("c-call_cm_exp:call:0".into());
}
fn execute_sheet_variant(s: &mut App, variant: usize) {
    use serde_json::json;
    let sid = crate::stories::fixture_ids::TOUR;
    let open = format!("execute-details:{sid}:call_execute_tour");
    tour(s, Some("c-call_shell_tour"), &[&open]);
    if variant == 0 {
        return;
    }
    let Some(t) = s.transcripts.get_mut(sid) else { return };
    for m in &mut t.messages {
        let Message::Assistant(a) = m else { continue };
        a.parts.update_each(|_, part| {
            let Part::Tool(t) = part else { return false };
            if &*t.id != "call_execute_tour" {
                return false;
            }
            let (next_status, input, metadata) = match variant {
                1 => (
                    ToolStatus::Completed,
                    json!({ "code": "const res = await fetch(\"https://kiln.example.com/health\");\nreturn res.status;" }),
                    json!({ "output": "200" }),
                ),
                2 => (
                    ToolStatus::Completed,
                    json!({
                        "code": "const r = await tools.shell({ workdir: \"/workspace/kiln\", command: `curl -s -o /dev/null -w \"%{http_code}\\\\n\" https://kiln.example.com/health; curl -s -o /dev/null -w \"%{http_code}\\\\n\" https://kiln.example.com/v1/artifacts/latest` });\nreturn r.output;"
                    }),
                    json!({ "output": "200\n200" }),
                ),
                3 => {
                    let mut code_lines = vec![
                        "const env = await tools.read({ path: \"ci/toolchain.env\" });".to_owned(),
                        "const crates = await tools.read({ path: \"crates\" });".to_owned(),
                        "const targets = [".to_owned(),
                    ];
                    for target in [
                        "aarch64-apple-darwin",
                        "x86_64-apple-darwin",
                        "x86_64-unknown-linux-gnu",
                        "aarch64-unknown-linux-gnu",
                        "x86_64-pc-windows-msvc",
                        "aarch64-pc-windows-msvc",
                        "wasm32-unknown-unknown",
                        "wasm32-wasip2",
                    ] {
                        code_lines.push(format!("  \"{target}\","));
                    }
                    code_lines.extend([
                        "];".to_owned(),
                        "const report = targets.map((triple, idx) => ({".to_owned(),
                        "  triple,".to_owned(),
                        "  tier: idx < 5 ? 1 : 2,".to_owned(),
                        "  cached: true,".to_owned(),
                        "}));".to_owned(),
                        "return { toolchain: \"2026.1\", crates: crates.entries, report };".to_owned(),
                    ]);
                    let out = serde_json::to_string_pretty(&json!({
                        "toolchain": "2026.1",
                        "ok": true,
                        "crates": [
                            "kiln-core", "kiln-graph", "kiln-cache", "kiln-cli", "kiln-plugin-rust",
                            "kiln-plugin-go", "kiln-plugin-swift", "kiln-plugin-node", "kiln-plugin-python", "kiln-plugin-zig"
                        ],
                        "checks": { "arch": "ok", "dialogSize": "ok", "cursorAllow": "ok", "locales": 62 }
                    }))
                    .unwrap_or_default();
                    (ToolStatus::Completed, json!({ "code": code_lines.join("\n") }), json!({ "output": out }))
                }
                4 => (
                    ToolStatus::Error,
                    json!({ "code": "const manifest = JSON.parse(await Bun.file(\"ci/release-manifest.json\").text());\nreturn manifest.artifacts.map((a) => a.sha256);" }),
                    json!({
                        "error": true,
                        "output": "Error: ENOENT: no such file or directory, open 'ci/release-manifest.json'\n    at async <anonymous> (codemode.js:1:29)"
                    }),
                ),
                _ => (
                    ToolStatus::Running,
                    json!({ "code": "const check = await tools.shell({ command: \"./scripts/release.sh --verify-signatures\" });\nreturn { exitCode: check.exitCode, seconds: check.wallTimeSeconds };" }),
                    json!({}),
                ),
            };
            t.status = next_status;
            t.payload = ToolPayload::new(&t.name, input, metadata);
            true
        });
    }
}
