mod args;
mod askpass;
mod commands;
mod completions;
mod env;
mod help;
mod output;
mod panic;
mod parse;
mod prompt;
mod signals;
mod telemetry;
mod wizard;

#[cfg(test)]
mod tests;

use opencode_util::error;
use std::process::ExitCode;

use parse::Outcome;

fn main() -> ExitCode {
    // `mallopt` is MT-Unsafe, so the allocator is tuned before the log and signal threads start.
    opencode_util::memory::tune();
    env::apply_no_proxy();
    let resume_token = env::take_resume_token();
    // OpenSSH runs this binary as its askpass helper; that mode skips the CLI and its logs.
    if let Some(port) = askpass::port() {
        return ExitCode::from(askpass::run(&port));
    }
    #[cfg(windows)]
    commands::upgrade::sweep();
    let raw: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // Bun decodes the arguments the same way, with U+FFFD for bytes that are not UTF-8. Nothing reads the raw
    // arguments again.
    let args: Vec<String> = raw.iter().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    prompt::init(&args);
    let invocation = match parse::parse(&args, &help::name()) {
        Outcome::Help(path) => return exit(help::show(&path)),
        Outcome::Version => return exit(help::version()),
        Outcome::Completions(shell) => return exit(help::completions(shell)),
        Outcome::Wizard(path) => {
            signals::install();
            let _terminal = signals::on_shutdown("restore the terminal", prompt::restore_terminal);
            return exit(wizard::run(&path, &raw));
        }
        // Effect CLI prints the command's help and the errors, and exits 1.
        Outcome::Usage { path, errors } => {
            let _ = help::show(&path);
            eprint!("{}", help::error_output(&errors, help::colors(), help::stderr_colors()));
            return ExitCode::from(1);
        }
        Outcome::Run(invocation) => invocation,
    };
    let cli = &invocation.cli;
    if cli.global.print_logs {
        set_print_logs();
    }
    commands::acp::before_logger(cli);
    let options = telemetry::Options::from_env(cli.global.log_level);
    let channel = options.channel.clone();
    telemetry::install(options);
    signals::install();
    let _terminal = signals::on_shutdown("restore the terminal", prompt::restore_terminal);
    let logged = serde_json::to_string(&logged_args(&args)).unwrap_or_default();
    log::info!(
        version = help::VERSION,
        commit = help::COMMIT,
        channel = channel.as_str(),
        local = channel == "local",
        client = env::client().as_str(),
        args = logged.as_str();
        "cli starting"
    );
    if let Some(server) = opencode_util::bundle::server() {
        log::info!(path = server.display().to_string().as_str(); "bundled server");
    }
    let context = commands::Context { server: invocation.server.clone(), args, resume_token };
    let result = commands::run(&context, cli);
    if let Some(error) = result.as_ref().err().filter(|error| error.downcast_ref::<output::Exit>().is_none()) {
        log::error!(cause = format!("{error:#}").as_str(), args = logged.as_str(); "cli process failed");
    }
    exit(result)
}

/// `service set <key> <value>` and `service set env <name> <value>` carry secrets such as the password or a provider
/// key, and so do the values of `--answer`, `--header`, `--env` and `--data`; the logged arguments keep the values
/// out. Flags and their values may come first, so the pair is found anywhere. URLs keep only their scheme, host and path.
fn logged_args(args: &[String]) -> Vec<String> {
    const SECRET: &[&str] = &["--answer", "--header", "--env", "--data", "-H", "-d", "--H", "--d"];
    const URL: &[&str] = &["--url", "--server"];
    let url = |url: &str| {
        let (url, query) = url.split_once('?').map_or((url, ""), |(url, _)| (url, "?<redacted>"));
        let start = url.find("://").map_or(0, |index| index + 3);
        let end = url[start..].find('/').map_or(url.len(), |index| start + index);
        let host = url[start..end].rfind('@').map_or(start, |index| start + index + 1);
        format!("{}{}{query}", &url[..start], &url[host..])
    };
    let set = args.windows(2).position(|pair| pair[0] == "service" && pair[1] == "set");
    let kept =
        set.map_or(args.len(), |set| set + if args.get(set + 2).is_some_and(|arg| arg == "env") { 4 } else { 3 });
    args.iter()
        .enumerate()
        .map(|(index, arg)| {
            let after = |flags: &[&str]| index > 0 && flags.contains(&args[index - 1].as_str());
            match arg.split_once('=') {
                _ if index >= kept || after(SECRET) => "<redacted>".to_owned(),
                _ if after(URL) => url(arg),
                Some((flag, _)) if SECRET.contains(&flag) => format!("{flag}=<redacted>"),
                Some((flag, value)) if URL.contains(&flag) => format!("{flag}={}", url(value)),
                _ => arg.clone(),
            }
        })
        .collect()
}

fn exit(result: error::Result<()>) -> ExitCode {
    let code = match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => ExitCode::from(output::fail(error)),
    };
    telemetry::flush();
    code
}

// Child servers inherit the print-logs setting.
#[allow(unsafe_code)]
fn set_print_logs() {
    // SAFETY: no other thread runs yet; handlers start their runtimes after this.
    unsafe { std::env::set_var("OPENCODE_PRINT_LOGS", "1") };
}
