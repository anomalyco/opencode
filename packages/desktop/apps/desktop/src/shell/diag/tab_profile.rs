//! Opt-in CPU profile of the real numbered-tab shortcut and session-page path.
//! Run with `--profile-tabs --snap unused.png --fixture FILE` in a frame-profile build.
//!
//! Desktop-only benchmark: stays in `apps/desktop` alongside `adapter.rs` and `mod.rs`, accessing
//! [`App`] directly rather than crossing `DiagHost`.

use rune::time::Instant;
use rune::{Env, Key, KeyEvent, Mods, Runtime};

use crate::App;

thread_local! {
    static SCOPES: std::cell::RefCell<std::collections::BTreeMap<&'static str, (f64, u64, u64)>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

pub(crate) struct Scope(&'static str, Instant, u64, u64);

pub(crate) fn scope(name: &'static str) -> Scope {
    Scope(name, Instant::now(), procwatch::alloc::thread_allocations(), procwatch::alloc::thread_allocated_bytes().unwrap_or(0))
}

impl Drop for Scope {
    fn drop(&mut self) {
        let ms = self.1.elapsed().as_secs_f64() * 1000.0;
        let allocs = procwatch::alloc::thread_allocations() - self.2;
        let bytes = procwatch::alloc::thread_allocated_bytes().unwrap_or(0) - self.3;
        SCOPES.with_borrow_mut(|m| {
            let row = m.entry(self.0).or_default();
            row.0 += ms;
            row.1 += allocs;
            row.2 += bytes;
        });
    }
}

pub(crate) fn run() {
    assert!(crate::arg("--fixture").is_some(), "--profile-tabs requires --fixture (give --snap its own filename)");
    let profile_events = crate::flag("--profile-events");
    let spec = crate::spec(App::new);
    #[cfg(not(target_arch = "wasm32"))]
    rune::text::register_lazy_pua_fonts(crate::lazy_pua_fonts());
    let text = rune::text::TextSystem::for_window(spec.fonts, spec.families);
    let mut rt = Runtime::with_text((spec.init)(), spec.view, (1280.0, 820.0), Env::new(true, 2.0), text);
    #[cfg(not(target_arch = "wasm32"))]
    rt.set_virtual_row_cold_budget(crate::NATIVE_VIRTUAL_ROW_COLD_BUDGET.0, crate::NATIVE_VIRTUAL_ROW_COLD_BUDGET.1);
    assert_eq!(rt.state.tabs.len(), 3, "expected the generated three-tab workload");
    assert!(rt.state.tabs.iter().all(|tab| rt.state.transcripts.get(&tab.id).is_some_and(|t| !t.messages.is_empty())), "expected a transcript in every tab");
    rt.poll = spec.poll;
    rt.on_key = spec.on_key;
    if crate::flag("--profile-plugins") {
        crate::tick::setup(&mut rt.state, std::sync::Arc::new(|| {}));
    }
    let worktrees: usize = rt
        .state
        .projects
        .iter()
        .map(|p| opencode_kit::model::project_sandboxes(&p.id).len())
        .sum();
    println!("{}", serde_json::json!({ "phase": "workload", "sessions": rt.state.sessions.len(),
        "projects": rt.state.projects.len(), "plugins": rt.state.plugins.list.len(),
        "worktrees": worktrees,
        "usage_events": profile_events }));
    // Exercise begin_open/poll_open with an in-process page lane. All three transcripts
    // are hydrated by the fixture; no real server, filesystem writes or network reads.
    let cached = rt
        .state
        .tabs
        .iter()
        .map(|tab| {
            std::sync::Arc::new(crate::session_pages::Page {
                epoch: 0,
                explicit_open: true,
                key: rt.state.page_key(&tab.id),
                messages: vec![],
                cursor: None,
                stubs: vec![],
                asked: 0,
                history: false,
                read_of: Default::default(),
                images: vec![],
                bytes: 0,
                read: Default::default(),
            })
        })
        .collect::<Vec<_>>();
    let (pool, _sender) = crate::session_pages::Pages::fixture(cached);
    rt.state.pages.set(pool);
    for tab in rt.state.tabs.iter() {
        rt.state.pages.sync.server_read(&tab.id);
    }
    sample(&mut rt, "first", None, profile_events);
    for _ in 0..8 { rt.frame(1.0 / 60.0); }
    for round in 0..9 {
        for tab in 0..3 {
            sample(&mut rt, if round == 0 { "cold" } else { "warm" }, Some(tab), profile_events);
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

fn sample(rt: &mut Runtime<App>, phase: &str, tab: Option<usize>, profile_events: bool) {
    SCOPES.with_borrow_mut(|m| m.clear());
    rune::take_frame_phases();
    rune::take_frame_allocations();
    let allocations = procwatch::alloc::thread_allocations();
    let bytes = procwatch::alloc::thread_allocated_bytes().unwrap_or(0);
    let start = Instant::now();
    if let Some(tab) = tab {
        if profile_events {
            let id = rt.state.tabs[tab].id.clone();
            let cost = *rt.state.clock;
            rt.state.later(Box::new(move |app, _| {
                app.apply_event(
                    "session.usage.updated",
                    &serde_json::json!({ "sessionID": id, "cost": cost }),
                );
            }));
        }
        rt.key(KeyEvent { key: Key::Command(char::from(b'1' + tab as u8)), mods: Mods { cmd: true, ..Mods::default() } });
    }
    rt.frame(1.0 / 60.0);
    let update_ms = start.elapsed().as_secs_f64() * 1000.0;
    let allocs = procwatch::alloc::thread_allocations() - allocations;
    let alloc_mb = (procwatch::alloc::thread_allocated_bytes().unwrap_or(0) - bytes) as f64 / 1_048_576.0;
    let phases = rune::take_frame_phases();
    let phase_allocations = rune::take_frame_allocations();
    let scopes = SCOPES.with_borrow_mut(std::mem::take);
    let requests = rt.state.pages.profile_take_requests();
    let visible = rt.state.painted_session();
    if let Some(tab) = tab {
        assert_eq!(visible.map(|v| v.0), Some(rt.state.tabs[tab].id.as_str()), "numbered shortcut did not show its tab");
    }
    println!("{}", serde_json::json!({
        "phase": phase, "tab": tab.map(|t| t + 1), "session": visible.map(|v| v.0), "messages": visible.map(|v| v.1),
        "update_ms": update_ms, "scopes_ms_allocs_bytes": scopes,
        "view_ms": phases[0], "commit_ms": phases[1], "layout_ms": phases[2], "text_ms": phases[3], "paint_ms": phases[4],
        "phase_allocations": phase_allocations,
        "allocs": allocs, "alloc_mb": alloc_mb, "time_to_visible_ms": visible.map(|_| update_ms), "message_reads": requests,
    }));
}
