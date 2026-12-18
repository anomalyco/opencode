//! Each file's reads, as Desktop's `packages/app/src/workspaces/files/content-machine.ts`: one
//! read at a time per file, on a worker. A change reported while a read runs (`force`) asks for
//! one more when it lands, so a file an agent writes fifty times costs a read in flight and one
//! waiting, never fifty. Files read side by side: two opened together both land. A file whose
//! session is off screen isn't read when it changes, only marked stale (`Outdated`), and reads
//! when its session shows.

use std::collections::hash_map::Entry;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use opencode_code_view::prepared::{Prepared, Prior};
use opencode_kit::async_task::spawn_async;
use opencode_kit::client::Server;
use opencode_kit::wire_error::{WireError, WireKind};
use rune::Waker;
use rune::time::Instant;
use rustc_hash::FxHashMap;

use super::data::{FilePayload, fetch_live_file_payload};
use super::{delimited, html};

/// One file's reads; a file with none running whose text is current has no entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Read {
    /// A read runs on a worker; `then` says what follows when it lands.
    Reading { attempt: u64, then: Then },
    /// What shows may be outdated (a refresh that failed, a change while its session was off
    /// screen): the next ask reads.
    Stale,
}

/// What follows a read when it lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Then {
    /// Nothing: what it read is current.
    Done,
    /// One more read: the file changed after this one started.
    Again,
    /// Stale: the file changed after this one started while nobody was looking at it.
    Outdated,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ReadEvent {
    /// The file is wanted. `force`: it may have changed (on disk, or while the server was away),
    /// so it reads even when loaded. `loaded`: its text (or state) is there already.
    Asked { force: bool, loaded: bool },
    /// It changed while its session is off screen: read when it shows, not now.
    Outdated,
    /// The read `attempt` came back.
    Landed { attempt: u64 },
    /// A non-read loader (such as a streaming video player) handled the stale file.
    Cleared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadEffect {
    Nothing,
    /// Start a read numbered `attempt`.
    Start { attempt: u64 },
    /// Show what came back.
    Show,
    /// Show what came back if it's the file's content (a failure is outdated already), then read
    /// again as `attempt`.
    ShowThenStart { attempt: u64 },
    /// An answer to a read since superseded: dropped.
    Drop,
}

/// The transition; `next` numbers a read it starts.
pub(crate) fn step(state: Option<Read>, event: ReadEvent, next: u64) -> (Option<Read>, ReadEffect) {
    match (state, event) {
        (Some(Read::Reading { attempt, then }), ReadEvent::Asked { force, .. }) => {
            let then = if force { Then::Again } else { then };
            (Some(Read::Reading { attempt, then }), ReadEffect::Nothing)
        }
        (None, ReadEvent::Asked { force: false, loaded: true }) => (None, ReadEffect::Nothing),
        (Some(Read::Stale) | None, ReadEvent::Asked { .. }) => (Some(Read::Reading { attempt: next, then: Then::Done }), ReadEffect::Start { attempt: next }),
        (Some(Read::Reading { attempt, then: Then::Done }), ReadEvent::Outdated) => (Some(Read::Reading { attempt, then: Then::Outdated }), ReadEffect::Nothing),
        (Some(Read::Reading { .. }), ReadEvent::Outdated) => (state, ReadEffect::Nothing),
        (Some(Read::Stale) | None, ReadEvent::Outdated) => (Some(Read::Stale), ReadEffect::Nothing),
        (Some(Read::Reading { attempt, then }), ReadEvent::Landed { attempt: landed }) if attempt == landed => match then {
            Then::Again => (Some(Read::Reading { attempt: next, then: Then::Done }), ReadEffect::ShowThenStart { attempt: next }),
            Then::Outdated => (Some(Read::Stale), ReadEffect::Show),
            Then::Done => (None, ReadEffect::Show),
        },
        (state, ReadEvent::Landed { .. }) => (state, ReadEffect::Drop),
        (Some(Read::Reading { .. } | Read::Stale), ReadEvent::Cleared) => (None, ReadEffect::Nothing),
        (state, ReadEvent::Cleared) => (state, ReadEffect::Nothing),
    }
}

/// A read's answer, made ready on its worker.
pub(crate) enum Body {
    Text(Prepared),
    /// A Markdown file with its structure/virtualization plan precomputed off the UI thread.
    Markdown(Prepared, Box<super::markdown::PrebuiltPlan>),
    /// An SVG: its source, byte length, and optional pre-queued decode handle (omitted when
    /// opened in forced source mode so huge SVGs never rasterize eagerly).
    Svg { text: Prepared, len: usize, image: Option<rune::Image> },
    Html(Prepared, Arc<html::Page>),
    Table(Prepared, Arc<delimited::Table>),
    Binary(usize),
    /// A raster picture whose `Vec<u8> -> Arc<[u8]>` conversion, BLAKE3 hash, and decoder queue
    /// admission already ran off the UI thread (dropping this handle cancels any queued decode).
    Image { len: usize, image: Option<rune::Image> },
    /// A PDF document's size and bounded bytes (`None` when larger than `pdf::MAX_PDF_BYTES`).
    Pdf { len: usize, data: Option<Arc<[u8]>> },
    /// The requested path resolved to a directory rather than a file.
    Directory,
    /// An STL mesh parsed and rendered off the UI thread: its byte length, the parsed mesh, the
    /// opening-angle frame queued in the image cache (`None` when no cache existed), and the
    /// stream handle the stage shows, seeded with that same frame.
    Stl { len: usize, mesh: Arc<super::stl::Mesh>, image: Option<rune::Image>, pixels: rune::Pixels },
    Missing,
    Failed(opencode_kit::wire_error::WireError),
}

impl Body {
    /// Everything proportional to the file's size happens here, off the UI thread.
    fn prepare(
        sid: &str,
        path: &str,
        payload: FilePayload,
        find: Option<String>,
        prior: Prior,
        image_cache: Option<Arc<rune::ImageCache>>,
        stage: [f32; 2],
    ) -> Body {
        match payload {
            FilePayload::Text(text) if super::image::is_svg(path) => {
                let len = text.len();
                let image = image_cache.map(|c| c.load(Arc::<[u8]>::from(text.as_bytes())));
                Body::Svg { text: Prepared::new(text, find, prior), len, image }
            }
            FilePayload::Text(text)
                if super::markdown::is_markdown(path) && text.len() <= super::markdown::RENDER_LIMIT =>
            {
                let plan = super::markdown::precompute_plan(sid, path, &text);
                Body::Markdown(Prepared::new(text, find, prior), Box::new(plan))
            }
            FilePayload::Text(text) => Body::Text(Prepared::new(text, find, prior)),
            FilePayload::Html { source, document } => Body::Html(Prepared::new(source, find, prior), document),
            FilePayload::Table { source, document } => Body::Table(Prepared::new(source, find, prior), document),
            FilePayload::Binary(size) => Body::Binary(size),
            FilePayload::Image(bytes) => {
                let len = bytes.len();
                let image = image_cache.map(|c| c.load(bytes));
                Body::Image { len, image }
            }
            FilePayload::Pdf(bytes) => {
                let len = bytes.len();
                let data = (len <= super::pdf::MAX_PDF_BYTES).then(|| Arc::<[u8]>::from(bytes));
                Body::Pdf { len, data }
            }
            FilePayload::PdfTooLarge(len) => Body::Pdf { len, data: None },
            FilePayload::Directory => Body::Directory,
            FilePayload::Stl(bytes) => {
                let len = bytes.len();
                let mesh = super::stl::parse(&bytes).ok().filter(|m| !m.is_empty());
                match mesh {
                    Some(mesh) => {
                        let mesh = Arc::new(mesh);
                        // One opening frame serves both the image pipeline's entry (eviction,
                        // budgets) and the stream the stage shows, sharing one buffer.
                        let pixels = rune::Pixels::new();
                        let image = image_cache.map(|c| {
                            let [w, h] = super::stl::render_size(stage, super::stl::FULL_SCALE);
                            let (yaw, pitch) = (super::stl::DEFAULT_YAW, super::stl::DEFAULT_PITCH);
                            let rgba: Arc<[u8]> = super::stl::render(&mesh, yaw, pitch, w, h).into();
                            pixels.set_shared(w, h, rgba.clone());
                            c.rgba(w, h, rgba)
                        });
                        Body::Stl { len, mesh, image, pixels }
                    }
                    None => Body::Binary(len),
                }
            }
            FilePayload::Missing => Body::Missing,
            FilePayload::Failed(e) => Body::Failed(e),
        }
    }

    /// The file's own content (text, binary or a picture), not a directory, missing file or a failure.
    pub(crate) fn content(&self) -> bool {
        !matches!(self, Body::Directory | Body::Missing | Body::Failed(_))
    }
}

/// One read that came back.
pub(crate) struct Landed {
    pub sid: String,
    pub path: String,
    pub attempt: u64,
    pub body: Body,
    /// When the worker started reading, had the bytes, and had them ready.
    pub times: [Instant; 3],
}

/// Every file's reads in this window.
pub struct Reads {
    states: FxHashMap<(String, String), Read>,
    next: u64,
    sender: Sender<Landed>,
    landed: Receiver<Landed>,
    waker: Option<Waker>,
}

impl Default for Reads {
    fn default() -> Self {
        let (sender, landed) = channel();
        Self { states: FxHashMap::default(), next: 0, sender, landed, waker: None }
    }
}

impl Reads {
    pub(crate) fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    fn step(&mut self, sid: &str, path: &str, event: ReadEvent) -> ReadEffect {
        let key = (sid.to_owned(), path.to_owned());
        let entry = self.states.entry(key);
        let cur = match &entry {
            Entry::Occupied(e) => Some(*e.get()),
            Entry::Vacant(_) => None,
        };
        let (state, effect) = step(cur, event, self.next + 1);
        if matches!(effect, ReadEffect::Start { .. } | ReadEffect::ShowThenStart { .. }) {
            self.next += 1;
        }
        match (entry, state) {
            (Entry::Occupied(mut e), Some(s)) => {
                e.insert(s);
            }
            (Entry::Vacant(v), Some(s)) => {
                v.insert(s);
            }
            (Entry::Occupied(e), None) => {
                e.remove();
            }
            (Entry::Vacant(_), None) => {}
        }
        effect
    }

    /// `path` is wanted: the attempt to start, if a read should start now.
    pub(crate) fn ask(&mut self, sid: &str, path: &str, force: bool, loaded: bool) -> Option<u64> {
        match self.step(sid, path, ReadEvent::Asked { force, loaded }) {
            ReadEffect::Start { attempt } => Some(attempt),
            _ => None,
        }
    }

    /// What to do with a read that came back.
    pub(crate) fn land(&mut self, landed: &Landed) -> ReadEffect {
        self.step(&landed.sid, &landed.path, ReadEvent::Landed { attempt: landed.attempt })
    }

    /// What shows is outdated (a refresh that failed, a change while its session is off screen):
    /// the next ask reads.
    pub(crate) fn outdate(&mut self, sid: &str, path: &str) {
        self.step(sid, path, ReadEvent::Outdated);
    }

    /// Clears stale or in-flight read state when a non-read loader (e.g., video player) takes over
    /// or the file tab closes. Any late answer from a superseded worker lands as `ReadEffect::Drop`.
    pub fn clear(&mut self, sid: &str, path: &str) {
        self.step(sid, path, ReadEvent::Cleared);
    }

    /// `sid`'s files whose text is outdated.
    pub(crate) fn stale_in(&self, sid: &str) -> Vec<String> {
        self.states
            .iter()
            .filter(|((s, _), r)| s == sid && **r == Read::Stale)
            .map(|((_, p), _)| p.clone())
            .collect()
    }

    /// A read that couldn't start (its session's folder isn't known yet): asked again later.
    pub(crate) fn abandon(&mut self, sid: &str, path: &str) {
        self.states.insert((sid.to_owned(), path.to_owned()), Read::Stale);
    }

    pub fn running(&self, sid: &str, path: &str) -> bool {
        if !self.has_active() {
            return false;
        }
        if self.states.len() <= 32 {
            self.states
                .iter()
                .any(|((s, p), r)| s == sid && p == path && matches!(r, Read::Reading { .. }))
        } else {
            matches!(self.states.get(&(sid.to_owned(), path.to_owned())), Some(Read::Reading { .. }))
        }
    }

    /// True when any file read is currently in flight on a background worker.
    pub fn has_active(&self) -> bool {
        self.states.values().any(|r| matches!(r, Read::Reading { .. }))
    }

    pub(crate) fn running_in<'a>(&'a self, sid: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.states
            .iter()
            .filter(move |((s, _), r)| s == sid && matches!(r, Read::Reading { .. }))
            .map(|((_, p), _)| p.as_str())
    }

    pub fn stale(&self, sid: &str, path: &str) -> bool {
        self.states.get(&(sid.to_owned(), path.to_owned())) == Some(&Read::Stale)
    }

    /// A closed session's reads: their answers are dropped when they come back.
    pub fn forget_session(&mut self, sid: &str) {
        self.states.retain(|(s, _), _| s != sid);
    }

    pub(crate) fn take(&self) -> Option<Landed> {
        self.landed.try_recv().ok()
    }

    /// Reads `path` of `directory` on a worker as `attempt`; `find` is Find's query while it's
    /// open, so its matches are found there too. With no thread to read on, the read is
    /// forgotten, so the next ask tries again.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        &mut self,
        server: &Server,
        directory: &str,
        sid: &str,
        path: &str,
        attempt: u64,
        find: Option<String>,
        prior: Prior,
        image_cache: Option<Arc<rune::ImageCache>>,
        local_pdf: Option<String>,
        stage: [f32; 2],
    ) {
        let key = (sid.to_owned(), path.to_owned());
        let (server, directory, sid, path) = (server.clone(), directory.to_owned(), sid.to_owned(), path.to_owned());
        let (sender, waker) = (self.sender.clone(), self.waker.clone());
        let spawned = spawn_async("file-read", async move {
            let started = Instant::now();
            let guard = ReadGuard { sender, waker, sid, path, attempt, started, done: false };
            let payload = {
                #[cfg(not(target_arch = "wasm32"))]
                if let Some(local_path) = local_pdf {
                    super::pdf::read_verified_local(&local_path)
                } else {
                    fetch_live_file_payload(&server, &directory, &guard.path).await
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = local_pdf;
                    fetch_live_file_payload(&server, &directory, &guard.path).await
                }
            };
            let fetched = Instant::now();
            let body = Body::prepare(&guard.sid, &guard.path, payload, find, prior, image_cache, stage);
            guard.finish(body, [started, fetched, Instant::now()]);
        });
        if let Err(e) = spawned {
            opencode_kernel::diag_eprintln!("file read didn't start: {e}");
            self.states.remove(&key);
        }
    }
}

/// Delivers the completed (or failed fallback) [`Landed`] result on drop so a worker unwind never
/// leaves [`Reads`] wedged in [`Read::Reading`].
struct ReadGuard {
    sender: Sender<Landed>,
    waker: Option<Waker>,
    sid: String,
    path: String,
    attempt: u64,
    started: Instant,
    done: bool,
}

impl ReadGuard {
    fn deliver(&mut self, body: Body, times: [Instant; 3]) {
        self.done = true;
        let sid = std::mem::take(&mut self.sid);
        let path = std::mem::take(&mut self.path);
        let landed = Landed { sid, path, attempt: self.attempt, body, times };
        if self.sender.send(landed).is_ok()
            && let Some(w) = self.waker.take()
        {
            w();
        }
    }

    fn finish(mut self, body: Body, times: [Instant; 3]) {
        self.deliver(body, times);
    }
}

impl Drop for ReadGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let now = Instant::now();
        let err = WireError::new("GET", &self.path, WireKind::Other("File read interrupted".into()));
        self.deliver(Body::Failed(err), [self.started, now, now]);
    }
}
