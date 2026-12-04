//! Opt-in CPU profile of the real numbered-tab shortcut and session-page path.
//! Run with `--profile-tabs --snap unused.png --fixture FILE` in a frame-profile build.

use rune::{Env, Key, KeyEvent, Mods, Runtime};
use std::time::Instant;

use crate::App;

pub(crate) fn run() {
    assert!(crate::arg("--fixture").is_some(), "--profile-tabs requires --fixture (give --snap its own filename)");
    let spec = crate::spec(App::new);
    let text = rune::text::TextSystem::for_window(spec.fonts, spec.families);
    let mut rt = Runtime::with_text((spec.init)(), spec.view, (1280.0, 820.0), Env::new(true, 2.0), text);
    assert_eq!(rt.state.tabs.len(), 3, "expected the generated three-tab workload");
    assert!(rt.state.tabs.iter().all(|tab| rt.state.transcripts.get(&tab.id).is_some_and(|t| t.messages.len() == 480)), "expected 480 messages in every tab");
    rt.poll = spec.poll;
    rt.on_key = spec.on_key;
    // Exercise begin_open/poll_open with an in-process page lane. All three transcripts
    // are hydrated by the fixture; no real server, filesystem writes or network reads.
    let cached = rt.state.tabs.iter().map(|tab| std::sync::Arc::new(crate::session_pages::Page {
        explicit_open: true,
        key: rt.state.page_key(&tab.id), messages: vec![], cursor: None, stubs: vec![],
        asked: 0, history: false, read_of: Default::default(), images: vec![], bytes: 0, read: Default::default(),
    })).collect::<Vec<_>>();
    let (pool, _sender) = crate::session_pages::Pages::fixture(cached);
    rt.state.pages.set(pool);
    for tab in rt.state.tabs.iter() { rt.state.pages.sync.server_read(&tab.id); }
    sample(&mut rt, "first", None);
    for _ in 0..8 { rt.frame(1.0 / 60.0); }
    for round in 0..3 {
        for tab in 0..3 {
            sample(&mut rt, if round == 0 { "cold" } else { "warm" }, Some(tab));
            for _ in 0..8 { rt.frame(1.0 / 60.0); }
        }
    }
    for transcript in rt.state.transcripts.values() {
        let bytes = procwatch::alloc::thread_allocated_bytes().unwrap_or(0);
        let start = Instant::now();
        let encoded = opencode_feature_restore::copies::encode(&transcript.messages);
        println!("{}", serde_json::json!({ "phase": "offline-copy", "elapsed_ms": start.elapsed().as_secs_f64() * 1000.0,
            "alloc_mb": (procwatch::alloc::thread_allocated_bytes().unwrap_or(0) - bytes) as f64 / 1_048_576.0,
            "encoded_bytes": encoded.len() }));
    }
}

fn sample(rt: &mut Runtime<App>, phase: &str, tab: Option<usize>) {
    rune::take_frame_phases();
    let allocations = procwatch::alloc::thread_allocations();
    let bytes = procwatch::alloc::thread_allocated_bytes().unwrap_or(0);
    let start = Instant::now();
    if let Some(tab) = tab {
        rt.key(KeyEvent { key: Key::Command(char::from(b'1' + tab as u8)), mods: Mods { cmd: true, ..Mods::default() } });
    }
    rt.frame(1.0 / 60.0);
    let update_ms = start.elapsed().as_secs_f64() * 1000.0;
    let allocs = procwatch::alloc::thread_allocations() - allocations;
    let alloc_mb = (procwatch::alloc::thread_allocated_bytes().unwrap_or(0) - bytes) as f64 / 1_048_576.0;
    let phases = rune::take_frame_phases();
    let requests = rt.state.pages.profile_take_requests();
    let visible = rt.state.painted_session();
    if let Some(tab) = tab {
        assert_eq!(visible.map(|v| v.0), Some(rt.state.tabs[tab].id.as_str()), "numbered shortcut did not show its tab");
    }
    println!("{}", serde_json::json!({
        "phase": phase, "tab": tab.map(|t| t + 1), "session": visible.map(|v| v.0), "messages": visible.map(|v| v.1),
        "update_ms": update_ms, "view_ms": phases[0], "layout_ms": phases[2], "text_ms": phases[3],
        "allocs": allocs, "alloc_mb": alloc_mb, "time_to_visible_ms": visible.map(|_| update_ms), "message_reads": requests,
    }));
}
