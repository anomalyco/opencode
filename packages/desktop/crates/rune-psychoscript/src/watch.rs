//! [`Script::watch`]: watches `.js`, `.toml`, `.json`, and `.svg` files under a plugin folder
//! on a background thread and swaps the VM cleanly on the next [`Script::poll`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use notify::{RecursiveMode, Watcher};

use crate::script::{Inner, LogLevel, Reload};
use crate::sources::{Compiled, Sources};
use crate::{Script, ScriptError};

type Ready = Arc<Mutex<WatchSlot>>;
type WatchOutcome = Result<(Sources, Compiled, Duration), ScriptError>;

#[derive(Default)]
pub(crate) enum WatchSlot {
    #[default]
    Idle,
    Saving,
    Ready(WatchOutcome),
}

enum WatchEvent {
    BeginSave,
    FinishSave(WatchOutcome),
    Poll,
}

enum WatchEffect {
    None,
    Prewarm,
    Apply(WatchOutcome),
}

impl WatchSlot {
    fn step(&mut self, event: WatchEvent) -> WatchEffect {
        match event {
            WatchEvent::BeginSave => {
                *self = WatchSlot::Saving;
                WatchEffect::None
            }
            WatchEvent::FinishSave(result) => {
                *self = WatchSlot::Ready(result);
                WatchEffect::None
            }
            WatchEvent::Poll => match std::mem::take(self) {
                WatchSlot::Idle => WatchEffect::None,
                WatchSlot::Saving => {
                    *self = WatchSlot::Saving;
                    WatchEffect::Prewarm
                }
                WatchSlot::Ready(result) => WatchEffect::Apply(result),
            },
        }
    }
}

pub(crate) struct Watch {
    _watcher: notify::RecommendedWatcher,
    ready: Ready,
}

fn is_watched_ext(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("js" | "toml" | "json" | "svg")
    )
}

impl Script {
    /// Reloads from `dir` whenever a `.js`, `.toml`, `.json`, or `.svg` file changes.
    pub fn watch(&self, dir: impl AsRef<Path>) -> notify::Result<()> {
        let dir: PathBuf = dir.as_ref().to_owned();
        let ready: Ready = Arc::default();
        let shared = self.inner().shared.clone();
        let slot = ready.clone();
        let root = dir.clone();
        let entry = self.inner().sources.borrow().entry_path().to_owned();
        let mut last: Option<(Sources, Compiled)> = None;
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if !event.kind.is_modify() && !event.kind.is_create() && !event.kind.is_remove() {
                return;
            }
            if !event.paths.iter().any(|p| is_watched_ext(p)) {
                return;
            }
            let sources = Sources::from_dir(&root)
                .map(|s| s.entry(&entry))
                .map_err(|e| ScriptError::new(crate::ErrorKind::Missing, e.to_string()));
            if let (Ok(sources), Some((seen, _))) = (&sources, &last)
                && sources == seen
            {
                return;
            }
            if let Ok(mut slot) = slot.lock() {
                slot.step(WatchEvent::BeginSave);
            }
            shared.mark();
            shared.wake();
            let start = rune::time::now();
            let result = sources.and_then(|sources| {
                let compiled = match &last {
                    Some((_, previous)) => sources.compile_from(previous),
                    None => sources.compile(),
                }?;
                last = Some((sources.clone(), compiled.clone()));
                Ok((sources, compiled, start.elapsed()))
            });
            if let Ok(mut slot) = slot.lock() {
                slot.step(WatchEvent::FinishSave(result));
            }
            shared.mark();
            shared.wake();
        })?;
        watcher.watch(&dir, RecursiveMode::Recursive)?;
        *self.inner().watch.borrow_mut() = Some(Watch { _watcher: watcher, ready });
        Ok(())
    }
}

pub(crate) fn apply(inner: &Inner) -> bool {
    let effect = inner
        .watch
        .borrow()
        .as_ref()
        .and_then(|w| w.ready.lock().ok().map(|mut s| s.step(WatchEvent::Poll)))
        .unwrap_or(WatchEffect::None);
    match effect {
        WatchEffect::None => false,
        WatchEffect::Prewarm => {
            inner.prewarm();
            false
        }
        WatchEffect::Apply(Err(err)) => {
            inner.log(LogLevel::Error, &err.message);
            false
        }
        WatchEffect::Apply(Ok((sources, compiled, compile))) => match inner.swap(compiled) {
            Ok(report) => {
                inner.set_sources(sources);
                inner.note_reload(Reload { compile, ..report });
                true
            }
            Err(err) => {
                inner.log(LogLevel::Error, &err.message);
                false
            }
        },
    }
}
