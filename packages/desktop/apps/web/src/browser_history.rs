//! The browser's history follows the app's (`apps/desktop/src/shell/nav/history.rs`, Desktop's titlebar history): every
//! place the app goes is a browser entry with its own address, the web app's routes under the
//! page's mount (`/server/<base64 server>/session/<id>`, `/settings`, `/automations`,
//! `/new-session`), so Back and Forward, a reload and a pasted address go where a web app's would.
//! An older address's `?session=<id>` or `?settings` opens that place, then gives way to its route.

use std::cell::RefCell;

use opencode_desktop::{App, web_api, web_api::Page};
use wasm_bindgen::{JsCast, prelude::*};

thread_local! {
    /// The app's history index, the place it showed and the address of the browser entry that
    /// stands for it.
    static SEEN: RefCell<Option<Seen>> = const { RefCell::new(None) };
}

struct Entry {
    state: usize,
    url: String,
}

/// [`Page`], owned, so a poll can tell whether the app moved without building an address.
#[derive(PartialEq, Eq)]
enum Place {
    Home,
    Settings,
    Automations,
    NewSession,
    Session { server: String, id: String },
}

impl Place {
    fn of(page: Page<'_>) -> Place {
        match page {
            Page::Home => Place::Home,
            Page::Settings => Place::Settings,
            Page::Automations => Place::Automations,
            Page::NewSession => Place::NewSession,
            Page::Session { server, id } => Place::Session { server: server.to_owned(), id: id.to_owned() },
        }
    }

    fn is(&self, page: Page<'_>) -> bool {
        match (self, page) {
            (Place::Home, Page::Home)
            | (Place::Settings, Page::Settings)
            | (Place::Automations, Page::Automations)
            | (Place::NewSession, Page::NewSession) => true,
            (Place::Session { server, id }, Page::Session { server: s, id: i }) => server == s && id == i,
            _ => false,
        }
    }
}

struct Seen {
    index: usize,
    place: Place,
    entries: Vec<Entry>,
    cursor: usize,
}

/// Finds the tracked browser history entry matching `(state, url)` closest to `cursor`.
fn find_entry(entries: &[Entry], cursor: usize, state: usize, url: &str) -> Option<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.state == state && e.url == url)
        .min_by_key(|(pos, _)| pos.abs_diff(cursor))
        .map(|(pos, _)| pos)
}

/// After each poll: a move the app made since becomes the browser's too. A new place is a new
/// entry; Back and Forward from the app's own keys move the browser's entry with them. A poll
/// that finds the app where it was reads nothing of the page.
pub(crate) fn sync(s: &App) {
    let index = web_api::nav_index(s);
    let page = web_api::page(s);
    SEEN.with_borrow_mut(|slot| {
        if slot.as_ref().is_some_and(|v| v.index == index && v.place.is(page)) {
            return;
        }
        let url = address(page);
        let Some(history) = web_sys::window().and_then(|w| w.history().ok()) else { return };
        let state = JsValue::from(index as u32);
        let Some(seen) = slot.as_mut() else {
            drop(history.replace_state_with_url(&state, "", Some(&url)));
            *slot = Some(Seen { index, place: Place::of(page), entries: vec![Entry { state: index, url }], cursor: 0 });
            return;
        };
        if let Some(pos) = find_entry(&seen.entries, seen.cursor, index, &url) {
            if pos != seen.cursor {
                drop(history.go_with_delta(pos as i32 - seen.cursor as i32));
                seen.cursor = pos;
            }
        } else if seen.entries[seen.cursor].url != url {
            if index > seen.entries[seen.cursor].state {
                seen.entries.truncate(seen.cursor + 1);
                seen.entries.push(Entry { state: index, url });
                seen.cursor = seen.entries.len() - 1;
                drop(history.push_state_with_url(&state, "", Some(&seen.entries[seen.cursor].url)));
            } else {
                seen.entries.truncate(seen.cursor + 1);
                seen.entries[seen.cursor] = Entry { state: index, url };
                drop(history.replace_state_with_url(&state, "", Some(&seen.entries[seen.cursor].url)));
            }
        }
        seen.index = index;
        seen.place = Place::of(page);
    });
}

/// The browser's Back and Forward step the app through its own history to the entry's place.
pub(crate) fn listen(handle: rune::AppHandle<App>) {
    let Some(window) = web_sys::window() else { return };
    let on_pop = Closure::<dyn FnMut(web_sys::PopStateEvent)>::new(move |event: web_sys::PopStateEvent| {
        let Some(target) = event.state().as_f64().map(|i| i as usize) else { return };
        handle.update_if(move |s, tx| {
            let start = web_api::nav_index(s);
            while web_api::nav_index(s) != target && web_api::navigate(s, target > web_api::nav_index(s), tx) {}
            // The browser is on that entry already.
            let index = web_api::nav_index(s);
            let page = web_api::page(s);
            let url = address(page);
            SEEN.with_borrow_mut(|slot| {
                if let Some(seen) = slot.as_mut() {
                    if let Some(pos) = find_entry(&seen.entries, seen.cursor, target, &url)
                        .or_else(|| find_entry(&seen.entries, seen.cursor, index, &url))
                        .or_else(|| {
                            seen.entries
                                .iter()
                                .enumerate()
                                .filter(|(_, e)| e.state == target)
                                .min_by_key(|(pos, _)| pos.abs_diff(seen.cursor))
                                .map(|(pos, _)| pos)
                        })
                    {
                        seen.cursor = pos;
                    } else {
                        seen.entries = vec![Entry { state: index, url }];
                        seen.cursor = 0;
                    }
                    seen.index = index;
                    seen.place = Place::of(page);
                } else {
                    *slot = Some(Seen { index, place: Place::of(page), entries: vec![Entry { state: index, url }], cursor: 0 });
                }
            });
            web_api::nav_index(s) != start
        });
    });
    window.add_event_listener_with_callback("popstate", on_pop.as_ref().unchecked_ref()).ok();
    on_pop.forget();
}

/// The page's mount: the path of the document's base, which `boot.js` pins to the folder it
/// loaded from (`/`, or `/rune/` behind a proxy), so it holds on any route.
pub(crate) fn mount() -> String {
    let Some(window) = web_sys::window() else { return "/".to_owned() };
    let origin = window.location().origin().unwrap_or_default();
    let base = window.document().and_then(|d| d.base_uri().ok().flatten()).unwrap_or_default();
    let path = base.strip_prefix(origin.as_str()).unwrap_or("/");
    let path = path.split(['?', '#']).next().unwrap_or_default();
    // The folder: a base that names a file (`/index.html`) mounts beside it.
    match path.rfind('/') {
        Some(end) => path[..=end].to_owned(),
        None => "/".to_owned(),
    }
}

/// The page's address for `page`: its route under the mount, with the page's own query (the
/// server and flags, less an older address's `session` and `settings`), omitting a bare `?` when
/// the query is empty and preserving `location.hash`.
fn address(page: Page<'_>) -> String {
    let Some(location) = web_sys::window().map(|w| w.location()) else { return String::new() };
    let Ok(params) = web_sys::UrlSearchParams::new_with_str(&location.search().unwrap_or_default()) else { return String::new() };
    params.delete("session");
    params.delete("settings");
    let mount = mount();
    let route = page.path();
    let query = String::from(params.to_string());
    let hash = location.hash().unwrap_or_default();
    if query.is_empty() {
        [mount.as_str(), route.as_str(), hash.as_str()].concat()
    } else {
        [mount.as_str(), route.as_str(), "?", query.as_str(), hash.as_str()].concat()
    }
}
