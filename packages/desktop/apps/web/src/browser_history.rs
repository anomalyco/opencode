//! The browser's history follows the app's (`apps/desktop/src/shell/nav/history.rs`, Desktop's titlebar history): every
//! place the app goes is a browser entry with its own address (`?session=<id>`), so Back and
//! Forward, a reload and a pasted address go where a web app's would.

use std::cell::RefCell;

use opencode_desktop::{App, web_api};
use wasm_bindgen::{JsCast, prelude::*};

thread_local! {
    /// The app's history index, the place it showed (session, Settings open) and the address of
    /// the browser entry that stands for it.
    static SEEN: RefCell<Option<Seen>> = const { RefCell::new(None) };
}

struct Entry {
    state: usize,
    url: String,
}

struct Seen {
    index: usize,
    session: Option<String>,
    settings: bool,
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
    let session = web_api::active_session_id(s);
    let settings = web_api::settings_open(s);
    SEEN.with_borrow_mut(|slot| {
        if slot.as_ref().is_some_and(|v| v.index == index && v.session.as_deref() == session && v.settings == settings) {
            return;
        }
        let url = address(s);
        let Some(history) = web_sys::window().and_then(|w| w.history().ok()) else { return };
        let state = JsValue::from(index as u32);
        let Some(seen) = slot.as_mut() else {
            drop(history.replace_state_with_url(&state, "", Some(&url)));
            *slot = Some(Seen {
                index,
                session: session.map(str::to_owned),
                settings,
                entries: vec![Entry { state: index, url }],
                cursor: 0,
            });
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
        seen.session = session.map(str::to_owned);
        seen.settings = settings;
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
            let session = web_api::active_session_id(s).map(str::to_owned);
            let settings = web_api::settings_open(s);
            let url = address(s);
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
                    seen.session = session;
                    seen.settings = settings;
                } else {
                    *slot = Some(Seen {
                        index,
                        session,
                        settings,
                        entries: vec![Entry { state: index, url }],
                        cursor: 0,
                    });
                }
            });
            web_api::nav_index(s) != start
        });
    });
    window.add_event_listener_with_callback("popstate", on_pop.as_ref().unchecked_ref()).ok();
    on_pop.forget();
}

/// The page's address for where the app is: its own query (the server and flags) with the
/// session open, if any, omitting a bare `?` when the query is empty and preserving `location.hash`.
fn address(s: &App) -> String {
    let Some(location) = web_sys::window().map(|w| w.location()) else { return String::new() };
    let Ok(params) = web_sys::UrlSearchParams::new_with_str(&location.search().unwrap_or_default()) else { return String::new() };
    params.delete("session");
    params.delete("settings");
    if let Some(id) = web_api::active_session_id(s) {
        params.set("session", id);
    }
    if web_api::settings_open(s) {
        params.set("settings", "");
    }
    let path = location.pathname().unwrap_or_default();
    let query = String::from(params.to_string());
    let hash = location.hash().unwrap_or_default();
    // Exact-size: the path, optional `?query`, and preserved `#hash`, in one allocation.
    if query.is_empty() {
        [path.as_str(), hash.as_str()].concat()
    } else {
        [path.as_str(), "?", query.as_str(), hash.as_str()].concat()
    }
}
