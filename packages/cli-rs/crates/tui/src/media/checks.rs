//! Whether the files a reply names exist (`createSessionGallery`'s checks, `serverFileExists`): one check per file
//! at a time, a file found stays found, and a check that fails without an answer is retried after a delay that
//! doubles up to a minute.

use opencode_api::generated::{FileListInput, FileNotFoundError, FileSystemEntryType, LocationQueryInput, LocationRef};
use opencode_util::path::Flavor;

use super::model::location_path;
use crate::prelude::*;

const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// A check that failed this many times in a row stops, until a reader asks again: about ten minutes of retries.
const RETRIES: u32 = 12;

#[derive(Default)]
pub(crate) struct Check {
    found: bool,
    running: bool,
    /// Asked while running: check once more if this one finds nothing, as when a reply plans an output a later step
    /// renders.
    again: bool,
    failures: u32,
    retrying: bool,
    /// Paused after failing without an answer: any reader's next ask starts it again, even one that asked before.
    stopped: bool,
    waiters: Vec<Waiter>,
}

/// Runs once a check finds its file.
type Waiter = Weak<dyn Fn(&Tui)>;

/// Whether `file` exists, as far as is known. Unless found, an ask by a reader that has not asked before starts a
/// check, and `waiter` runs once it finds the file or fails.
pub fn exists(
    tui: &Tui,
    file: &str,
    location: &LocationRef,
    asked: &RefCell<std::collections::HashSet<String>>,
    waiter: &Rc<dyn Fn(&Tui)>,
) -> bool {
    let mut checks = tui.media.checks.borrow_mut();
    let check = checks.entry(file.to_owned()).or_default();
    if check.found {
        return true;
    }
    if !asked.borrow_mut().insert(file.to_owned()) && !(check.stopped && !check.running && !check.retrying) {
        return false;
    }
    check.waiters.retain(|waiter| waiter.strong_count() > 0);
    if !check.waiters.iter().any(|known| std::ptr::addr_eq(known.as_ptr(), Rc::as_ptr(waiter))) {
        check.waiters.push(Rc::downgrade(waiter));
    }
    if check.running {
        check.again = true;
    } else if !check.retrying {
        drop(checks);
        start(tui, file.to_owned(), location.clone());
    }
    false
}

/// How many files the checks have found, which only grows.
pub fn found_count(tui: &Tui) -> usize {
    tui.media.checks.borrow().values().filter(|check| check.found).count()
}

/// The files the checks have found.
pub(crate) fn found_files(tui: &Tui) -> std::collections::HashSet<String> {
    tui.media.checks.borrow().iter().filter(|(_, check)| check.found).map(|(file, _)| file.clone()).collect()
}

/// Notes whether `file` exists, as a check elsewhere found.
pub(crate) fn note(tui: &Tui, file: String, found: bool) {
    tui.media.checks.borrow_mut().entry(file).or_default().found |= found;
}

/// Whether a check has answered for `file`: it exists, or the last check found it missing.
pub(crate) fn known(tui: &Tui, file: &str) -> bool {
    let checks = tui.media.checks.borrow();
    checks.get(file).is_some_and(|check| check.found || !(check.running || check.retrying || check.stopped))
}

/// Whether `file` is known to exist, without asking.
pub fn found(tui: &Tui, file: &str) -> bool {
    tui.media.checks.borrow().get(file).is_some_and(|check| check.found)
}

fn start(tui: &Tui, file: String, location: LocationRef) {
    if let Some(check) = tui.media.checks.borrow_mut().get_mut(&file) {
        check.running = true;
        check.again = false;
        check.stopped = false;
    }
    let (client, local) = (tui.data.client().clone(), tui.startup.args.local);
    let (path, place) = (file.clone(), location.clone());
    let weak = tui.weak();
    tui.app.spawn(server_file_exists(client, path, place, local), move |_, result| {
        let Some(tui) = weak.upgrade() else { return };
        finish(&tui, file, location, result);
    });
}

fn finish(tui: &Rc<Tui>, file: String, location: LocationRef, result: Result<bool, String>) {
    let mut checks = tui.media.checks.borrow_mut();
    let Some(check) = checks.get_mut(&file) else { return };
    check.running = false;
    match result {
        Ok(true) => check.found = true,
        Ok(false) if check.again => {
            drop(checks);
            return start(tui, file, location);
        }
        Ok(false) => {}
        // No reader is left to show the file, or the server has not answered for long: stop until one asks again.
        Err(_) if check.failures >= RETRIES || check.waiters.iter().all(|waiter| waiter.strong_count() == 0) => {
            check.failures = 0;
            check.stopped = true;
        }
        Err(_) => {
            let delay = RETRY_FIRST.saturating_mul(2u32.saturating_pow(check.failures)).min(RETRY_MAX);
            check.failures += 1;
            check.retrying = true;
            let (weak, file, location) = (tui.weak(), file.clone(), location.clone());
            tui.app.set_timeout(delay, move |_| {
                let Some(tui) = weak.upgrade() else { return };
                if let Some(check) = tui.media.checks.borrow_mut().get_mut(&file) {
                    check.retrying = false;
                }
                start(&tui, file, location);
            });
        }
    }
    let waiters: Vec<_> = check.waiters.iter().filter_map(Weak::upgrade).collect();
    let found = check.found;
    drop(checks);
    *tui.media.has_media.borrow_mut() = None;
    if found {
        for waiter in waiters {
            waiter(tui);
        }
    }
}

/// `serverFileExists`: a local server's file is checked here; a remote server is asked for a listing of its
/// directory, and only inside `location`, the only place this terminal could read it from.
pub(super) async fn server_file_exists(
    client: opencode_api::client::Client,
    file: String,
    location: LocationRef,
    local: bool,
) -> Result<bool, String> {
    if local {
        return Ok(tokio::fs::metadata(&file).await.is_ok_and(|info| info.is_file()));
    }
    let Some(relative) = location_path(&file, &location.directory.0) else { return Ok(false) };
    let (directory, name) = match relative.rsplit_once('/') {
        Some((directory, name)) => (directory.to_owned(), name.to_owned()),
        None => (".".to_owned(), relative),
    };
    let input = FileListInput {
        location: Some(LocationQueryInput { directory: Some(location.directory.0.clone()) }),
        path: Some(directory),
    };
    let flavor = Flavor::of(&location.directory.0);
    match client.file_list(&input).await {
        Ok(listing) => Ok(listing
            .data
            .iter()
            .any(|entry| entry.r#type == FileSystemEntryType::File && flavor.basename(&entry.path.0) == name)),
        // A missing directory holds no file; another failure leaves the answer unknown.
        Err(error) if error.declared().is_some_and(|declared| declared.is::<FileNotFoundError>()) => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}
