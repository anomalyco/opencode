//! Pending check/install request tickets and snapshot view projection.

use std::cell::RefCell;
use std::rc::Rc;

use rune_update::machine::View;
use rune_update::service::{Answer, Snapshot, Ticket, UpdaterService};

use crate::UpdaterHost;
use crate::host::{disabled_view, is_suppressed, with_shared};
use crate::state::{NO_UPDATER, StateView, view_state};

enum Waiting {
    Check(Ticket, Box<dyn FnOnce(Option<StateView>)>),
    Install(Ticket, Box<dyn FnOnce(Option<String>)>),
}

enum Settled {
    Check(Box<dyn FnOnce(Option<StateView>)>, Option<StateView>),
    Install(Box<dyn FnOnce(Option<String>)>, Option<String>),
}

thread_local! {
    static WAITING: RefCell<Vec<Waiting>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn answer_waiting(service: &Rc<RefCell<UpdaterService>>) {
    let settled = {
        let mut svc = service.borrow_mut();
        let supports_ioq =
            cfg!(any(target_os = "macos", windows)) || svc.supports_install_on_quit();
        let mut ready = Vec::new();
        WAITING.with_borrow_mut(|waiting| {
            let mut i = 0;
            while i < waiting.len() {
                let ticket = match &waiting[i] {
                    Waiting::Check(t, _) | Waiting::Install(t, _) => *t,
                };
                let Some(answer) = svc.take_answer(ticket) else {
                    i += 1;
                    continue;
                };
                match (waiting.remove(i), answer) {
                    (Waiting::Check(_, done), Answer::Checked(view)) => {
                        let projected = view_state(&view, svc.snapshot(), supports_ioq);
                        ready.push(Settled::Check(done, Some(projected)));
                    }
                    (Waiting::Install(_, done), Answer::Installed(result)) => {
                        let err = match result {
                            Err(why)
                                if why == "Update cancelled"
                                    && matches!(svc.snapshot().state, View::Ready(_)) =>
                            {
                                None
                            }
                            Err(why) => Some(why),
                            Ok(()) => None,
                        };
                        ready.push(Settled::Install(done, err));
                    }
                    (Waiting::Check(_, done), _) => ready.push(Settled::Check(done, None)),
                    (Waiting::Install(_, done), _) => ready.push(Settled::Install(done, None)),
                }
            }
        });
        ready
    };
    for item in settled {
        match item {
            Settled::Check(done, view) => done(view),
            Settled::Install(done, err) => done(err),
        }
    }
}

pub fn state_view(s: &dyn UpdaterHost) -> Option<StateView> {
    let Some(service) = s.updater().service_ref() else {
        return is_suppressed().then(disabled_view);
    };
    let service = service.borrow();
    let supports_ioq =
        cfg!(any(target_os = "macos", windows)) || service.supports_install_on_quit();
    match service.snapshot().state {
        View::Starting => None,
        ref view => Some(view_state(view, service.snapshot(), supports_ioq)),
    }
}

pub fn with_shared_snapshot<R>(f: impl FnOnce(&Snapshot) -> R) -> Option<R> {
    with_shared(|svc| f(svc.borrow().snapshot()))
}

pub fn check_with(
    s: &dyn UpdaterHost,
    done: impl FnOnce(Option<StateView>) + 'static,
) -> Option<Ticket> {
    let Some(service) = s.updater().service_ref() else {
        let view = if is_suppressed() {
            disabled_view()
        } else {
            StateView::plain("error", Some(NO_UPDATER.into()))
        };
        done(Some(view));
        return None;
    };
    let ticket = service.borrow_mut().check();
    WAITING.with_borrow_mut(|w| w.push(Waiting::Check(ticket, Box::new(done))));
    answer_waiting(service);
    let waits = WAITING.with_borrow(|w| {
        w.iter()
            .any(|x| matches!(x, Waiting::Check(t, _) if *t == ticket))
    });
    waits.then_some(ticket)
}

pub fn forget_check(s: &dyn UpdaterHost, ticket: Ticket) {
    let waiting = WAITING.with_borrow_mut(|w| {
        let at = w
            .iter()
            .position(|x| matches!(x, Waiting::Check(t, _) if *t == ticket))?;
        Some(w.remove(at))
    });
    drop(waiting);
    if let Some(service) = s.updater().service_ref() {
        service.borrow_mut().forget(ticket);
    }
}

pub fn install_with(s: &dyn UpdaterHost, done: impl FnOnce(Option<String>) + 'static) {
    let Some(service) = s
        .updater()
        .service_ref()
        .filter(|s| s.borrow().snapshot().state != View::Disabled)
    else {
        done(Some(NO_UPDATER.into()));
        return;
    };
    let ticket = service.borrow_mut().install();
    WAITING.with_borrow_mut(|w| w.push(Waiting::Install(ticket, Box::new(done))));
    answer_waiting(service);
}
