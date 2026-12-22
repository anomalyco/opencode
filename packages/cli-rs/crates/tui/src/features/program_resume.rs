//! OSC 7577 tells the terminal the command that brings the TUI back after the terminal restarts. Only `app.exit`, the
//! user's own quit, clears it: a signal or a lost terminal keeps it.

use super::startup::Args;
use crate::prelude::*;

/// Reports the command for the route on screen, unless the terminal already has it.
pub fn sync(tui: &Tui) {
    let args = &tui.startup.args;
    let (Some(cwd), Some(argv)) = (&args.cwd, argv(args, &super::epilogue::cli_name(), &tui.route())) else { return };
    if *tui.resume.borrow() == argv {
        return;
    }
    let sent = tui.app.set_program_resume(&argv.iter().map(String::as_str).collect::<Vec<_>>(), Some(cwd));
    if let Err(error) = &sent {
        log::debug!("the terminal cannot bring this session back: {error}");
    }
    // OpenTUI keeps a report it could not queue for the next time it gets the terminal; the next route tries sooner.
    *tui.resume.borrow_mut() = if matches!(sent, Ok(true)) { argv } else { Vec::new() };
}

/// Clears the report. Call it before the app quits, so it reaches the terminal.
pub fn clear(tui: &Tui) {
    tui.app.clear_program_resume();
    tui.resume.take();
}

/// The command that reopens `route`, or `None` to leave the last report as it is. A server given by `--server` may need
/// a password the command cannot carry, so nothing is reported for one. `--prompt` is left out, as it would be sent
/// again, and `--auto`, which the user grants each time.
fn argv(args: &Args, cli: &str, route: &Route) -> Option<Vec<String>> {
    if !args.local {
        return None;
    }
    let session = match route {
        Route::Session { id } if id.0 != "dummy" => Some(id.0.as_str()),
        Route::Home => None,
        _ => return None,
    };
    let parts = [Some(cli), session.and(Some("--session")), session, args.standalone.then_some("--standalone")];
    Some(parts.into_iter().flatten().map(str::to_owned).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Over every kind of route, server and start: what is reported names the route and the server it came from, and
    /// nothing else the user started with; the routes no command reopens keep the last report.
    #[test]
    fn a_command_names_its_route_and_nothing_to_repeat() {
        let session = |id: &str| Route::Session { id: SessionID(id.to_owned()) };
        let plugin = Route::Plugin { id: "diffs".to_owned(), name: "view".to_owned() };
        let routes = [
            (Route::Home, true),
            (session("ses_a"), true),
            (session("ses b"), true),
            (session("dummy"), false),
            (plugin, false),
        ];
        for ((route, opens), flags) in routes.iter().flat_map(|route| (0..8).map(move |flags| (route, flags))) {
            let [local, standalone, rest] = [1, 2, 4].map(|bit| flags & bit != 0);
            let prompt = rest.then(|| "send once".to_owned());
            let args = Args { local, standalone, auto: rest, no_plugins: rest, prompt, ..Args::default() };
            let reported = argv(&args, "cli", route);
            assert_eq!(reported.is_some(), local && *opens, "{route:?} {args:?}");
            let Some(reported) = reported else { continue };
            let mut words = reported.iter().map(String::as_str);
            assert_eq!(words.next(), Some("cli"));
            let (mut named, mut own) = (None, false);
            while let Some(word) = words.next() {
                match word {
                    "--session" => named = words.next(),
                    "--standalone" => own = true,
                    other => panic!("{other:?} in {reported:?}"),
                }
            }
            let expected = if let Route::Session { id } = route { Some(id.0.as_str()) } else { None };
            assert_eq!((named, own), (expected, standalone), "{route:?}");
        }
    }
}
