//! Provenance of resident transcripts. A SQLite copy or speculative page is readable, but
//! cannot replace the first explicit server read (including its media capabilities).
use std::collections::HashMap;

#[derive(Clone, Copy, Default)]
enum Origin { #[default] Preview, Server }
enum Event { Preview, ServerRead }

fn step(origin: &mut Origin, event: Event) {
    *origin = match event { Event::Preview => Origin::Preview, Event::ServerRead => Origin::Server };
}

#[derive(Default)]
pub(crate) struct Transcripts(HashMap<String, Origin>);

impl Transcripts {
    pub(crate) fn live(&self, id: &str) -> bool { matches!(self.0.get(id), Some(Origin::Server)) }
    pub(crate) fn preview(&mut self, id: &str) { step(self.0.entry(id.to_owned()).or_default(), Event::Preview); }
    pub(crate) fn server_read(&mut self, id: &str) { step(self.0.entry(id.to_owned()).or_default(), Event::ServerRead); }
    pub(super) fn clear(&mut self) { self.0.clear(); }
    pub(super) fn retain(&mut self, keep: &dyn Fn(&str) -> bool) { self.0.retain(|id, _| keep(id)); }
    pub(super) fn forget(&mut self, id: &str) { self.0.remove(id); }
}
