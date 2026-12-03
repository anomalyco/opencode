//! Plugin subcommands: `types` and local script `check` run natively; package commands delegate to `opencode`.

use std::path::Path;
#[cfg(script)]
use std::path::{Component, PathBuf};

use opencode_local::cli_config::{self, CliConfig, Plugin};
use opencode_local::paths::Paths;
use opencode_plugin::source::is_plugin;
use opencode_service::delegate;
use opencode_service::ts_command::TsCommand;
use opencode_util::error;

use super::Context;
use crate::args::{PluginArgs, PluginCommand};
use crate::output::Exit;

pub fn run(_context: &Context, args: &PluginArgs) -> error::Result<()> {
    // The TypeScript binary replaces this process, or runs beside it, so this process's queued records go first.
    match &args.command {
        None => crate::help::print(&["plugin"]),
        Some(PluginCommand::Types { dir }) => types(dir.as_deref()),
        Some(PluginCommand::Check { target: Some(target) }) if is_local_plugin(target) => check(Path::new(target)),
        Some(PluginCommand::Add) => {
            crate::telemetry::flush();
            add()
        }
        Some(_) => {
            crate::telemetry::flush();
            Err(delegate::forward().into())
        }
    }
}

/// Whether `target` names a local script plugin directory rather than an npm package specifier.
fn is_local_plugin(target: &str) -> bool {
    let path = Path::new(target);
    if target == "." || target == ".." || target.starts_with("./") || target.starts_with("../") || path.is_absolute() {
        return true;
    }
    #[cfg(windows)]
    if target.starts_with(".\\") || target.starts_with("..\\") {
        return true;
    }
    path.is_dir() && is_plugin(path)
}

#[cfg(not(script))]
fn types(_dir: Option<&str>) -> error::Result<()> {
    Err(error::Error::msg("this build has no script plugin support (built without the script feature)"))
}

#[cfg(not(script))]
fn check(_dir: &Path) -> error::Result<()> {
    Err(error::Error::msg("this build has no script plugin support (built without the script feature)"))
}

#[cfg(script)]
const STUB_FILE: &str = "opencode-plugin.d.ts";
#[cfg(script)]
const GLOBALS_FILE: &str = "psychoscript.d.ts";

/// Prints the embedded `opencode:plugin` TypeScript declarations to stdout, or writes `opencode-plugin.d.ts` and
/// `psychoscript.d.ts` into `dir`.
#[cfg(script)]
fn types(dir: Option<&str>) -> error::Result<()> {
    let Some(target) = dir else {
        return crate::output::print(opencode_plugin::SCRIPT_TYPES);
    };
    let path = Path::new(target);
    if !path.is_dir() {
        return Err(error::Error::msg(format!("{target}: not a directory")));
    }
    let stub = path.join(STUB_FILE);
    let globals = path.join(GLOBALS_FILE);
    std::fs::write(&stub, opencode_plugin::SCRIPT_TYPES)?;
    std::fs::write(&globals, opencode_plugin::SCRIPT_GLOBALS)?;
    crate::output::print(&format!("wrote {}\nwrote {}\n", stub.display(), globals.display()))
}

/// Validates a script plugin directory's manifest and sources, type-checks its JavaScript entry with `tsc`, and
/// compiles it.
#[cfg(script)]
fn check(dir: &Path) -> error::Result<()> {
    if !dir.is_dir() {
        return Err(error::Error::msg(format!("{}: not a directory", dir.display())));
    }
    if !is_plugin(dir) {
        return Err(error::Error::msg(format!("{}: no {}", dir.display(), opencode_plugin::source::MANIFEST)));
    }
    let sources = opencode_plugin::script::read(dir).map_err(error::Error::msg)?;
    let manifest = opencode_plugin::script::parse_manifest(&sources).map_err(error::Error::msg)?;
    let entry = script_entry(dir, &sources, &manifest)?;

    let root = std::fs::canonicalize(dir)?;
    typecheck(&root, &root.join(entry))?;
    opencode_plugin::script::Built::new(&sources).map_err(error::Error::msg)?;

    let count = sources.files().filter(|(path, _)| *path != opencode_plugin::source::MANIFEST).count();
    crate::output::print(&format!("ok: {} ({count} file(s))\n", manifest.id))
}

/// The plugin's entry, refusing TypeScript: script plugins are JavaScript. An `init.ts` entry with no such file is
/// a loader's default for a plugin with no entry file, which has no `init.js` either.
#[cfg(script)]
fn script_entry<'a>(
    dir: &Path,
    sources: &opencode_plugin::script::Sources,
    manifest: &'a opencode_plugin::script::Manifest,
) -> error::Result<&'a str> {
    if manifest.entry.ends_with(".ts") {
        if manifest.entry == "init.ts" && sources.text("init.ts").is_err() {
            return Err(error::Error::msg("the plugin has no init.js"));
        }
        return Err(not_javascript(&manifest.entry));
    }
    if dir.join("init.ts").is_file() {
        return Err(not_javascript("init.ts"));
    }
    sources.text(&manifest.entry).map_err(error::Error::msg)?;
    Ok(&manifest.entry)
}

#[cfg(script)]
fn not_javascript(entry: &str) -> error::Error {
    error::Error::msg(format!(
        "script plugins are JavaScript: rename {entry} to {}.js and remove its types",
        entry.strip_suffix(".ts").unwrap_or(entry)
    ))
}

#[cfg(script)]
fn typecheck(root: &Path, entry: &Path) -> error::Result<()> {
    use std::io::{ErrorKind, Write};

    let temp = opencode_util::temp::tempdir()?;
    let temp_root = std::fs::canonicalize(temp.path()).unwrap_or_else(|_| temp.path().to_path_buf());
    let globals = temp_root.join(GLOBALS_FILE);
    let stub = temp_root.join(STUB_FILE);
    std::fs::write(&globals, opencode_plugin::SCRIPT_GLOBALS)?;
    std::fs::write(&stub, opencode_plugin::SCRIPT_TYPES)?;
    let config = temp_root.join("tsconfig.json");
    let tsconfig = serde_json::json!({
        "compilerOptions": {
            "strict": true,
            "noEmit": true,
            "noLib": true,
            "allowJs": true,
            "checkJs": true,
            "target": "es2023",
            "types": [],
            "module": "preserve",
            "moduleResolution": "bundler"
        },
        "files": [globals, stub, entry]
    });
    std::fs::write(&config, serde_json::to_vec_pretty(&tsconfig)?)?;

    let tsc = std::env::var_os("OPENCODE_TSC")
        .filter(|value| !value.is_empty())
        .map_or_else(|| PathBuf::from(if cfg!(windows) { "tsc.cmd" } else { "tsc" }), PathBuf::from);
    let result =
        std::process::Command::new(&tsc).current_dir(root).arg("-p").arg(&config).output().map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                return error::Error::msg(format!(
                    "could not run `{}`: install TypeScript (`tsc`) on PATH or set OPENCODE_TSC",
                    tsc.display()
                ));
            }
            error::Error::msg(format!("failed to run `{}`: {error}", tsc.display()))
        })?;
    if !result.status.success() {
        let out = rewrite_tsc_paths(&String::from_utf8_lossy(&result.stdout), root, &temp_root);
        let err = rewrite_tsc_paths(&String::from_utf8_lossy(&result.stderr), root, &temp_root);
        let _ = write!(std::io::stderr().lock(), "{out}{err}");
        return Err(Exit(1).into());
    }
    Ok(())
}

/// Rewrites `tsc` diagnostic file paths so plugin files print relative to `root` and temporary stub paths drop the
/// temp directory prefix.
#[cfg(script)]
fn rewrite_tsc_paths(text: &str, root: &Path, temp: &Path) -> String {
    text.split_inclusive('\n').map(|line| rewrite_tsc_line(line, root, temp)).collect()
}

#[cfg(script)]
fn rewrite_tsc_line(line: &str, root: &Path, temp: &Path) -> String {
    let trimmed = line.trim_start_matches(' ');
    let indent = &line[..line.len() - trimmed.len()];
    let Some((raw_path, rest)) = trimmed.split_once('(') else {
        return line.to_owned();
    };
    let Some((coords, _)) = rest.split_once(')') else {
        return line.to_owned();
    };
    let Some((l, c)) = coords.split_once(',') else {
        return line.to_owned();
    };
    if raw_path.is_empty()
        || l.is_empty()
        || c.is_empty()
        || !l.bytes().all(|b| b.is_ascii_digit())
        || !c.bytes().all(|b| b.is_ascii_digit())
    {
        return line.to_owned();
    }
    let resolved = normalize_path(&root.join(raw_path));
    let Ok(rel) = resolved.strip_prefix(root).or_else(|_| resolved.strip_prefix(temp)) else {
        return line.to_owned();
    };
    let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
    format!("{indent}{rel}({rest}")
}

#[cfg(script)]
fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Reports newly installed TUI plugins that this client cannot load.
fn add() -> error::Result<()> {
    let config = CliConfig::new(&Paths::from_env()?);
    let before = targets(&config);
    let child = delegate::spawn(&TsCommand::from_env(), std::env::args_os().skip(1))?;
    let code = delegate::exit_code(crate::signals::wait_child("plugin add", child, false)?);
    if code != 0 {
        return Err(Exit(u8::try_from(code).unwrap_or(1)).into());
    }
    for added in targets(&config).into_iter().filter(|target| !before.contains(target)) {
        if let Some(line) = not_loaded(&added) {
            println!("{line}");
        }
    }
    Ok(())
}

/// What `plugin add` says of the TUI package `added` when `opencode-native` will not load it: this build has no JS host
/// (ts-feature), or `OPENCODE_PLUGIN_JS` turns it off. With the JS host on it says nothing more, as TS.
fn not_loaded(added: &str) -> Option<String> {
    #[cfg(not(feature = "ts"))]
    return Some(format!(
        "opencode-native will not load TUI plugin \"{added}\": this build has no TypeScript plugin support (built \
         without the ts feature). The TypeScript client (opencode) loads it as it is."
    ));
    #[cfg(feature = "ts")]
    return opencode_plugin::pipe::turned_off(std::env::var_os("OPENCODE_PLUGIN_JS").as_deref()).then(|| {
        format!(
            "opencode-native loads TUI plugin \"{added}\" on its JS host, which OPENCODE_PLUGIN_JS turns off: unset it \
             to load it. The TypeScript client (opencode) loads it as it is."
        )
    });
}

/// The `plugins` targets of `cli.json` as the file holds them now.
fn targets(config: &CliConfig) -> Vec<String> {
    let info = std::fs::read_to_string(config.path()).ok().and_then(|text| cli_config::decode_text(&text));
    let plugins = info.and_then(|info| info.plugins).unwrap_or_default();
    plugins
        .into_iter()
        .map(|plugin| match plugin {
            Plugin::Name(name) => name,
            Plugin::Package { package, .. } => package,
        })
        .collect()
}
