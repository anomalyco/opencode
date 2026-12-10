//! Printed performance and memory measures for the script carrier gates (G1–G6, `docs/script-gates.md`).
//!
//! G5 reports the idle activation's live heap in the size model its cap uses, and next to it the memory psychoscript
//! allocates for a run of the plugin's modules (`AllocatedBytes`), which a run of the pump cannot report.
//!
//! Run on tux with:
//! `cargo test --release -p opencode-plugin --lib script::measure:: -- --ignored --nocapture --test-threads=1`

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::vm::{Activation, Compiled, HostBindings, MEMORY};
use super::{Sources, bind, idle_memory, read};
use crate::abi;

struct MeasureHost;

impl abi::Read for MeasureHost {
    fn theme_mode(&self) -> abi::ThemeMode {
        abi::ThemeMode::Dark
    }

    fn color(&self, _: &str) -> Option<abi::Rgba> {
        None
    }
}

impl abi::Host for MeasureHost {
    fn storage_set(&self, _: &str, _: serde_json::Value) {}
    fn dispatch(&self, _: &str, _: Option<&str>) {}
    fn toast(&self, _: abi::Toast) {}
    fn attention(&self, _: abi::Attention) {}
    fn open_route(&self, _: &str) {}
    fn navigate(&self, _: abi::Route) {}
    fn try_fetch(&self, _: abi::Fetch) -> Result<abi::RequestId, String> {
        Ok(abi::RequestId(1))
    }
    fn dialog(&self, _: abi::Dialog) {}
    fn copy(&self, _: &str, _: Option<abi::Action>) {}
}

fn script_example(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/script").join(name)
}

fn each(rounds: u32, mut f: impl FnMut()) -> Duration {
    (0..rounds / 10).for_each(|_| f());
    let start = Instant::now();
    (0..rounds).for_each(|_| f());
    start.elapsed() / rounds
}

fn script_registered(init: &str) -> (abi::Registered, std::rc::Rc<bind::Plugin>) {
    let srcs = Sources::from_files([("plugin.toml", "id = \"test.measure\""), ("init.js", init)]);
    let compiled = bind::compile(&srcs, "test.measure", "init.js").unwrap();
    let mut registered = abi::Registered::new("test.measure", None);
    let plugin = bind::setup(&compiled, &mut registered.setup(), Duration::from_millis(100), MEMORY, None).unwrap();
    (registered, plugin)
}

fn filler(lines: usize) -> String {
    const UNIT: &str = r#"function helperN(list, key) {
  const out = []
  for (const item of list) {
    if (item && item[key] !== undefined) out.push({ id: item.id, value: item[key], label: String(item[key]).padStart(4, "-") })
  }
  return out.sort((a, b) => a.value - b.value)
}
"#;
    let mut out = String::new();
    let mut i = 0;
    while out.lines().count() < lines {
        out.push_str(&UNIT.replace("helperN", &format!("helper{i}")));
        i += 1;
    }
    out
}

#[test]
#[ignore]
fn measure_calls_g1_to_g3() {
    let (input, changed) = (abi::SlotInput::default(), abi::Changed::everything());
    let rounds = 50_000;

    // G1: quick start render + command, under monitor, and KEEP render.
    let hello_srcs = read(&script_example("hello")).unwrap();
    let hello_compiled = bind::compile(&hello_srcs, "example.script-hello", "init.js").unwrap();
    let mut hello_reg = abi::Registered::new("example.script-hello", None);
    let _hello_plugin =
        bind::setup(&hello_compiled, &mut hello_reg.setup(), Duration::from_millis(100), MEMORY, None).unwrap();
    let (_, _, render) = hello_reg.renders().next().unwrap();
    let (_, command) = hello_reg.commands().find(|(c, _)| c.name == "hello.greet").unwrap();
    let rendered = each(rounds, || drop(std::hint::black_box(render(&MeasureHost, &input, &changed))));
    let ran = each(rounds, || {
        let _ = command(&MeasureHost, None);
    });
    println!("G1 hello: render {rendered:?}, command {ran:?}");

    let monitor = crate::contain::Monitor::new(crate::contain::Limits::default());
    let slot = monitor.slot(&crate::contain::Artifact::builtin("example.script-hello"));
    let monitored = each(rounds, || {
        drop(std::hint::black_box(monitor.call(slot, "render-slot", || render(&MeasureHost, &input, &changed))))
    });
    println!("G1 hello under monitor: {monitored:?}");

    let (keep_reg, _keep_plugin) = script_registered(
        r#"import { KEEP, define } from "opencode:plugin"
export default define((setup) => { setup.slot({ path: "home.footer" }, () => KEEP) })"#,
    );
    let (_, _, keep) = keep_reg.renders().next().unwrap();
    let keep_took = each(rounds, || drop(std::hint::black_box(keep(&MeasureHost, &input, &changed))));
    println!("G1 KEEP: {keep_took:?}");

    // G2 (200 rows of two spans) and G3 (600 changed IDs).
    let ids: Vec<String> = (0..200).map(|i| format!("ses_{i:04}")).collect();
    let big_changed = abi::Changed {
        sessions: ids.clone(),
        lists: ids.clone(),
        messages: ids.iter().map(|id| (id.clone(), format!("msg_{id}"))).collect(),
        ..abi::Changed::default()
    };
    let mut other = big_changed.clone();
    other.sessions.reverse();
    let big_input = abi::SlotInput {
        session_id: Some("ses_0001".into()),
        prompt: Some(abi::PromptInput { shell: false, show_details: true }),
        ..abi::SlotInput::default()
    };
    let (heavy_reg, _heavy_plugin) = script_registered(
        r#"import { HIDE, KEEP, column, define, show, span, text } from "opencode:plugin"
export default define((setup) => {
  setup.slot({ path: "home.footer" }, (_read, input, changed) => {
    const sessions = changed.sessions || []
    return sessions.length > 0 && input.session_id ? KEEP : HIDE
  })
  setup.slot({ path: "sidebar.content" }, () => {
    const rows = []
    for (let i = 1; i <= 200; i++) {
      rows.push(text([span("row ", { fg: "text.muted" }), span(String(i), { bold: true })]))
    }
    return show(column(rows))
  })
  setup.slot({ path: "home.footer" }, () => KEEP)
  setup.slot({ path: "home.footer" }, (_read, _input, changed) => {
    return (changed.sessions?.length || 0) + (changed.lists?.length || 0) + (changed.messages?.length || 0) > 0 ? KEEP : HIDE
  })
})"#,
    );
    let mut renders = heavy_reg.renders().map(|(_, _, r)| r);
    let (reads_sessions, draws, no_changed, all_three) =
        (renders.next().unwrap(), renders.next().unwrap(), renders.next().unwrap(), renders.next().unwrap());
    let mut turn = false;
    let mut next_changed = || {
        turn = !turn;
        if turn { &big_changed } else { &other }
    };
    let draw_took = each(1_000, || drop(std::hint::black_box(draws(&MeasureHost, &input, &changed))));
    println!("G2 output-heavy (200 rows): {draw_took:?}");

    let sessions_took =
        each(5_000, || drop(std::hint::black_box(reads_sessions(&MeasureHost, &big_input, next_changed()))));
    let skip_took = each(10_000, || drop(std::hint::black_box(no_changed(&MeasureHost, &big_input, next_changed()))));
    let all_took = each(5_000, || drop(std::hint::black_box(all_three(&MeasureHost, &big_input, next_changed()))));
    println!("G3 input-heavy: sessions {sessions_took:?}, no changed {skip_took:?}, all 3 lists {all_took:?}");
}

#[test]
#[ignore]
fn measure_startup_memory_and_runaways_g4_to_g6() {
    let hello_srcs = read(&script_example("hello")).unwrap();
    let medium_init = format!(
        "import {{ define }} from \"opencode:plugin\"\n{}\nexport default define((setup) => {{ setup.command({{ name: \"x\" }}, () => {{}}) }})\n",
        filler(1200)
    );
    let medium_srcs = Sources::from_files([("plugin.toml", "id = \"test.medium\""), ("init.js", &medium_init)]);

    // G5: idle heap, and what a run of the plugin's modules allocates.
    let allocated = |srcs: &Sources, id: &str| {
        let bindings = bind::bindings(id);
        let loaded = Compiled::linking(srcs, id, "import \"./init.js\"", bind::PRELUDE, bindings).unwrap();
        let bytes = loaded.allocated_bytes();
        format!(
            "{} bytes allocated (heap {}, code {})",
            bytes.total(),
            bytes.heap_chunks + bytes.heap_payload,
            bytes.protos_owned + bytes.protos_shared
        )
    };
    println!(
        "G5 idle heap hello: {} bytes; {}",
        idle_memory(&hello_srcs).unwrap(),
        allocated(&hello_srcs, "example.script-hello")
    );
    println!(
        "G5 idle heap 1200-line ({} bytes): {} bytes; {}",
        medium_init.len(),
        idle_memory(&medium_srcs).unwrap(),
        allocated(&medium_srcs, "test.medium")
    );

    // G4: activation startup + ~1 MiB single-file compile.
    let hello_compiled = bind::compile(&hello_srcs, "example.script-hello", "init.js").unwrap();
    let medium_compiled = bind::compile(&medium_srcs, "test.medium", "init.js").unwrap();
    let act_hello = each(200, || {
        let mut reg = abi::Registered::new("example.script-hello", None);
        drop(bind::setup(&hello_compiled, &mut reg.setup(), Duration::from_millis(100), MEMORY, None).unwrap());
    });
    let act_medium = each(200, || {
        let mut reg = abi::Registered::new("test.medium", None);
        drop(bind::setup(&medium_compiled, &mut reg.setup(), Duration::from_millis(100), MEMORY, None).unwrap());
    });
    println!("G4 activation: hello {act_hello:?}, 1200-line {act_medium:?}");

    let mut big_init = String::from("import { define } from \"opencode:plugin\"\nconst big = [");
    while big_init.len() < 1000 * 1024 {
        big_init.push_str("1,");
    }
    big_init.push_str(
        "0]\nexport default define((setup) => { setup.command({ name: \"b\" }, () => { void big.length }) })\n",
    );
    let big_srcs = Sources::from_files([("plugin.toml", "id = \"test.big\""), ("init.js", big_init.as_str())]);
    let t0 = Instant::now();
    drop(bind::compile(&big_srcs, "test.big", "init.js").unwrap());
    let big_cold = t0.elapsed();
    let big_warm = each(5, || drop(std::hint::black_box(bind::compile(&big_srcs, "test.big", "init.js").unwrap())));
    println!("G4 compile ~1 MiB ({} bytes): cold {big_cold:?}, warm {big_warm:?}", big_init.len());

    // G6: runaway stops (spin, shared DAG, a loop of one large built-in call); a catastrophic regex is refused at load.
    const MINI_PRELUDE: &str = r#"
import { done, fail } from "opencode:host"
const handlers = []
export function define(setup) { return { setup } }
export function tasked() { return { handler(fn) { handlers.push(fn) } } }
export function dispatch(call) {
  try { done(call[0], handlers[call[1]]()) }
  catch (e) { fail(call[0], e.name || "Error", e.message || String(e), e.stack || "") }
}
"#;
    let runaway_src = r#"
import { define } from "opencode:plugin"
export default define((setup) => {
  setup.handler(() => { while (true) {} })
  setup.handler(() => { let n = 0; while (true) n += "a".repeat(512 * 1024).length })
  setup.handler(() => {
    let a = [1]
    for (let i = 0; i < 22; i++) a = [a, a]
    return a
  })
})
"#;
    let run_srcs = Sources::from_files([("init.js", runaway_src)]);
    let run_compiled =
        Compiled::new(&run_srcs, "test.runaway", "init.js", MINI_PRELUDE, HostBindings::default()).unwrap();
    let regex = Sources::from_files([("init.js", "export default () => /(a|a)*b/.test(\"a\".repeat(28))")]);
    let refused = Compiled::new(&regex, "test.regex", "init.js", MINI_PRELUDE, HostBindings::default()).err();
    println!("G6 runaway regex: {}", refused.unwrap_or_default());
    for (h, label) in [(0, "spin"), (1, "repeat-512k"), (2, "shared-dag")] {
        let mut act = Activation::start(&run_compiled, Duration::from_millis(100), MEMORY).unwrap();
        let start = Instant::now();
        let err = act.call(h, label, vec![]).unwrap_err();
        println!("G6 runaway {label}: stopped in {:?} ({})", start.elapsed(), err.lines().next().unwrap_or(""));
    }
}
