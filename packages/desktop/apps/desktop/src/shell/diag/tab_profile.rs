//! Opt-in CPU profile of the real numbered-tab shortcut and session-page path.
//! Run with `--profile-tabs --snap unused.png --fixture FILE` in a frame-profile build.

use rune::time::Instant;
use rune::{AppSpec, Env, Key, KeyEvent, Mods, Runtime};

use super::host::{DiagHost, TabProfileConfig};

thread_local! {
    static SCOPES: std::cell::RefCell<std::collections::BTreeMap<&'static str, (f64, u64, u64)>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

pub struct Scope(&'static str, Instant, u64, u64);

pub fn scope(name: &'static str) -> Scope {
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

pub fn run<H: DiagHost + 'static>(config: TabProfileConfig, build_spec: impl FnOnce() -> AppSpec<H>) {
    assert!(config.has_fixture, "--profile-tabs requires --fixture (give --snap its own filename)");
    let spec = build_spec();
    #[cfg(not(target_arch = "wasm32"))]
    rune::text::register_lazy_pua_fonts(config.lazy_pua_fonts);
    let text = rune::text::TextSystem::for_window(spec.fonts, spec.families);
    let mut rt = Runtime::with_text((spec.init)(), spec.view, (1280.0, 820.0), Env::new(true, 2.0), text);
    assert_eq!(rt.state.profile_tab_count(), 3, "expected the generated three-tab workload");
    assert!(rt.state.profile_all_tabs_have_transcripts(), "expected a transcript in every tab");
    rt.poll = spec.poll;
    rt.on_key = spec.on_key;
    if config.profile_plugins {
        rt.state.profile_setup_plugins(std::sync::Arc::new(|| {}));
    }
    let workload = rt.state.profile_workload(config.profile_events);
    println!("{}", serde_json::json!({ "phase": "workload", "sessions": workload.sessions,
        "projects": workload.projects, "plugins": workload.plugins,
        "worktrees": workload.worktrees,
        "usage_events": workload.usage_events }));
    rt.state.profile_install_fixture_pages();
    sample(&mut rt, "first", None, config.profile_events);
    for _ in 0..8 { rt.frame(1.0 / 60.0); }
    for round in 0..9 {
        for tab in 0..3 {
            sample(&mut rt, if round == 0 { "cold" } else { "warm" }, Some(tab), config.profile_events);
            for _ in 0..8 { rt.frame(1.0 / 60.0); }
        }
    }
    for index in 0..rt.state.profile_transcript_count() {
        let bytes = procwatch::alloc::thread_allocated_bytes().unwrap_or(0);
        let start = Instant::now();
        let Some(encoded) = rt.state.profile_encode_transcript(index) else { continue; };
        println!("{}", serde_json::json!({ "phase": "offline-copy", "elapsed_ms": start.elapsed().as_secs_f64() * 1000.0,
            "alloc_mb": (procwatch::alloc::thread_allocated_bytes().unwrap_or(0) - bytes) as f64 / 1_048_576.0,
            "encoded_bytes": encoded.len() }));
    }
}

fn sample<H: DiagHost + 'static>(rt: &mut Runtime<H>, phase: &str, tab: Option<usize>, profile_events: bool) {
    SCOPES.with_borrow_mut(|m| m.clear());
    rune::take_frame_phases();
    rune::take_frame_allocations();
    let allocations = procwatch::alloc::thread_allocations();
    let bytes = procwatch::alloc::thread_allocated_bytes().unwrap_or(0);
    let start = Instant::now();
    if let Some(tab) = tab {
        if profile_events {
            rt.state.profile_queue_usage_event(tab);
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
    let requests = rt.state.profile_take_page_requests();
    let visible = rt.state.profile_painted_session();
    if let Some(tab) = tab {
        assert_eq!(visible.map(|v| v.0), Some(rt.state.profile_tab_id(tab)), "numbered shortcut did not show its tab");
    }
    println!("{}", serde_json::json!({
        "phase": phase, "tab": tab.map(|t| t + 1), "session": visible.map(|v| v.0), "messages": visible.map(|v| v.1),
        "update_ms": update_ms, "scopes_ms_allocs_bytes": scopes,
        "view_ms": phases[0], "commit_ms": phases[1], "layout_ms": phases[2], "text_ms": phases[3], "paint_ms": phases[4],
        "phase_allocations": phase_allocations,
        "allocs": allocs, "alloc_mb": alloc_mb, "time_to_visible_ms": visible.map(|_| update_ms), "message_reads": requests,
    }));
}
