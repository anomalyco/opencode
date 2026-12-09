//! Off-thread module precompilation for speculative dormant plugin wakes (`Wait::Next` and
//! `Wait::Idle`). For `Origin::Embedded`, uses `compile_lazy()` to warm the entry module
//! off-thread while non-entry `.psbc` modules decode on first `require()`; for disk plugins,
//! compiles JS off-thread so `dormant::poll` never stalls frames inside `poll.plugins.media_req`.
//!
//! State lives behind `RefCell` inside `Dormant` and is accessed via `Tracked::untracked` so
//! worker completion never invalidates `Tracked<PluginHost>` before the plugin actually wakes.

use std::time::Duration;

use crate::App;
use crate::plugin_host::Origin;

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::time::Duration;

    use rune::Tx;
    use rune::time::Instant;
    use rune_psychoscript::Compiled;

    use super::super::app_half::{self, OriginKey};
    use super::super::lifecycle;
    use crate::App;
    use crate::plugin_host::{Life, Origin, tasks};

    /// Cap concurrent off-thread dormant precompiles so the 4-worker `tasks` pool stays free for I/O.
    const MAX_IN_FLIGHT: usize = 2;
    /// Maximum wait for a `Wait::Next` precompile before falling back to lazy sync start, so 30 s
    /// network/health jobs sharing `tasks::run` cannot starve hover/surface wakes.
    const NEXT_WAIT_TIMEOUT: Duration = Duration::from_millis(100);

    struct FinishOnDrop<F: FnOnce(Option<Compiled>)>(Option<F>);
    impl<F: FnOnce(Option<Compiled>)> Drop for FinishOnDrop<F> {
        fn drop(&mut self) {
            if let Some(f) = self.0.take() {
                f(None);
            }
        }
    }

    enum State {
        InFlight { token: u64, started: Instant },
        Ready(OriginKey, Compiled),
        Failed,
    }

    #[derive(Default)]
    pub(in crate::plugin_host::runtime) struct Precompiler {
        states: RefCell<BTreeMap<String, State>>,
        next_gen: Cell<u64>,
    }

    impl Precompiler {
        pub(in crate::plugin_host::runtime) fn clear_all(&self) {
            self.states.borrow_mut().clear();
        }

        pub(in crate::plugin_host::runtime) fn clear(&self, id: &str) {
            self.states.borrow_mut().remove(id);
        }

        pub(in crate::plugin_host::runtime) fn is_in_flight(&self, id: &str) -> bool {
            matches!(self.states.borrow().get(id), Some(State::InFlight { .. }))
        }

        pub(in crate::plugin_host::runtime) fn remaining_wait(&self, id: &str, now: Instant) -> Option<Duration> {
            match self.states.borrow().get(id) {
                Some(State::InFlight { started, .. }) => {
                    NEXT_WAIT_TIMEOUT.checked_sub(now.saturating_duration_since(*started)).filter(|d| !d.is_zero())
                }
                _ => None,
            }
        }

        pub(in crate::plugin_host::runtime) fn available_slots(&self) -> usize {
            let active = self.states.borrow().values().filter(|s| matches!(s, State::InFlight { .. })).count();
            MAX_IN_FLIGHT.saturating_sub(active)
        }

        /// Shortest remaining `NEXT_WAIT_TIMEOUT` among any active in-flight precompile (including
        /// `Wait::Idle` jobs), or `None` when every occupied slot has already exceeded the budget.
        pub(in crate::plugin_host::runtime) fn pool_wait(&self, now: Instant) -> Option<Duration> {
            self.states
                .borrow()
                .values()
                .filter_map(|s| match s {
                    State::InFlight { started, .. } => {
                        NEXT_WAIT_TIMEOUT.checked_sub(now.saturating_duration_since(*started)).filter(|d| !d.is_zero())
                    }
                    _ => None,
                })
                .min()
        }

        pub(in crate::plugin_host::runtime) fn peek(&self, id: &str, origin: &Origin) -> Option<Compiled> {
            self.states.borrow().get(id).and_then(|s| match s {
                State::Ready(key, bundle) if key.matches(origin) => Some(bundle.clone()),
                _ => None,
            })
        }

        pub(in crate::plugin_host::runtime) fn take(&self, id: &str, origin: &Origin) -> Option<Compiled> {
            match self.states.borrow_mut().remove(id) {
                Some(State::Ready(key, bundle)) if key.matches(origin) => Some(bundle),
                _ => None,
            }
        }

        pub(in crate::plugin_host::runtime) fn estimated_bytes(&self) -> usize {
            let Ok(states) = self.states.try_borrow() else { return 0 };
            let mut total = states
                .len()
                .saturating_mul(std::mem::size_of::<(String, State)>());
            for id in states.keys() {
                total = total.saturating_add(id.capacity());
            }
            total
        }
    }

    pub(super) fn needs(app: &App, id: &str) -> bool {
        if crate::headless() {
            return false;
        }
        let plugins = rune::Tracked::untracked(&app.plugins);
        let Some(p) = plugins.find(id).map(|i| &plugins.list[i]) else { return false };
        if !matches!(p.life, Life::Dormant)
            || p.precompiled.is_some()
            || app_half::compiled_for(id, &p.origin).is_some()
        {
            return false;
        }
        match plugins.dormant.precompile.states.borrow().get(id) {
            Some(State::Ready(key, _)) => !key.matches(&p.origin),
            Some(State::InFlight { .. } | State::Failed) => false,
            None => true,
        }
    }

    pub(super) fn start(app: &App, id: &str, now: Instant) {
        let plugins = rune::Tracked::untracked(&app.plugins);
        let pre = &plugins.dormant.precompile;
        if pre.available_slots() == 0 {
            return;
        }
        let Some(p) = plugins.find(id).map(|i| &plugins.list[i]) else { return };
        if !matches!(p.life, Life::Dormant) {
            return;
        }
        let token = pre.next_gen.get().wrapping_add(1).max(1);
        pre.next_gen.set(token);
        pre.states.borrow_mut().insert(id.to_owned(), State::InFlight { token, started: now });

        let origin = p.origin.clone();
        let origin_key = OriginKey::from_origin(&origin);
        let entry = p.manifest.entry.clone();
        let folder = lifecycle::plugin_folder(&origin, id);
        let id_owned = id.to_owned();
        let deliver = app.deliverer();
        let finish = move |compiled: Option<Compiled>| {
            deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
                let plugins = rune::Tracked::untracked(&app.plugins);
                let mut map = plugins.dormant.precompile.states.borrow_mut();
                if !matches!(map.get(&id_owned), Some(State::InFlight { token: t, .. }) if *t == token) {
                    return;
                }
                let same_dormant = plugins
                    .find(&id_owned)
                    .map(|i| &plugins.list[i])
                    .is_some_and(|p| matches!(p.life, Life::Dormant) && origin_key.matches(&p.origin));
                if !same_dormant {
                    map.remove(&id_owned);
                    return;
                }
                let next = match compiled {
                    Some(bundle) => State::Ready(origin_key, bundle),
                    None => State::Failed,
                };
                map.insert(id_owned, next);
                tx.wake_after(Duration::ZERO);
            }));
        };
        let mut guard = FinishOnDrop(Some(finish));
        let embedded = matches!(origin, Origin::Embedded { .. });
        tasks::run(move || {
            let sources = origin.own_scripts(&folder, &entry);
            let compiled = if embedded { sources.compile_lazy() } else { sources.compile() }.ok();
            if let Some(f) = guard.0.take() {
                f(compiled);
            }
        });
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use std::time::Duration;

    use rune::time::Instant;
    use rune_psychoscript::Compiled;

    use crate::App;
    use crate::plugin_host::Origin;

    #[derive(Default)]
    pub(in crate::plugin_host::runtime) struct Precompiler;

    impl Precompiler {
        pub(in crate::plugin_host::runtime) fn clear_all(&self) {}
        pub(in crate::plugin_host::runtime) fn clear(&self, _id: &str) {}
        pub(in crate::plugin_host::runtime) fn is_in_flight(&self, _id: &str) -> bool { false }
        pub(in crate::plugin_host::runtime) fn remaining_wait(&self, _id: &str, _now: Instant) -> Option<Duration> { None }
        pub(in crate::plugin_host::runtime) fn available_slots(&self) -> usize { 0 }
        pub(in crate::plugin_host::runtime) fn pool_wait(&self, _now: Instant) -> Option<Duration> { None }
        pub(in crate::plugin_host::runtime) fn peek(&self, _id: &str, _origin: &Origin) -> Option<Compiled> { None }
        pub(in crate::plugin_host::runtime) fn take(&self, _id: &str, _origin: &Origin) -> Option<Compiled> { None }
        pub(in crate::plugin_host::runtime) fn estimated_bytes(&self) -> usize { 0 }
    }

    pub(super) fn needs(_app: &App, _id: &str) -> bool { false }
    pub(super) fn start(_app: &App, _id: &str, _now: Instant) {}
}

pub(super) use imp::Precompiler;

pub(super) fn peek(app: &App, id: &str, origin: &Origin) -> Option<rune_psychoscript::Compiled> {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.peek(id, origin)
}

pub(super) fn take(app: &App, id: &str, origin: &Origin) -> Option<rune_psychoscript::Compiled> {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.take(id, origin)
}

pub(super) fn clear(app: &App, id: &str) {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.clear(id);
}

pub(super) fn is_in_flight(app: &App, id: &str) -> bool {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.is_in_flight(id)
}

pub(super) fn remaining_wait(app: &App, id: &str, now: rune::time::Instant) -> Option<Duration> {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.remaining_wait(id, now)
}

pub(super) fn available_slots(app: &App) -> usize {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.available_slots()
}

pub(super) fn pool_wait(app: &App, now: rune::time::Instant) -> Option<Duration> {
    rune::Tracked::untracked(&app.plugins).dormant.precompile.pool_wait(now)
}

pub(super) fn needs(app: &App, id: &str) -> bool {
    imp::needs(app, id)
}

pub(super) fn start(app: &App, id: &str, now: rune::time::Instant) {
    imp::start(app, id, now);
}
