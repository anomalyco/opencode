use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::common::*;
use crate::fold_oracle::quiet;
use crate::review_fixes::{id, session};
use opencode_store::{Data, Options};
use opencode_util::rng::SplitMix64;
use serde_json::{Value, json};

/// Where sessions run; the server answers for the last that it is gone, as for a removed worktree.
const PLACES: [&str; 3] = ["/project", "/worktree", "/removed"];

#[derive(Default)]
struct Server {
    /// Each session's parent and place; 0 is the root.
    sessions: BTreeMap<u64, (Option<u64>, usize)>,
    /// The session of each waiting permission request.
    asks: BTreeMap<u64, u64>,
    /// What a read is answered with: before the change whose event is on its way.
    answered: BTreeMap<u64, u64>,
}

impl Server {
    fn info(&self, n: u64) -> Value {
        let (parent, place) = self.sessions[&n];
        let mut info = session(&format!("ses_{n}"), parent.map(|n| format!("ses_{n}")).as_deref(), 0.0);
        info["location"]["directory"] = PLACES[place].into();
        info
    }

    fn answer(&self, req: &Req) -> Reply {
        let gone =
            |tag: &str, key: &str, value: Value| Reply::Json(404, json!({ "_tag": tag, key: value, "message": "" }));
        if let Some(at) = req.param("location[directory]").filter(|_| req.path == "/api/permission/request") {
            if at == PLACES[2] {
                return gone("LocationNotFoundError", "location", json!({ "directory": at }));
            }
            let here = self.answered.iter().filter(|(_, n)| self.sessions.get(n).is_none_or(|s| PLACES[s.1] == at));
            let data: Vec<Value> = here.map(|(ask, n)| request(*ask, *n)).collect();
            return ok(json!({ "location": { "directory": at }, "data": data }));
        }
        if let Some(parent) = req.param("parentID") {
            let children = self.sessions.iter().filter(|(_, (of, _))| of.is_some_and(|n| format!("ses_{n}") == parent));
            return ok(json!({ "data": children.map(|(n, _)| self.info(*n)).collect::<Vec<_>>(), "cursor": {} }));
        }
        match req.path.strip_prefix("/api/session/ses_").and_then(|n| n.parse().ok()) {
            Some(n) if self.sessions.contains_key(&n) => ok(json!({ "data": self.info(n) })),
            Some(n) => gone("SessionNotFoundError", "sessionID", format!("ses_{n}").into()),
            None => Reply::Text(500, "not modelled".into()),
        }
    }
}

fn request(ask: u64, n: u64) -> Value {
    json!({ "id": format!("per_{ask}"), "sessionID": format!("ses_{n}"), "action": "bash", "resources": [] })
}

/// Opens the root as its view does: its family, and what waits where the family runs.
fn look(data: &Data) {
    drop(data.session_sync(&id("ses_0"), true));
    for location in data.read(|state| state.session_locations(state.family("ses_0"))) {
        drop(data.permission_sync(&location));
    }
}

/// Runs the tree, connection drops and events of `seed` beside `finished` idle subagents. Each event arrives while the
/// view reads, and the reads answer without it. Once open and connected, the view shows the server's requests and
/// subagents. Returns the requests sent.
async fn run(seed: u64, finished: u64) -> Vec<String> {
    let mut rng = SplitMix64(seed);
    let (server, log) = (Arc::new(Mutex::new(Server::default())), Log::<String>::default());
    let (shared, requests) = (server.clone(), log.clone());
    let answer = handler(move |req| {
        requests.push(format!("{} {:?}", req.path, req.query));
        std::future::ready(shared.lock().unwrap().answer(&req))
    });
    let data = data(answer, Options::default());
    data.on_error(|_| {});
    // The root, a subagent at each place, then subagents of any of them, which run where their parent does.
    server.lock().unwrap().sessions.extend([(0, (None, 0)), (1, (Some(0), 0)), (2, (Some(0), 1)), (3, (Some(0), 2))]);
    for n in 4..10 {
        let (parent, sessions) = (rng.below(n), &mut server.lock().unwrap().sessions);
        sessions.insert(n, (Some(parent), sessions[&parent].1));
    }
    server.lock().unwrap().sessions.extend((0..finished).map(|n| (100 + n, (Some(0), n as usize % 3))));
    let (mut online, mut connected, mut opened) = (false, false, false);
    for step in 0..60 {
        let (n, op, link) = (rng.below(10), rng.below(6), rng.below(5));
        online &= link != 0;
        let reconnect = link == 1 && !online;
        (online, connected) = (online || reconnect, connected || reconnect);
        let change = {
            let Server { sessions, asks, answered } = &mut *server.lock().unwrap();
            *answered = asks.clone();
            let leaf = n > 3 && sessions.values().all(|(parent, _)| *parent != Some(n));
            let change = match (op, sessions.get(&n).map(|(_, place)| *place)) {
                (0..3, Some(place @ 0..2)) => {
                    asks.insert(step, n);
                    Some(("permission.asked", place, request(step, n)))
                }
                (3, _) => asks.pop_first().map(|(ask, n)| {
                    let reply = json!({ "sessionID": format!("ses_{n}"), "requestID": format!("per_{ask}") });
                    ("permission.replied", sessions[&n].1, reply)
                }),
                // Before its first connection the store reads no session again (as TS), so deletions wait for it.
                (4, Some(place)) if leaf && connected => {
                    sessions.remove(&n);
                    asks.retain(|_, of| *of != n);
                    Some(("session.deleted", place, json!({ "sessionID": format!("ses_{n}") })))
                }
                _ => None,
            };
            // What changes while the connection is down is never heard, so reads must see it.
            if !online {
                *answered = asks.clone();
            }
            change
        };
        if reconnect {
            emit(&data, json!({ "id": format!("evt_c{step}"), "type": "server.connected", "data": {} }));
        }
        opened |= rng.below(4) == 0;
        if opened {
            look(&data);
        }
        if let Some((kind, place, mut body)) = change.filter(|_| online) {
            body["reply"] = "once".into();
            let (durable, at) = (json!({ "aggregateID": body["sessionID"], "seq": step, "version": 1 }), PLACES[place]);
            emit(
                &data,
                json!({ "id": format!("evt_{step}"), "created": step, "type": kind, "durable": durable,
                "location": { "directory": at }, "data": body }),
            );
        }
        quiet(&data, &log).await;
        let asks = server.lock().unwrap().asks.clone();
        server.lock().unwrap().answered = asks;
        if !opened {
            continue;
        }
        for _ in 0..2 {
            look(&data);
            quiet(&data, &log).await;
        }
        if !online {
            continue;
        }
        let server = server.lock().unwrap();
        let of = |n: u64| -> Vec<String> {
            server.asks.iter().filter(|(_, of)| **of == n).map(|(ask, _)| format!("per_{ask}")).collect()
        };
        let want: BTreeMap<String, Vec<String>> = (server.sessions.iter())
            .map(|(n, (parent, _))| (format!("ses_{n}"), of(*n), *parent == Some(0)))
            .filter(|(_, asks, child)| *child || !asks.is_empty())
            .map(|(id, asks, _)| (id, asks))
            .collect();
        let shown: BTreeMap<String, Vec<String>> = data.read(|state| {
            let child = |id: &str| state.session(id).unwrap().parent_id == Some(self::id("ses_0"));
            let asks = |id: &str| state.permissions(id).iter().map(|ask| ask.id.0.clone()).collect::<Vec<_>>();
            let family = state.family("ses_0").iter().map(|id| (id.0.clone(), asks(id.as_str())));
            family.filter(|(id, asks)| child(id) || !asks.is_empty()).collect()
        });
        assert_eq!(shown, want, "seed {seed}, step {step}, {finished} finished");
    }
    log.get()
}

#[tokio::test(flavor = "local")]
async fn a_tree_shows_what_waits_in_it_and_finished_subagents_cost_no_request() {
    for seed in 0..60 {
        assert_eq!(run(seed, 0).await, run(seed, 150).await, "seed {seed}");
    }
}
