//! Desktop host adapter for `opencode-feature-office` (`features/office`).

pub use opencode_feature_office::{
    Kind, MAX_BYTES, OfficeCompositor, OfficeEnv, configure, engine, gpu_lane, memory_bytes, on_rest, pages, poll,
    quit, sheet, status,
};

use opencode_kernel::{Feature, KernelBuilder};

use crate::App;

/// Desktop adapter around `opencode_feature_office::registry` that bridges `open` to
/// `rune_psychoscript::{Completer, Data}` so `opencode-feature-office` stays free of the plugin VM.
pub mod registry {
    use opencode_feature_office::Kind;
    pub use opencode_feature_office::registry::*;
    use rune_psychoscript::{Completer, Data};

    fn map(fields: impl IntoIterator<Item = (&'static str, Data)>) -> Data {
        Data::Map(
            fields
                .into_iter()
                .filter(|(_, v)| *v != Data::Nil)
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        )
    }

    fn doc_data(doc: OpenedDocument) -> Data {
        let kind = match doc.kind {
            Kind::Document => "docx",
            Kind::Spreadsheet => "xlsx",
            Kind::Presentation => "pptx",
        };
        map([
            ("id", Data::Integer(doc.id as i64)),
            ("kind", Data::String(kind.into())),
            ("pages", Data::Integer(doc.pages as i64)),
            ("sheets", Data::List(doc.sheets.into_iter().map(Data::String).collect())),
        ])
    }

    pub fn open(
        kind: Kind,
        bytes: Vec<u8>,
        size: usize,
        waker: Option<rune::Waker>,
        done: Completer,
    ) -> Option<u64> {
        opencode_feature_office::registry::open(kind, bytes, size, waker, move |ans| {
            done.complete(map([
                ("size", Data::Integer(ans.size as i64)),
                ("signature", Data::String("zip".into())),
                ("document", ans.document.map_or(Data::Nil, doc_data)),
                ("error", ans.error.map_or(Data::Nil, Data::String)),
            ]));
        })
    }
}

impl opencode_feature_office::OfficeHost for App {
    fn check_for_updates(&mut self) {
        if crate::updater::shared_enabled() {
            crate::updater::check_with_dialog(self);
        }
    }
}

/// Whether any Office document currently retains document bytes or decoded RGBA bitmaps.
pub fn is_open() -> bool {
    let (docs, bitmaps) = memory_bytes();
    docs > 0 || bitmaps > 0
}

/// Wires desktop's cache directory and wall clock into the Office feature crate once at startup.
pub fn init() {
    configure(OfficeEnv {
        cache_dir: crate::dirs::cache,
        wall_ms: Some(crate::wall_ms),
    });
}

/// `opencode-desktop --office-check [file]`: checks the lazy office-engine configuration (or
/// verifies an installed sidecar handshake) and, with a file argument, opens it via the sidecar.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::disallowed_methods)]
pub fn check_if_asked() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some("--office-check") {
        return;
    }
    if let Some(dirs) = crate::dirs::engine() {
        engine::set_home(dirs);
    }
    let started = std::time::Instant::now();
    let ms = |since: std::time::Instant| since.elapsed().as_secs_f64() * 1000.0;
    match engine::check_ready() {
        Ok(summary) => println!("office: {summary} ({:.1} ms)", ms(started)),
        Err(why) => {
            println!("office: {why}");
            std::process::exit(1);
        }
    }
    let Some(path) = args.next() else { std::process::exit(0) };
    let (Some(kind), Ok(bytes)) = (Kind::of(&path), std::fs::read(&path)) else {
        println!("office: {path} is not a readable .docx, .xlsx or .pptx file");
        std::process::exit(2);
    };
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
    let opening = std::time::Instant::now();
    let answer = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot = answer.clone();
    let size = bytes.len();
    opencode_feature_office::registry::open(kind, bytes, size, None, move |a| *slot.borrow_mut() = Some(a));
    let answer = loop {
        let epoch = engine::activity_epoch();
        opencode_feature_office::registry::poll();
        // Standalone binding: the `RefMut` drops before the branch, never held across its body.
        let taken = answer.borrow_mut().take();
        if let Some(answer) = taken {
            break answer;
        }
        let remaining = TIMEOUT.saturating_sub(opening.elapsed());
        if remaining.is_zero() {
            println!("office: {path} gave no answer in 120 s");
            std::process::exit(1);
        }
        engine::wait_for_activity(epoch, remaining);
    };
    match (answer.document, answer.error) {
        (Some(document), _) => {
            // If engine was downloading, wait until the document actually finishes opening.
            loop {
                let epoch = engine::activity_epoch();
                opencode_feature_office::registry::poll();
                if let Some(snap) = opencode_feature_office::registry::snapshot(document.id) {
                    if snap.engine_status.is_none() {
                        if let Some(err) = snap.render_error {
                            println!("office: {path} failed: {err} ({:.1} ms)", ms(opening));
                            std::process::exit(1);
                        }
                        println!("office: {path} opened: {} pages, {} sheets ({:.1} ms)", snap.pages.len(), snap.sheets.len(), ms(opening));
                        opencode_feature_office::quit();
                        std::process::exit(0);
                    }
                    if let Some(engine::EngineStatus::Failed(fault)) = snap.engine_status {
                        println!("office: engine failed: {fault} ({:.1} ms)", ms(opening));
                        std::process::exit(1);
                    }
                }
                let remaining = TIMEOUT.saturating_sub(opening.elapsed());
                if remaining.is_zero() {
                    println!("office: {path} timed out waiting for engine");
                    std::process::exit(1);
                }
                engine::wait_for_activity(epoch, remaining);
            }
        }
        (None, error) => {
            println!("office: {path} did not open: {} ({:.1} ms)", error.unwrap_or_default(), ms(opening));
            std::process::exit(1);
        }
    }
}

/// Kernel feature registration for Office document previews.
pub struct OfficeFeature;

impl Feature<App> for OfficeFeature {
    fn id(&self) -> &'static str {
        "feature.office"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        // Precaution: both `updater.poll` and `office.poll` can push toasts via `App::toast`.
        let office_poll = builder
            .schedule(crate::tick::stage::INGEST_LOCAL, "office.poll", |s, _, tx| poll(s, tx));
        #[cfg(not(target_arch = "wasm32"))]
        office_poll.after("updater.poll");
        #[cfg(target_arch = "wasm32")]
        let _ = office_poll;
        builder.add_rest("office.rest", |_, _| {
            let _ = on_rest();
        });
    }
}
