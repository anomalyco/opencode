//! Browse beyond the launch index without loading every session at startup.
//! Each visible server has its own cursor. Changing scope drops pending reads.
use opencode_kit::client::{SESSION_INDEX_LIMIT, Server};
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use opencode_search::query::upsert_latest;
use rune::Latest;

use crate::{SwitcherHost, SwitcherMode, encode};

type Page = (Vec<SessionInfo>, Option<String>);

enum State {
    Ready(String),
    Loading(String),
    Failed(String),
    Done,
}

pub(crate) struct History {
    server: ServerKey,
    client: Server,
    fetch: Latest<Option<Page>>,
    state: State,
}

impl History {
    fn request(&mut self) {
        let (State::Ready(path) | State::Failed(path)) = &self.state else { return };
        let client = self.client.clone();
        self.fetch.request(path.clone(), move |path: String| {
            client.get_json_with(&path, SessionInfo::parse_sessions_page_bytes).ok()
        });
        self.state = State::Loading(path.clone());
    }
}

pub(crate) fn start(host: &mut dyn SwitcherHost) {
    if host.switcher().mode != SwitcherMode::Sessions || !host.project_filter_enabled() { return; }
    let Some(client) = host.live_server() else { return };
    let sw = host.switcher();
    let own = (host.active_server(), client, host.sessions().len());
    let others = sw.remotes.iter().map(|r| (r.server.clone(), r.conn.clone(), r.base_known.len()));
    let mut history = Vec::new();
    for (server, client, count) in std::iter::once(own).chain(others) {
        let path = match sw.filter.as_deref() {
            Some(f) if f.server != server => continue,
            Some(f) => format!("/api/session?parentID=null&archived=false&order=desc&limit={SESSION_INDEX_LIMIT}&project={}", encode(&f.id)),
            None if count < SESSION_INDEX_LIMIT && server == host.active_server() => continue,
            None => opencode_kit::client::SESSION_INDEX_PATH.to_owned(),
        };
        let mut source = History {
            server, client, state: State::Ready(path),
            fetch: host.waker().map_or_else(Latest::default, Latest::new),
        };
        source.request();
        history.push(source);
    }
    host.switcher_mut().history = history;
}

pub(crate) fn more(host: &mut dyn SwitcherHost) {
    let sw = host.switcher_mut();
    for source in &mut sw.history {
        source.request();
    }
    sw.matches_cache.get_mut().clear();
}

pub(crate) fn label(history: &[History]) -> Option<&'static str> {
    if history.iter().any(|h| matches!(h.state, State::Loading(_))) {
        return Some(opencode_i18n::t!("common.loading"));
    }
    if history.iter().any(|h| matches!(h.state, State::Failed(_))) {
        return Some(opencode_i18n::t!("common.retry"));
    }
    history.iter().any(|h| matches!(h.state, State::Ready(_))).then(|| opencode_i18n::t!("common.loadMore"))
}

pub(crate) fn poll(host: &mut dyn SwitcherHost) -> bool {
    let mut changed = false;
    for i in 0..host.switcher().history.len() {
        let Some(reply) = host.switcher().history[i].fetch.take() else { continue };
        changed = true;
        let own = host.active_server();
        let sw = host.switcher_mut();
        let source = &mut sw.history[i];
        let State::Loading(path) = &source.state else { continue };
        sw.loaded_rev = sw.loaded_rev.wrapping_add(1);
        let Some((sessions, next)) = reply else {
            source.state = State::Failed(path.clone());
            continue;
        };
        // The server can return a cursor even after a short final page.
        source.state = next.filter(|_| sessions.len() >= SESSION_INDEX_LIMIT).map_or(State::Done, |cursor| {
            State::Ready(format!("/api/session?cursor={}&limit={SESSION_INDEX_LIMIT}", encode(&cursor)))
        });
        if source.server == own {
            let extra = sessions.into_iter().filter(|s| host.session(&s.id).is_none()).collect::<Vec<_>>();
            upsert_latest(&mut host.switcher_mut().loaded, extra, |a, b| a.id == b.id, |s| s.updated);
        } else if let Some(remote) = sw.remotes.iter_mut().find(|r| r.server == source.server) {
            let extra = sessions.into_iter().filter(|s| remote.session(&s.id).is_none()).collect::<Vec<_>>();
            upsert_latest(&mut remote.extra_known, extra, |a, b| a.id == b.id, |s| s.updated);
        }
    }
    changed
}