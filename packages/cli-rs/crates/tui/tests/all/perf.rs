//! Performance scenarios: fixed workloads through the real TUI, store and decoders, each printing one `PERF`
//! line of JSON with the allocations, bytes and peak live heap of the measured thread and of every thread, the
//! instructions the measured thread retired, and the wall and process CPU time. They are ignored, so the normal test
//! run skips them; `bun run perf` in `packages/cli-rs` runs each in a process of its own and compares two runs. Mini's
//! scenario is in mini's own tests (`crates/mini/src/perf.rs`), which share `support::probe`.
//!
//! The measured thread is the test's: the TUI's UI thread, or the thread that decodes or runs the store. The fake
//! server answers with bodies serialized before the measure, so it adds little to the counts of every thread.

use crate::support::{self, WAIT};

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use opencode_api::client::Client;
use opencode_api::events::Event;
use opencode_api::generated::{SessionID, V2Event};
use opencode_api::transport::{BoxFuture, Request, Response, Transport};
use opencode_store::{Data, LoadMore, Options as StoreOptions, Payload, Wanted};
use opencode_tui::{Deps, Route, Tui};
use opentui::testing::TestApp;
use serde_json::{Value, json};

use crate::support::probe::{LONG, PARTS, Probe, TURNS, long_messages};

const SHORT: &str = "ses_short";
const TEXT_DELTAS: usize = 20_000;
const TOOL_DELTAS: usize = 2_000;
const TOOL_PROGRESS: usize = 500;
/// Events per store batch while streaming, each batch one frame.
const BATCH: usize = 20;
const SESSIONS: usize = 2_000;
const PROVIDERS: usize = 40;
const MODELS_PER_PROVIDER: usize = 50;
const EVENTS: usize = 20_000;
const HEAVY: &str = "ses_heavy";
/// The heavy session's tool calls besides the big patch and the big shell output.
const HEAVY_TOOLS: usize = 40;
const PATCH_LINES: usize = 5_000;
const SHELL_OUTPUT: usize = 2 << 20;
/// Text deltas streamed into the heavy message, one per frame.
const HEAVY_DELTAS: usize = 200;

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn startup() {
    let server = Server::new().sessions(20);
    let probe = Probe::start();
    let h = mount(server, Route::Home, 120, 40);
    let tui = h.tui.clone();
    let loaded =
        h.app.wait_until(WAIT, || tui.local.ready() && tui.local.catalog_ready() && tui.local.current().is_some());
    settle(&h.app);
    probe.finish("startup", 1);
    assert!(loaded, "the home never loaded:\n{}", h.app.text());
}

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn open_long() {
    let h = mount(Server::new().long(), Route::Home, 120, 40);
    let tui = h.tui.clone();
    assert!(h.app.wait_until(WAIT, || tui.local.ready() && tui.local.current().is_some()));
    settle(&h.app);
    let probe = Probe::start();
    tui.navigate(support::session_route(LONG));
    wait_tail(&h, LONG, TURNS);
    settle(&h.app);
    probe.finish("open_long", 1);
    let screen = h.app.text();
    assert!(screen.contains(&format!("Answer {TURNS}.{}", PARTS - 1)), "the tail never showed:\n{screen}");
}

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn page_back() {
    let h = mount(Server::new().long(), support::session_route(LONG), 120, 40);
    wait_tail(&h, LONG, TURNS);
    settle(&h.app);
    let probe = Probe::start();
    first(&h);
    probe.finish("page_back", 1);
    let screen = h.app.text();
    assert!(screen.contains("Question 1 "), "the head never showed:\n{screen}");
}

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn stream() {
    let h = mount(Server::new().short(), support::session_route(SHORT), 120, 40);
    let tui = h.tui.clone();
    wait_tail(&h, SHORT, 20);
    settle(&h.app);
    let events = streamed();
    let count = events.len() as u64;
    let batches: Vec<Vec<String>> = events.chunks(BATCH).map(<[_]>::to_vec).collect();
    let wanted = tui.data.remote().wanted();
    let probe = Probe::start();
    connected(
        batches,
        |batch| read(batch, &wanted),
        |mut batch| {
            tui.data.apply_payloads(&mut batch);
            h.app.wait_until(WAIT, || tui.synced());
            frame(&h.app);
        },
    );
    settle(&h.app);
    probe.finish("stream", count);
    let screen = h.app.text();
    assert!(screen.contains("done streaming"), "the reply never finished:\n{screen}");
}

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn scroll() {
    let h = mount(Server::new().long(), support::session_route(LONG), 120, 40);
    wait_tail(&h, LONG, TURNS);
    first(&h);
    let probe = Probe::start();
    let mut steps = 0;
    for command in std::iter::repeat_n("session.page.down", 200)
        .chain(std::iter::repeat_n("session.message.previous", 100))
        .chain(std::iter::repeat_n("session.half.page.up", 100))
        .chain(["session.last", "session.first", "session.last"])
    {
        h.dispatch(command);
        frame(&h.app);
        steps += 1;
    }
    settle(&h.app);
    probe.finish("scroll", steps);
}

/// A reader going through a whole long session: Home, Page Down until the view stops moving, then Page Up back to the
/// head. Memory should stay bounded by the rows near the view, not grow with every page passed. Most of what a mounted
/// row holds is OpenTUI's native memory, which the counting allocator does not see, so the line also carries the
/// process's malloc peak and what malloc still holds at the end, over the start (`malloc_peak`, `malloc_kept`).
#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn scroll_all() {
    let h = mount(Server::new().long(), support::session_route(LONG), 120, 40);
    wait_tail(&h, LONG, TURNS);
    settle(&h.app);
    let malloc = Malloc::start();
    let probe = Probe::start();
    first(&h);
    malloc.sample();
    let mut steps = 0;
    for command in ["session.page.down", "session.page.up"] {
        let mut screen = h.app.text();
        let mut still = 0;
        while still < 2 {
            assert!(steps < 20_000, "{command} never reached an end:\n{screen}");
            h.dispatch(command);
            settle(&h.app);
            malloc.sample();
            steps += 1;
            let now = h.app.text();
            still = if now == screen { still + 1 } else { 0 };
            screen = now;
        }
    }
    settle(&h.app);
    let malloc = malloc.finish();
    probe.finish_with("scroll_all", steps, malloc);
    let screen = h.app.text();
    assert!(screen.contains("Question 1 "), "the head never showed again:\n{screen}");
}

/// The jumps of a reader in a long session: Home (which loads every older page), End, Home and End again, then ten
/// steps back by user message from the bottom. A step that finds no target among the mounted rows mounts the next
/// chunk; it used to mount every row.
#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn jump_home_end() {
    let h = mount(Server::new().long(), support::session_route(LONG), 120, 40);
    wait_tail(&h, LONG, TURNS);
    settle(&h.app);
    let probe = Probe::start();
    first(&h);
    for command in ["session.last", "session.first", "session.last"] {
        h.dispatch(command);
        settle(&h.app);
    }
    for _ in 0..10 {
        h.dispatch("session.message.user.previous");
        settle(&h.app);
    }
    probe.finish("jump_home_end", 14);
    let screen = h.app.text();
    // The first step from the bottom lands on the last question, so ten end nine before it.
    let question = format!("Question {} ", TURNS - 9);
    assert!(screen.contains(&question), "the walk did not land on {question}:\n{screen}");
}

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn resize() {
    let h = mount(Server::new().long(), support::session_route(LONG), 120, 40);
    wait_tail(&h, LONG, TURNS);
    first(&h);
    h.dispatch("session.last");
    settle(&h.app);
    let probe = Probe::start();
    let sizes = [(100, 40), (80, 30), (60, 24), (140, 50), (90, 40), (120, 40)];
    for _ in 0..5 {
        for (width, height) in sizes {
            h.app.resize(width, height);
            h.app.advance(Duration::from_millis(1));
            frame(&h.app);
        }
    }
    settle(&h.app);
    probe.finish("resize", 5 * sizes.len() as u64);
}

/// Find-in-session over a long session with unmounted rows: opens Find, types a query character by
/// character, steps 20 matches forwards and 5 backwards across the bounded window, and closes Find.
#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn find_long() {
    let info = opencode_local::cli_config::Info {
        experimental: Some([("session-find".to_owned(), true)].into_iter().collect()),
        ..support::still()
    };
    let deps = Deps {
        config: support::config(info),
        route: support::session_route(LONG),
        ..support::deps(Arc::new(Server::new().long()))
    };
    let h = support::mount(120, 40, deps);
    h.app.set_verify(false);
    wait_tail(&h, LONG, TURNS);
    first(&h);
    h.dispatch("session.last");
    settle(&h.app);
    let probe = Probe::start();
    h.dispatch("session.find");
    frame(&h.app);
    let query = "Answer";
    for ch in query.chars() {
        h.app.type_text(&ch.to_string());
        frame(&h.app);
    }
    settle(&h.app);
    for _ in 0..20 {
        h.app.press("enter");
        frame(&h.app);
    }
    for _ in 0..5 {
        h.app.press("up");
        frame(&h.app);
    }
    h.app.press("escape");
    settle(&h.app);
    let units = 1 + query.len() as u64 + 25 + 1;
    probe.finish("find_long", units);
    assert!(!h.app.text().contains("Find in session..."));
}

/// Worst-case Find-in-session over a long session with `TURNS` (200) third-party plugin-claimed fences
/// and a one-letter query (`"a"`) that matches every fence, mounting all off-window parts for real
/// while the query is active and releasing them with `fence-gone` when Find closes.
#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn find_plugin_fences() {
    use std::collections::HashSet;
    use std::sync::Mutex;

    use opencode_plugin_abi::{Fenced, Plugin, Setup, Span as AbiSpan};

    static LIVE: std::sync::OnceLock<Mutex<HashSet<u64>>> = std::sync::OnceLock::new();
    let live = LIVE.get_or_init(|| Mutex::new(HashSet::new()));
    live.lock().unwrap().clear();

    fn setup(setup: &mut Setup) -> Result<(), String> {
        let live = LIVE.get().unwrap();
        setup.on_fence_gone(move |key| {
            live.lock().unwrap().remove(&key);
        });
        setup.code_block("customfence", move |_, fence| {
            live.lock().unwrap().insert(fence.key);
            Fenced::Lines {
                lines: vec![
                    vec![AbiSpan::new("╭──────────────╮")],
                    vec![AbiSpan::new("│ custom block │")],
                    vec![AbiSpan::new("╰──────────────╯")],
                ],
                fg: None,
                drag: false,
            }
        });
        Ok(())
    }

    let info = opencode_local::cli_config::Info {
        experimental: Some([("session-find".to_owned(), true)].into_iter().collect()),
        ..support::still()
    };
    let deps = Deps {
        config: support::config(info),
        route: support::session_route(LONG),
        builtins: vec![
            opencode_mermaid::plugin().into(),
            opencode_latex::plugin().into(),
            Plugin { id: "perf.customfence", setup }.into(),
        ],
        ..support::deps(Arc::new(Server::new().plugin_fences()))
    };
    let h = support::mount(120, 40, deps);
    h.app.set_verify(false);
    wait_tail(&h, LONG, TURNS);
    first(&h);
    h.dispatch("session.last");
    settle(&h.app);
    let live_before = live.lock().unwrap().len();
    assert!(live_before < TURNS, "expected most plugin fences off-window before Find (live={live_before})");

    let malloc = Malloc::start();
    let probe = Probe::start();
    h.dispatch("session.find");
    frame(&h.app);
    h.app.type_text("a");
    frame(&h.app);
    settle(&h.app);
    malloc.sample();
    let live_peak = live.lock().unwrap().len();
    assert_eq!(live_peak, TURNS, "expected all {TURNS} matching plugin fences mounted while query is active");
    h.app.press("escape");
    settle(&h.app);
    let live_after = live.lock().unwrap().len();
    assert_eq!(live_after, live_before, "expected all extra plugin fences released on close");
    let malloc = malloc.finish();
    probe.finish_with("find_plugin_fences", 3, malloc);
    assert!(!h.app.text().contains("Find ·"));
}

/// Opens a session whose last message holds [`HEAVY_TOOLS`] tool calls, a 2 MiB shell output and a 5,000-line patch,
/// at 200 columns, where patches show split, with each call on a row of its own. `malloc_kept` is what the open session
/// holds with its rows mounted.
#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn tool_rows() {
    let h = mount_tools(Server::new().heavy(), Route::Home);
    let tui = h.tui.clone();
    assert!(h.app.wait_until(WAIT, || tui.local.ready() && tui.local.current().is_some()));
    settle(&h.app);
    let malloc = Malloc::start();
    let probe = Probe::start();
    tui.navigate(support::session_route(HEAVY));
    wait_tail(&h, HEAVY, 1);
    malloc.sample();
    settle(&h.app);
    let malloc = malloc.finish();
    probe.finish_with("tool_rows", 1, malloc);
    let screen = h.app.text();
    assert!(screen.contains("let value_"), "the patch never showed:\n{screen}");
}

/// Streams [`HEAVY_DELTAS`] text deltas, one per frame, into the message of [`tool_rows`], whose tool rows each delta
/// updates.
#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn tool_stream() {
    let h = mount_tools(Server::new().heavy(), support::session_route(HEAVY));
    let tui = h.tui.clone();
    wait_tail(&h, HEAVY, 1);
    settle(&h.app);
    let mut seq = 0;
    let mut event = |kind: &str, mut data: Value| {
        seq += 1;
        data["sessionID"] = json!(HEAVY);
        data["assistantMessageID"] = json!("msg_0001b");
        json!({
            "id": format!("evt_{seq}"), "created": 10_000 + seq, "type": kind,
            "durable": { "aggregateID": HEAVY, "seq": seq, "version": 1 },
            "data": data,
        })
        .to_string()
    };
    let events: Vec<Vec<String>> = std::iter::once(event("session.text.started", json!({ "ordinal": 0 })))
        .chain(
            (0..HEAVY_DELTAS)
                .map(|index| event("session.text.delta", json!({ "ordinal": 0, "delta": format!("word{index} ") }))),
        )
        .map(|event| vec![event])
        .collect();
    let wanted = tui.data.remote().wanted();
    let malloc = Malloc::start();
    let probe = Probe::start();
    connected(
        events,
        |batch| read(batch, &wanted),
        |mut batch| {
            tui.data.apply_payloads(&mut batch);
            h.app.wait_until(WAIT, || tui.synced());
            frame(&h.app);
            malloc.sample();
        },
    );
    settle(&h.app);
    let malloc = malloc.finish();
    probe.finish_with("tool_stream", HEAVY_DELTAS as u64, malloc);
    let screen = h.app.text();
    assert!(screen.contains(&format!("word{}", HEAVY_DELTAS - 1)), "the text never streamed:\n{screen}");
}

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn session_list() {
    let server = Server::new().sessions(SESSIONS);
    let searches = server.searches.clone();
    let h = mount(server, Route::Home, 120, 40);
    let tui = h.tui.clone();
    assert!(h.app.wait_until(WAIT, || tui.local.ready() && tui.local.current().is_some()));
    settle(&h.app);
    let probe = Probe::start();
    h.app.press("ctrl+x");
    h.app.press("l");
    h.app.wait_until(Duration::from_secs(2), || h.app.needs_frame());
    settle(&h.app);
    let query = "1999";
    for character in query.chars() {
        let before = searches.load(Ordering::SeqCst);
        h.app.type_text(&character.to_string());
        frame(&h.app);
        h.app.advance(Duration::from_millis(200));
        h.app.wait_until(WAIT, || searches.load(Ordering::SeqCst) > before);
        h.app.wait_until(Duration::from_secs(2), || h.app.needs_frame());
        settle(&h.app);
    }
    probe.finish("session_list", query.len() as u64);
    let screen = h.app.text();
    assert!(screen.contains("Task 1999"), "the search never showed:\n{screen}");
}

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn model_picker() {
    let h = mount(Server::new().models(), Route::Home, 120, 40);
    let tui = h.tui.clone();
    let local = tui.local.clone();
    let loaded = h.app.wait_until(WAIT, || {
        local.ready() && local.catalog_ready() && local.connected() && local.models(|models| models.len() > 1000)
    });
    assert!(loaded, "the catalog never loaded:\n{}", h.app.text());
    settle(&h.app);
    let probe = Probe::start();
    opencode_tui::dialogs::model::show(&local, None);
    settle(&h.app);
    let query = "model 4 7";
    for character in query.chars() {
        h.app.type_text(&character.to_string());
        frame(&h.app);
    }
    for _ in query.chars() {
        h.app.press("backspace");
        frame(&h.app);
    }
    settle(&h.app);
    probe.finish("model_picker", 2 * query.len() as u64);
    assert!(h.app.text().contains("Search models"), "the picker is not open:\n{}", h.app.text());
}

/// The model picker over 10,000 models in a 200x60 terminal: open it, step a page and a half down, type a query and
/// erase it. A mounted row is mostly OpenTUI's native memory, so the line carries the malloc peak too.
#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn model_picker_large() {
    let h = mount(Server::new().providers(200), Route::Home, 200, 60);
    let local = h.tui.local.clone();
    let loaded = h.app.wait_until(WAIT, || {
        local.ready() && local.catalog_ready() && local.connected() && local.models(|models| models.len() >= 10_000)
    });
    assert!(loaded, "the catalog never loaded:\n{}", h.app.text());
    settle(&h.app);
    let malloc = Malloc::start();
    let probe = Probe::start();
    opencode_tui::dialogs::model::show(&local, None);
    settle(&h.app);
    malloc.sample();
    let mut keys = 0;
    let mut key = |press: &dyn Fn()| {
        press();
        frame(&h.app);
        malloc.sample();
        keys += 1;
    };
    for _ in 0..36 {
        key(&|| h.app.press("down"));
    }
    let query = "model 4 7";
    for character in query.chars() {
        key(&|| h.app.type_text(&character.to_string()));
    }
    for _ in query.chars() {
        key(&|| h.app.press("backspace"));
    }
    settle(&h.app);
    let malloc = malloc.finish();
    probe.finish_with("model_picker_large", keys, malloc);
    assert!(h.app.text().contains("Search models"), "the picker is not open:\n{}", h.app.text());
}

/// The model picker opened and closed ten times over 5,000 models. Each close should free the picker's rows, most of
/// them OpenTUI's native memory, so what malloc still holds at the end (`malloc_kept`) should not grow with the count.
#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn model_picker_cycle() {
    let h = mount(Server::new().providers(100), Route::Home, 120, 40);
    let local = h.tui.local.clone();
    let loaded = h.app.wait_until(WAIT, || {
        local.ready() && local.catalog_ready() && local.connected() && local.models(|models| models.len() >= 5_000)
    });
    assert!(loaded, "the catalog never loaded:\n{}", h.app.text());
    settle(&h.app);
    let malloc = Malloc::start();
    let probe = Probe::start();
    for _ in 0..10 {
        opencode_tui::dialogs::model::show(&local, None);
        settle(&h.app);
        malloc.sample();
        assert!(h.app.text().contains("Search models"), "the picker is not open:\n{}", h.app.text());
        h.tui.dialogs.clear();
        settle(&h.app);
        malloc.sample();
    }
    let malloc = malloc.finish();
    probe.finish_with("model_picker_cycle", 10, malloc);
}

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn store_open() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build_local(Default::default()).unwrap();
    let server = Arc::new(Server::new().long());
    let client = Client::with_transport("http://opencode.local", server).unwrap();
    let id = SessionID(LONG.into());
    let probe = Probe::start();
    let options = StoreOptions { directory: support::DIRECTORY.into(), ..StoreOptions::default() };
    let data = runtime.block_on(async { Data::local(client, options) });
    runtime.block_on(async {
        data.message_sync(&id).await.unwrap();
        while data.read(|state| state.has_more_messages(&id)) {
            data.message_load_more(&id, LoadMore::default()).await.unwrap();
        }
    });
    probe.finish("store_open", 2 * TURNS as u64);
    assert_eq!(data.read(|state| state.messages(&id).len()), 2 * TURNS);
}

/// Reads the newest page again over a session loaded to its start, as every reconnect does for each open tab.
#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn store_reread() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build_local(Default::default()).unwrap();
    let client = Client::with_transport("http://opencode.local", Arc::new(Server::new().long())).unwrap();
    let id = SessionID(LONG.into());
    let options = StoreOptions { directory: support::DIRECTORY.into(), ..StoreOptions::default() };
    let data = runtime.block_on(async { Data::local(client, options) });
    runtime.block_on(async {
        data.message_sync(&id).await.unwrap();
        data.message_load_more(&id, LoadMore { all: true, cancel: None, keep: None }).await.unwrap();
    });
    let probe = Probe::start();
    data.message_invalidate(&id);
    runtime.block_on(async { data.message_sync(&id).await.unwrap() });
    probe.finish("store_reread", 1);
    assert_eq!(data.read(|state| state.messages(&id).len()), 2 * TURNS);
}

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn store_stream() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build_local(Default::default()).unwrap();
    let client = Client::with_transport("http://opencode.local", Arc::new(Server::new().short())).unwrap();
    let id = SessionID(SHORT.into());
    let options = StoreOptions { directory: support::DIRECTORY.into(), ..StoreOptions::default() };
    let data = runtime.block_on(async { Data::local(client, options) });
    runtime.block_on(async { data.message_sync(&id).await.unwrap() });
    let deltas = data.listen_deltas();
    let events = streamed();
    let count = events.len() as u64;
    let batches: Vec<Vec<String>> = events.chunks(BATCH).map(<[_]>::to_vec).collect();
    let wanted = data.remote().wanted();
    let probe = Probe::start();
    connected(
        batches,
        |batch| read(batch, &wanted),
        |mut batch| {
            data.apply_payloads(&mut batch);
            deltas.take(|_| ());
        },
    );
    probe.finish("store_stream", count);
    let text = data.read(|state| format!("{:?}", state.messages(&id).last()));
    assert!(text.contains("done streaming"), "{text}");
}

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn decode_events() {
    use futures_util::StreamExt;
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let body = sse_body();
    let chunks: Vec<Result<Bytes, String>> =
        body.chunks(16 * 1024).map(|chunk| Ok(Bytes::copy_from_slice(chunk))).collect();
    let probe = Probe::start();
    let decoded = runtime.block_on(async {
        let stream = opencode_api::sse::events::<V2Event, _, _>(futures_util::stream::iter(chunks), || {});
        stream.fold(0u64, |count, event| async move { count + u64::from(event.is_ok()) }).await
    });
    probe.finish("decode_events", decoded);
    assert_eq!(decoded, EVENTS as u64);
}

#[test]
#[ignore = "performance scenario; run with `bun run perf`"]
fn decode_responses() {
    use opencode_api::generated::{MessageListInput, MessageListInputOrder, SessionListInput};
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let server = Arc::new(Server::new().long().sessions(SESSIONS).models());
    let client = Client::with_transport("http://opencode.local", server).unwrap();
    let probe = Probe::start();
    let decoded = runtime.block_on(async {
        let input = MessageListInput {
            session_id: SessionID(LONG.into()),
            limit: Some(2 * TURNS as i64),
            order: Some(MessageListInputOrder::Desc),
            ..Default::default()
        };
        let messages = client.message_list(&input).await.unwrap().data.len();
        let sessions = client
            .session_list(&SessionListInput { limit: Some(SESSIONS as i64), ..Default::default() })
            .await
            .unwrap()
            .data
            .len();
        let models = client.model_list(&Default::default()).await.unwrap().data.len();
        messages + sessions + models
    });
    probe.finish("decode_responses", decoded as u64);
    assert_eq!(decoded, 2 * TURNS + SESSIONS + PROVIDERS * MODELS_PER_PROVIDER);
}

/// The config carries an `experimental` key, as users' configs do, so a per-frame copy of the config shows in the counts.
fn mount(server: Server, route: Route, width: u16, height: u16) -> support::Harness {
    mount_with(server, route, width, height, None)
}

/// [`mount`] with tool calls on rows of their own, as they show with `session.verbosity` medium or in an opened group.
fn mount_tools(server: Server, route: Route) -> support::Harness {
    use opencode_local::cli_config::{Session, Verbosity};
    mount_with(server, route, 200, 60, Some(Session { verbosity: Some(Verbosity::Medium), ..Session::default() }))
}

fn mount_with(
    server: Server,
    route: Route,
    width: u16,
    height: u16,
    session: Option<opencode_local::cli_config::Session>,
) -> support::Harness {
    let info = opencode_local::cli_config::Info {
        experimental: Some([("perf-probe".to_owned(), true)].into_iter().collect()),
        session,
        ..support::still()
    };
    let deps = Deps { config: support::config(info), route, ..support::deps(Arc::new(server)) };
    let harness = support::mount(width, height, deps);
    harness.app.set_verify(false);
    harness
}

/// Paints a frame, as the app's loop does when something changed.
fn frame(app: &TestApp) {
    if app.needs_frame() {
        app.present().unwrap();
    }
}

/// Paints until nothing changes, for work that lands over a few frames (layout callbacks).
fn settle(app: &TestApp) {
    for _ in 0..20 {
        app.advance(Duration::from_millis(1));
        if !app.needs_frame() {
            return;
        }
        app.present().unwrap();
    }
}

/// Waits until the newest page of `session`, whose last turn is `turns`, is in the store and synced to the view.
fn wait_tail(h: &support::Harness, session: &str, turns: usize) {
    let tui: &Rc<Tui> = &h.tui;
    let id = SessionID(session.into());
    let last = format!("msg_{turns:04}b");
    let loaded = h.app.wait_until(WAIT, || {
        tui.synced() && tui.data.read(|state| state.messages(&id).iter().any(|message| message.id() == last))
    });
    assert!(loaded, "the tail never loaded:\n{}", h.app.text());
}

/// Jumps to the first message, which loads every older page, and paints until it shows.
fn first(h: &support::Harness) {
    let tui: &Rc<Tui> = &h.tui;
    let id = SessionID(LONG.into());
    h.dispatch("session.first");
    let loaded = h.app.wait_until(WAIT, || {
        tui.synced() && tui.data.read(|state| state.messages(&id).len() == 2 * TURNS && !state.messages_loading(&id))
    });
    assert!(loaded, "the history never loaded:\n{}", h.app.text());
    settle(&h.app);
}

/// The bytes malloc has handed out and not taken back, for every thread and for OpenTUI's native side as well as
/// Rust, sampled where a scenario asks: its peak and its change over the start.
struct Malloc {
    start: Option<u64>,
    peak: std::cell::Cell<u64>,
}

impl Malloc {
    fn start() -> Self {
        let start = malloc_in_use();
        Self { start, peak: std::cell::Cell::new(start.unwrap_or(0)) }
    }

    fn sample(&self) {
        if let Some(now) = malloc_in_use() {
            self.peak.set(self.peak.get().max(now));
        }
    }

    /// The fields for the `PERF` line; null where the allocator cannot tell.
    fn finish(self) -> Value {
        self.sample();
        let end = malloc_in_use();
        json!({
            "malloc_peak": self.start.map(|start| self.peak.get() - start),
            "malloc_kept": self.start.zip(end).map(|(start, end)| end as i64 - start as i64),
        })
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
fn malloc_in_use() -> Option<u64> {
    // SAFETY: `mallinfo2` only reads the allocator's counters.
    let info = unsafe { libc::mallinfo2() };
    Some((info.uordblks + info.hblkhd) as u64)
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn malloc_in_use() -> Option<u64> {
    None
}

/// A fake server whose answers are serialized up front, so serving one costs a copy.
#[derive(Default)]
struct Server {
    routes: HashMap<&'static str, Bytes>,
    /// Each session's messages, oldest first, each serialized.
    messages: HashMap<String, Vec<String>>,
    sessions: Vec<(String, String)>,
    searches: Arc<AtomicUsize>,
}

impl Server {
    fn new() -> Self {
        let directory = support::DIRECTORY;
        let model = json!({
            "id": "model-0-0", "modelID": "model-0-0", "providerID": "provider-0", "name": "Model 0 0",
            "status": "active", "enabled": true,
            "capabilities": { "input": ["text"], "output": ["text"], "tools": true },
            "cost": [{ "input": 3, "output": 15, "cache": { "read": 0, "write": 0 } }],
            "limit": { "context": 200000, "output": 32000 }, "time": { "released": 0 }, "variants": [],
        });
        let agent = json!({
            "id": "build", "name": "build", "description": "The default agent", "mode": "primary", "hidden": false,
            "permissions": [], "request": { "settings": {}, "headers": {}, "body": {} },
            "model": { "providerID": "provider-0", "id": "model-0-0" },
        });
        let integration = json!([{
            "id": "opencode", "name": "OpenCode Console",
            "methods": [{ "id": "device", "type": "oauth", "label": "Sign in with OpenCode" }],
            "connections": [{ "type": "credential", "id": "cred_1", "label": "Acme", "method": "oauth" }],
        }]);
        let mut server = Self::default();
        for (path, body) in [
            ("/api/location", support::location(directory)),
            ("/api/agent", support::list(directory, json!([agent]))),
            ("/api/model", support::list(directory, json!([model]))),
            ("/api/provider", support::list(directory, json!([provider(0)]))),
            ("/api/integration", support::list(directory, integration)),
            ("/api/config", json!([])),
            ("/api/experimental/migration/v1", json!({ "status": "completed" })),
            ("/api/session", json!({ "data": [], "cursor": {} })),
        ] {
            server.routes.insert(path, Bytes::from(body.to_string()));
        }
        server
    }

    /// `count` sessions, the newest first; session `n` is titled `Task n`.
    fn sessions(mut self, count: usize) -> Self {
        self.sessions = (0..count)
            .rev()
            .map(|index| {
                let mut session = support::session(&format!("ses_{index:05}"), &format!("Task {index}"));
                session["time"]["updated"] = json!(1_700_000_000_000_u64 + index as u64 * 60_000);
                session["agent"] = json!("build");
                (format!("task {index}"), session.to_string())
            })
            .collect();
        self
    }

    /// [`PROVIDERS`] providers of [`MODELS_PER_PROVIDER`] models each.
    fn models(self) -> Self {
        self.providers(PROVIDERS)
    }

    /// `count` providers of [`MODELS_PER_PROVIDER`] models each.
    fn providers(mut self, count: usize) -> Self {
        let directory = support::DIRECTORY;
        let providers: Vec<Value> = (0..count).map(provider).collect();
        let models: Vec<Value> = (0..count)
            .flat_map(|provider| {
                (0..MODELS_PER_PROVIDER).map(move |model| {
                    json!({
                        "id": format!("model-{provider}-{model}"), "modelID": format!("model-{provider}-{model}"),
                        "providerID": format!("provider-{provider}"), "name": format!("Model {provider} {model}"),
                        "status": "active", "enabled": true,
                        "capabilities": { "input": ["text", "image"], "output": ["text"], "tools": true },
                        "cost": [{ "input": 3, "output": 15, "cache": { "read": 0, "write": 0 } }],
                        "limit": { "context": 200000, "output": 32000 }, "time": { "released": 0 },
                        "variants": [{ "id": "low" }, { "id": "high" }],
                    })
                })
            })
            .collect();
        self.routes.insert("/api/provider", Bytes::from(support::list(directory, json!(providers)).to_string()));
        self.routes.insert("/api/model", Bytes::from(support::list(directory, json!(models)).to_string()));
        self
    }

    fn long(mut self) -> Self {
        let messages = long_messages(TURNS, PARTS).iter().map(Value::to_string).collect();
        self.messages.insert(LONG.into(), messages);
        self
    }

    fn short(mut self) -> Self {
        let messages = long_messages(20, 4).iter().map(Value::to_string).collect();
        self.messages.insert(SHORT.into(), messages);
        self
    }

    /// [`HEAVY`]: a question, then a reply still running, with [`HEAVY_TOOLS`] small and middling tool calls, a shell
    /// call that printed [`SHELL_OUTPUT`] bytes, and last a patch of [`PATCH_LINES`] lines of Rust.
    fn heavy(mut self) -> Self {
        let tool = |index: usize, name: &str, input: Value, metadata: Value, output: String| {
            json!({
                "type": "tool", "id": format!("call_{index}"), "name": name,
                "state": {
                    "status": "completed", "input": input, "metadata": metadata,
                    "content": [{ "type": "text", "text": output }],
                },
                "time": { "created": 200_000, "ran": 200_000, "completed": 200_500 },
            })
        };
        let lines = |count: usize, width: usize| {
            (0..count).map(|line| format!("{line:>6} {}\n", "x".repeat(width))).collect::<String>()
        };
        let mut content: Vec<Value> = (0..HEAVY_TOOLS)
            .map(|index| match index % 4 {
                0 => tool(
                    index,
                    "read",
                    json!({ "filePath": format!("/project/src/m{index}.rs") }),
                    json!({}),
                    lines(400, 40),
                ),
                1 => tool(
                    index,
                    "grep",
                    json!({ "pattern": "fn ", "path": "/project" }),
                    json!({ "matches": 3 }),
                    lines(200, 60),
                ),
                2 => tool(
                    index,
                    "bash",
                    json!({ "command": format!("cargo test -p m{index}"), "description": "Run the tests" }),
                    json!({}),
                    lines(500, 40),
                ),
                _ => tool(index, "lsp", json!({ "operation": "hover", "line": index }), json!({}), lines(1_000, 40)),
            })
            .collect();
        content.push(tool(
            HEAVY_TOOLS,
            "bash",
            json!({ "command": "cat build.log", "description": "Show the build log" }),
            json!({}),
            lines(SHELL_OUTPUT / 48, 40),
        ));
        let mut patch =
            format!("--- a/src/big.rs\n+++ b/src/big.rs\n@@ -1,{0} +1,{0} @@\n", PATCH_LINES - PATCH_LINES / 5);
        for line in 0..PATCH_LINES {
            let sign = match line % 5 {
                3 => '-',
                4 => '+',
                _ => ' ',
            };
            patch.push_str(&format!("{sign}    let value_{line} = compute({line}, \"text {line}\");\n"));
        }
        let file = json!({
            "file": "src/big.rs", "type": "update", "patch": patch,
            "additions": PATCH_LINES / 5, "deletions": PATCH_LINES / 5,
        });
        content.push(tool(
            HEAVY_TOOLS + 1,
            "apply_patch",
            json!({ "patchText": "*** Begin Patch\n*** Update File: src/big.rs\n*** End Patch" }),
            json!({ "files": [file] }),
            "Success. Updated the following files:\nM src/big.rs".into(),
        ));
        let messages = vec![
            json!({ "id": "msg_0001a", "type": "user", "text": "Question heavy", "time": { "created": 100_000 } })
                .to_string(),
            json!({
                "id": "msg_0001b", "type": "assistant", "agent": "build",
                "model": { "providerID": "provider-0", "id": "model-0-0" },
                "time": { "created": 101_000 },
                "tokens": { "input": 10, "output": 10, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
                "content": content,
            })
            .to_string(),
        ];
        self.messages.insert(HEAVY.into(), messages);
        self
    }

    fn plugin_fences(mut self) -> Self {
        let mut messages = Vec::with_capacity(2 * TURNS);
        for turn in 1..=TURNS {
            let created = turn as u64 * 100_000;
            messages.push(
                json!({
                    "id": format!("msg_{turn:04}a"),
                    "type": "user",
                    "text": format!("Question {turn} prompt"),
                    "time": { "created": created },
                })
                .to_string(),
            );
            let body = format!("Reply {turn}\n\n```customfence\nblock {turn} alpha payload\n```");
            messages.push(
                json!({
                    "id": format!("msg_{turn:04}b"),
                    "type": "assistant",
                    "agent": "build",
                    "model": { "providerID": "provider-0", "id": "model-0-0" },
                    "time": { "created": created + 1000, "completed": created + 3000 },
                    "finish": "stop",
                    "tokens": { "input": 10, "output": 10, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
                    "content": [{ "type": "text", "text": body }],
                })
                .to_string(),
            );
        }
        self.messages.insert(LONG.into(), messages);
        self
    }

    fn answer(&self, request: &Request) -> (u16, Bytes) {
        let path = request.url.path();
        let query: HashMap<String, String> = request.url.query_pairs().into_owned().collect();
        if let Some(body) = self.routes.get(path).filter(|_| path != "/api/session" || self.sessions.is_empty()) {
            return (200, body.clone());
        }
        if path == "/api/session" {
            return (200, self.session_page(&query));
        }
        let parts: Vec<&str> = path.trim_start_matches("/api/session/").split('/').collect();
        match parts.as_slice() {
            [id] => match self.session(id) {
                Some(session) => (200, Bytes::from(format!("{{\"data\":{session}}}"))),
                None => (404, Bytes::from_static(b"{}")),
            },
            [id, "message"] => match self.messages.get(*id) {
                Some(messages) => (200, message_page(messages, &query)),
                None => (200, Bytes::from_static(b"{\"data\":[],\"cursor\":{}}")),
            },
            [_, "inbox"] => (200, Bytes::from_static(b"{\"data\":[]}")),
            _ if ["/api/command", "/api/skill", "/api/reference", "/api/form", "/api/permission/request"]
                .contains(&path) =>
            {
                (200, Bytes::from(support::list(support::DIRECTORY, json!([])).to_string()))
            }
            _ => (404, Bytes::from_static(b"{}")),
        }
    }

    fn session(&self, id: &str) -> Option<String> {
        if self.messages.contains_key(id) {
            let mut session = support::session(id, "A long session");
            session["agent"] = json!("build");
            session["model"] = json!({ "providerID": "provider-0", "id": "model-0-0" });
            return Some(session.to_string());
        }
        self.sessions
            .iter()
            .find(|(_, session)| session.contains(&format!("\"{id}\"")))
            .map(|(_, session)| session.clone())
    }

    fn session_page(&self, query: &HashMap<String, String>) -> Bytes {
        let limit = query.get("limit").and_then(|limit| limit.parse().ok()).unwrap_or(usize::MAX);
        let search = query.get("search").map(|search| search.to_lowercase());
        if search.is_some() {
            self.searches.fetch_add(1, Ordering::SeqCst);
        }
        let page: Vec<&str> = self
            .sessions
            .iter()
            .filter(|(title, _)| search.as_ref().is_none_or(|search| title.contains(search.as_str())))
            .take(limit)
            .map(|(_, session)| session.as_str())
            .collect();
        Bytes::from(format!("{{\"data\":[{}],\"cursor\":{{}}}}", page.join(",")))
    }
}

/// Messages newest first, `limit` at a time, with a cursor that counts the messages older than the page.
fn message_page(messages: &[String], query: &HashMap<String, String>) -> Bytes {
    let limit: usize = query.get("limit").map_or(20, |limit| limit.parse().unwrap());
    let end = query.get("cursor").map_or(messages.len(), |cursor| cursor.parse().unwrap());
    let start = end.saturating_sub(limit);
    let page: Vec<&str> = messages[start..end].iter().rev().map(String::as_str).collect();
    let next = if start > 0 { format!("\"{start}\"") } else { "null".into() };
    Bytes::from(format!("{{\"data\":[{}],\"cursor\":{{\"next\":{next}}}}}", page.join(",")))
}

impl Transport for Server {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        let (status, body) = self.answer(&request);
        Box::pin(async move {
            let body = if status == 204 { Bytes::new() } else { body };
            Ok(Response {
                status,
                headers: vec![("content-type".into(), "application/json".into())],
                body: Box::pin(futures_util::stream::iter([Ok(body)])),
            })
        })
    }
}

fn provider(index: usize) -> Value {
    json!({ "id": format!("provider-{index}"), "name": format!("Provider {index}"), "activation": "auto", "package": "@ai-sdk/test" })
}

/// A batch of the stream's payloads as the connection reads them, with what decoded there of adjacent deltas merged.
fn read(batch: Vec<String>, wanted: &Wanted) -> Vec<Payload> {
    let mut payloads: Vec<Payload> = Vec::with_capacity(batch.len());
    for text in batch {
        let payload = Payload::read(text, wanted).unwrap();
        if !payloads.last_mut().is_some_and(|last| last.merge(&payload)) {
            payloads.push(payload);
        }
    }
    payloads
}

/// Hands `apply` the stream's batches as the connection sends them to the store, each made by `connection` on a thread
/// of its own, as the connection's task runs: the probe's measured thread is the store's alone.
fn connected<T: Send>(batches: Vec<Vec<String>>, connection: impl Fn(Vec<String>) -> T + Send, apply: impl FnMut(T)) {
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            for batch in batches {
                if send.send(connection(batch)).is_err() {
                    return;
                }
            }
        });
        receive.iter().for_each(apply);
    });
}

/// [`TOOL_DELTAS`] deltas, [`TOOL_PROGRESS`] progress events of the running tool, then the end of the step, as the JSON
/// the event stream sends.
fn streamed() -> Vec<String> {
    let words =
        ["The ", "parser ", "now ", "handles ", "**nested** ", "groups ", "and ", "`escapes`", ".\n\n", "- item\n"];
    let message = "msg_live";
    let mut seq = 0;
    let mut event = |kind: &str, data: Value| {
        seq += 1;
        let mut data = data;
        data["sessionID"] = json!(SHORT);
        data["assistantMessageID"] = json!(message);
        json!({
            "id": format!("evt_{seq}"), "created": 10_000 + seq, "type": kind,
            "durable": { "aggregateID": SHORT, "seq": seq, "version": 1 },
            "data": data,
        })
        .to_string()
    };
    let mut events = vec![
        event(
            "session.step.started",
            json!({ "agent": "build", "model": { "providerID": "provider-0", "id": "model-0-0" }, "started": 1 }),
        ),
        event("session.text.started", json!({ "ordinal": 0 })),
    ];
    let mut text = String::new();
    for index in 0..TEXT_DELTAS {
        let delta = words[index % words.len()];
        text.push_str(delta);
        events.push(event("session.text.delta", json!({ "ordinal": 0, "delta": delta })));
    }
    text.push_str("done streaming");
    events.push(event("session.text.ended", json!({ "ordinal": 0, "text": text })));
    events.push(event("session.tool.input.started", json!({ "id": "call_live", "name": "write" })));
    let mut input = String::new();
    for index in 0..TOOL_DELTAS {
        let delta = if index == 0 { "{\"content\":\"".to_owned() } else { format!("line {index}\\n") };
        input.push_str(&delta);
        events.push(event("session.tool.input.delta", json!({ "id": "call_live", "delta": delta })));
    }
    events.push(event(
        "session.tool.called",
        json!({ "id": "call_live", "input": { "content": "lines", "filePath": "/project/out.txt" }, "executed": true }),
    ));
    for index in 0..TOOL_PROGRESS {
        let metadata = json!({ "output": format!("wrote line {index}\n"), "description": "Write the file" });
        events.push(event("session.tool.progress", json!({ "id": "call_live", "metadata": metadata })));
    }
    events.push(event(
        "session.tool.success",
        json!({ "id": "call_live", "executed": true, "content": [{ "type": "text", "text": "wrote" }] }),
    ));
    events.push(event(
        "session.step.ended",
        json!({
            "finish": "stop", "cost": 0,
            "tokens": { "input": 10, "output": 20, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
        }),
    ));
    events
}

/// [`EVENTS`] server events as the event stream sends them: deltas mostly, with tool, step and session events.
fn sse_body() -> Vec<u8> {
    let mut body = Vec::new();
    for index in 0..EVENTS {
        let seq = index as u64 + 1;
        let (kind, data) = match index % 10 {
            0 => (
                "session.tool.input.delta",
                json!({ "assistantMessageID": "msg_a", "id": "call_1", "delta": "{\"path\":" }),
            ),
            1 => (
                "session.tool.success",
                json!({
                    "assistantMessageID": "msg_a", "id": "call_1", "executed": true,
                    "content": [{ "type": "text", "text": "fn main() {}\n" }],
                }),
            ),
            2 => ("session.renamed", json!({ "title": format!("Renamed {index}") })),
            _ => ("session.text.delta", json!({ "assistantMessageID": "msg_a", "ordinal": 0, "delta": "some words " })),
        };
        let mut data = data;
        data["sessionID"] = json!(SHORT);
        let event = json!({
            "id": format!("evt_{seq}"), "created": 10_000 + seq, "type": kind,
            "durable": { "aggregateID": SHORT, "seq": seq, "version": 1 },
            "data": data,
        });
        body.extend_from_slice(b"data: ");
        body.extend_from_slice(event.to_string().as_bytes());
        body.extend_from_slice(b"\n\n");
    }
    body
}
