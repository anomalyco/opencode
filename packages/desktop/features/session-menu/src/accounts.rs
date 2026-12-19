//! The `Account >` submenu: which of a provider's saved accounts this one session runs on
//! (`POST /api/experimental/session/:id/credential`, `experimental.session_credential`), so two
//! chats can sit on two keys of the same provider at once. A session pins one account per
//! integration; an integration without a pin follows its active account.
//!
//! The pins live on the server, so this window reads them once per session the first time one of
//! its menus opens (`ensure`) and keeps what it wrote (`run`) until the session is forgotten.

use std::collections::{HashMap, HashSet};

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::popup::{self, Menu};

use crate::Line;
use crate::host::{SessionMenuHost, on_server};

/// Item ID prefix: `account:<integration>:<credential>`, the credential empty to clear the pin.
/// Credential IDs are `cred_…`, so the integration keeps whatever is left of the last colon.
const ITEM_PREFIX: &str = "account:";

/// Sessions whose pins this window keeps. A cold start past the cap is cheaper than tracking use
/// order: menus read one session at a time.
const MAX_SESSIONS: usize = 64;

pub type AccountTarget = (ServerKey, String);

/// What this window knows of one session's pinned accounts.
enum Pins {
    /// Asked the server, no answer yet: the menu marks no account until it arrives.
    Asking,
    /// The pins as of the last answer or write, `(integration, credential)`.
    Known(Vec<(String, String)>),
}

#[derive(Default)]
pub struct Accounts(HashMap<AccountTarget, Pins>);

enum Event<'a> {
    /// A menu opened on a session whose pins are unread.
    Ask,
    /// The server answered the read.
    Read(Vec<(String, String)>),
    /// The read or a write failed: forget the session so the next menu asks again.
    Failed,
    /// This window pinned `integration` to `credential` (`None` clears it).
    Pinned { integration: &'a str, credential: Option<&'a str> },
}

impl Accounts {
    /// Matched in place, as a menu builds: at most [`MAX_SESSIONS`] sessions are kept, so no key
    /// is built for the lookup.
    fn entry(&self, server: &ServerKey, id: &str) -> Option<&Pins> {
        self.0.iter().find(|((s, i), _)| s == server && i == id).map(|(_, pins)| pins)
    }

    /// The account `integration` is pinned to in `(server, id)`, as far as this window knows.
    /// `None` both while the pins are unread and when the integration follows its active account:
    /// [`Accounts::known`] tells those apart.
    fn pinned(&self, server: &ServerKey, id: &str, integration: &str) -> Option<&str> {
        match self.entry(server, id)? {
            Pins::Asking => None,
            Pins::Known(pins) => pins.iter().find(|(i, _)| i == integration).map(|(_, c)| c.as_str()),
        }
    }

    /// Whether `(server, id)`'s pins have arrived, so the menu can mark one account.
    fn known(&self, server: &ServerKey, id: &str) -> bool {
        matches!(self.entry(server, id), Some(Pins::Known(_)))
    }

    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let cap = self.0.capacity();
        let mut total = if cap == 0 {
            0
        } else {
            let raw = cap.saturating_mul(8).saturating_add(6).saturating_div(7).max(4);
            raw.checked_next_power_of_two()
                .unwrap_or(raw)
                .saturating_mul(size_of::<(AccountTarget, Pins)>().saturating_add(1))
                .saturating_add(16)
        };
        for ((server, session), pins) in &self.0 {
            total = total
                .saturating_add(crate::bytes::server_key_bytes(server, seen_bytes))
                .saturating_add(session.capacity());
            if let Pins::Known(pins) = pins {
                total = total.saturating_add(pins.capacity().saturating_mul(size_of::<(String, String)>()));
                for (integration, credential) in pins {
                    total = total.saturating_add(integration.capacity()).saturating_add(credential.capacity());
                }
            }
        }
        total
    }

    /// A read that lands after this window pinned an account is dropped (the state left `Asking`),
    /// so the menu never falls back to what the server said before the write.
    fn step(&mut self, target: &AccountTarget, event: Event<'_>) -> bool {
        // A write is what this window knows now, whatever state the read was in.
        if let Event::Pinned { integration, credential } = event {
            let mut pins = match self.0.remove(target) {
                Some(Pins::Known(pins)) => pins,
                _ => Vec::new(),
            };
            pins.retain(|(i, _)| i != integration);
            if let Some(credential) = credential {
                pins.push((integration.to_owned(), credential.to_owned()));
            }
            self.0.insert(target.clone(), Pins::Known(pins));
            return true;
        }
        match (self.0.get(target), event) {
            (None, Event::Ask) => {
                if self.0.len() >= MAX_SESSIONS {
                    self.0.clear();
                    self.0.shrink_to(MAX_SESSIONS);
                }
                self.0.insert(target.clone(), Pins::Asking);
            }
            (Some(Pins::Asking), Event::Read(pins)) => {
                self.0.insert(target.clone(), Pins::Known(pins));
            }
            (Some(_), Event::Failed) => {
                self.0.remove(target);
                self.0.shrink_to(MAX_SESSIONS);
            }
            _ => return false,
        }
        true
    }
}

/// Builds the `Account >` submenu for `(server, id)`: each integration with more than one saved
/// account lists its accounts, then the row that puts the integration back on its active one.
pub fn submenu(host: &dyn SessionMenuHost, server: &ServerKey, id: &str) -> Option<Line> {
    let groups = host.session_account_groups(server, id);
    if groups.is_empty() {
        return None;
    }
    let known = host.menus().accounts.known(server, id);
    // One integration needs no group headings: its accounts are the whole submenu.
    let headed = groups.len() > 1;
    let mut sub = Menu::new(t!("rune.session.account")).min_width(200.0);
    for group in &groups {
        if headed {
            sub = sub.group(group.name.clone());
        }
        let pinned = host.menus().accounts.pinned(server, id, &group.integration);
        for (credential, label) in &group.accounts {
            sub = sub.item(
                popup::Item::new(format!("{ITEM_PREFIX}{}:{credential}", group.integration), label.clone())
                    .radio(known && pinned == Some(credential.as_str())),
            );
        }
        sub = sub.item(
            popup::Item::new(format!("{ITEM_PREFIX}{}:", group.integration), t!("rune.session.account.active"))
                .radio(known && pinned.is_none()),
        );
    }
    Some(Line::Sub { id: "account-menu".into(), title: t!("rune.session.account").into(), menu: sub })
}

/// Reads `(server, id)`'s pins the first time one of its menus opens.
pub(crate) fn ensure(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str) {
    if id.is_empty() || !host.prepare_session_accounts(server, id) {
        return;
    }
    let target = (server.clone(), id.to_owned());
    if !host.menus_mut().accounts.step(&target, Event::Ask) {
        return;
    }
    let client = on_server(host, server, |h| h.live_server().cloned()).flatten();
    let (Some(client), Some(deliver)) = (client, host.deliverer()) else {
        host.menus_mut().accounts.step(&target, Event::Failed);
        return;
    };
    let job = target.clone();
    let spawned = opencode_kit::async_task::spawn_async("session-accounts", async move {
        let answer = client.session_credentials(&job.1).await;
        deliver(Box::new(move |h, _| {
            let event = match answer {
                Ok(pins) => Event::Read(pins),
                Err(_) => Event::Failed,
            };
            h.menus_mut().accounts.step(&job, event);
        }));
    });
    if spawned.is_err() {
        host.menus_mut().accounts.step(&target, Event::Failed);
    }
}

/// Runs an `account:…` row: pins `(server, id)` to that account, or clears the pin. The menu
/// shows the new pin at once; a refusal puts the row back to what the server says.
pub fn run(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str, item: &str) -> bool {
    let Some((integration, credential)) = item.strip_prefix(ITEM_PREFIX).and_then(|row| row.rsplit_once(':')) else {
        return false;
    };
    let credential = (!credential.is_empty()).then_some(credential);
    // Unread pins also read as "no pin", so the row that clears one still goes to the server until
    // the read has landed.
    if host.menus().accounts.known(server, id) && host.menus().accounts.pinned(server, id, integration) == credential {
        return true;
    }
    let target = (server.clone(), id.to_owned());
    host.menus_mut().accounts.step(&target, Event::Pinned { integration, credential });
    let client = on_server(host, server, |h| h.live_server().cloned()).flatten();
    let (Some(client), Some(deliver)) = (client, host.deliverer()) else {
        return refused(host, &target, t!("rune.session.account.offline").to_owned());
    };
    let job = target.clone();
    let integration = integration.to_owned();
    let credential = credential.map(str::to_owned);
    let spawned = opencode_kit::async_task::spawn_async("session-account-pin", async move {
        let answer = client.session_switch_credential(&job.1, &integration, credential.as_deref()).await;
        deliver(Box::new(move |h, _| {
            if let Err(e) = answer {
                refused(h, &job, e);
            }
        }));
    });
    if let Err(e) = spawned {
        return refused(host, &target, e.to_string());
    }
    true
}

/// The server would not take the pin: forget what this window assumed and say why.
fn refused(host: &mut dyn SessionMenuHost, target: &AccountTarget, reason: String) -> bool {
    host.menus_mut().accounts.step(target, Event::Failed);
    host.toast_fail(t!("rune.session.account.failed"), &reason);
    true
}
