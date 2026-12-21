//! Desktop `Process` service adapter over `opencode_plugin_runtime::process::service`.

use std::rc::Rc;

use super::{Data, HostCtx, JsResult, JsVal, Val};
use crate::plugin_host::cx;
use crate::plugin_host::plugin::Half;
use crate::plugin_host::vm::Vmx;

/// Installs the desktop process resolver once so plugin child processes resolve bare `"opencode"`
/// through `servers::sidecar` (bundled/staged CLI + service env) and inherit the user's Unix
/// login-shell environment on GUI launches.
#[cfg(not(target_arch = "wasm32"))]
pub fn init_resolver() {
    opencode_plugin_runtime::process::set_resolver(resolve_program);
}

#[cfg(target_arch = "wasm32")]
pub fn init_resolver() {}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_program(program: &str) -> Option<opencode_plugin_runtime::process::Resolved> {
    if is_bare_opencode(program) {
        let (command, env) = crate::servers::sidecar::resolve_cli_command();
        let (resolved_program, prefix_args) = match command {
            Some(mut argv) if !argv.is_empty() => {
                let first = argv.remove(0);
                (first, argv)
            }
            _ => (program.to_owned(), Vec::new()),
        };
        return Some(opencode_plugin_runtime::process::Resolved {
            program: resolved_program,
            prefix_args,
            base_env: Some(env.into_iter().collect()),
        });
    }
    #[cfg(windows)]
    if let Some(resolved) = resolve_wsl(program).or_else(|| resolve_ssh(program)) {
        return Some(opencode_plugin_runtime::process::Resolved {
            program: resolved,
            prefix_args: Vec::new(),
            base_env: None,
        });
    }
    let env = crate::servers::sidecar::login_env()?;
    Some(opencode_plugin_runtime::process::Resolved {
        program: program.to_owned(),
        prefix_args: Vec::new(),
        base_env: Some(env.into_iter().collect()),
    })
}

#[cfg(windows)]
fn resolve_wsl(program: &str) -> Option<String> {
    if !(program.eq_ignore_ascii_case("wsl.exe") || program.eq_ignore_ascii_case("wsl")) {
        return None;
    }
    let root = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("windir"))?;
    let candidate = std::path::PathBuf::from(root).join("System32").join("wsl.exe");
    candidate.is_file().then(|| candidate.to_string_lossy().into_owned())
}

/// Resolves bare `ssh` / `ssh.exe` on Windows in order:
/// 1. First native (non-MSYS/Cygwin) `ssh.exe` in an absolute `PATH` directory, preserving user order.
/// 2. Inbox `%SystemRoot%\System32\OpenSSH\ssh.exe` (falling back to `%windir%`).
/// 3. Off-`PATH` MSI Win32-OpenSSH under `%ProgramFiles%\OpenSSH\ssh.exe` (then `%ProgramW6432%`).
/// 4. First skipped MSYS/Cygwin `ssh.exe` from an absolute `PATH` directory as a last resort.
///
/// Empty and relative `PATH` entries (including `.`, `\dir`, and `C:dir`) are ignored. When all
/// four steps miss, an absolute inbox path is returned (never bare `ssh.exe`) so spawning fails
/// closed instead of letting `CreateProcessW` search the executable directory, working directory,
/// or relative `PATH`.
#[cfg(windows)]
fn resolve_ssh(program: &str) -> Option<String> {
    if !(program.eq_ignore_ascii_case("ssh.exe") || program.eq_ignore_ascii_case("ssh")) {
        return None;
    }
    let mut first_posix = None;
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            if !is_absolute_dir(&dir) {
                continue;
            }
            let candidate = dir.join("ssh.exe");
            if !candidate.is_file() {
                continue;
            }
            if is_posix_ssh(&candidate) {
                first_posix.get_or_insert(candidate);
                continue;
            }
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    let resolved = env_ssh("SystemRoot", &["System32", "OpenSSH", "ssh.exe"])
        .or_else(|| env_ssh("windir", &["System32", "OpenSSH", "ssh.exe"]))
        .or_else(|| env_ssh("ProgramFiles", &["OpenSSH", "ssh.exe"]))
        .or_else(|| env_ssh("ProgramW6432", &["OpenSSH", "ssh.exe"]))
        .or(first_posix)
        .unwrap_or_else(missing_ssh_path);
    Some(resolved.to_string_lossy().into_owned())
}

#[cfg(windows)]
fn is_absolute_dir(dir: &std::path::Path) -> bool {
    !dir.as_os_str().is_empty() && dir.is_absolute()
}

#[cfg(windows)]
fn env_abs_dir(var: &str) -> Option<std::path::PathBuf> {
    let dir = std::path::PathBuf::from(std::env::var_os(var)?);
    is_absolute_dir(&dir).then_some(dir)
}

#[cfg(windows)]
fn env_ssh(var: &str, parts: &[&str]) -> Option<std::path::PathBuf> {
    let mut candidate = env_abs_dir(var)?;
    for &part in parts {
        candidate.push(part);
    }
    candidate.is_file().then_some(candidate)
}

#[cfg(windows)]
fn missing_ssh_path() -> std::path::PathBuf {
    env_abs_dir("SystemRoot")
        .or_else(|| env_abs_dir("windir"))
        .map(|root| root.join("System32").join("OpenSSH").join("ssh.exe"))
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows\System32\OpenSSH\ssh.exe"))
}

#[cfg(windows)]
fn is_posix_ssh(candidate: &std::path::Path) -> bool {
    let Some(dir) = candidate.parent() else {
        return false;
    };
    if has_posix_runtime(dir) || is_posix_shim_of(candidate) {
        return true;
    }
    let Ok(link_target) = std::fs::read_link(candidate) else {
        return false;
    };
    let Some(resolved) = join_target(dir, link_target) else {
        return false;
    };
    if resolved.parent().is_some_and(has_posix_runtime) || is_posix_shim_of(&resolved) {
        return true;
    }
    resolved.is_file()
        && std::fs::canonicalize(&resolved).is_ok_and(|canon| {
            canon.parent().is_some_and(has_posix_runtime) || is_posix_shim_of(&canon)
        })
}

#[cfg(windows)]
fn is_posix_shim_of(exe: &std::path::Path) -> bool {
    let Some(dir) = exe.parent() else {
        return false;
    };
    let Some(target) = read_scoop_shim_target(exe) else {
        return false;
    };
    let Some(resolved) = join_target(dir, target) else {
        return false;
    };
    if resolved.parent().is_some_and(has_posix_runtime) {
        return true;
    }
    resolved.is_file()
        && std::fs::canonicalize(&resolved)
            .is_ok_and(|canon| canon.parent().is_some_and(has_posix_runtime))
}

#[cfg(windows)]
fn join_target(
    base_dir: &std::path::Path,
    target: std::path::PathBuf,
) -> Option<std::path::PathBuf> {
    let resolved = if target.is_absolute() {
        target
    } else {
        let base = base_dir
            .to_str()
            .and_then(|s| s.strip_prefix(r"\\?\"))
            .filter(|rest| {
                matches!(rest.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
            })
            .map_or(base_dir, std::path::Path::new);
        base.join(target)
    };
    resolved.is_absolute().then_some(resolved)
}

#[cfg(windows)]
fn has_posix_runtime(dir: &std::path::Path) -> bool {
    ["msys-2.0.dll", "msys-1.0.dll", "cygwin1.dll"].into_iter().any(|dll| dir.join(dll).is_file())
}

#[cfg(windows)]
fn read_scoop_shim_target(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    use std::io::Read;

    const MAX_SHIM_BYTES: u64 = 16 * 1024;
    let file = std::fs::File::open(exe.with_extension("shim")).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_SHIM_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_SHIM_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_SHIM_BYTES {
        return None;
    }
    let raw = String::from_utf8_lossy(&bytes);
    let text = raw.as_ref();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim_ascii().eq_ignore_ascii_case("path") {
            continue;
        }
        let trimmed = value.trim_ascii();
        let unquoted =
            trimmed.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(trimmed);
        if unquoted.is_empty() {
            return None;
        }
        return Some(std::path::PathBuf::from(unquoted));
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn is_bare_opencode(program: &str) -> bool {
    #[cfg(windows)]
    {
        program.eq_ignore_ascii_case("opencode") || program.eq_ignore_ascii_case("opencode.exe")
    }
    #[cfg(not(windows))]
    {
        program == "opencode"
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    init_resolver();
    let v_vm = vmx.clone();
    opencode_plugin_runtime::process::service::build(
        ctx,
        obj,
        super::spec_half(vmx.half.kind),
        vmx.half.procs.clone(),
        move || v_vm.vm.get(),
        vmx.script_signal.clone(),
        || cx::with_app(|app| app.plugins.waker.clone()).flatten(),
    )
}

pub fn drain(half: &Half, vm: u64) -> Vec<(JsVal, Data)> {
    half.procs.drain(vm)
}

pub fn drain_bounded(half: &Half, vm: u64, limit: Option<usize>) -> (Vec<(JsVal, Data)>, bool) {
    half.procs.drain_bounded(vm, limit)
}

pub fn reap(half: &Half, keep_vm: Option<u64>) {
    half.procs.reap(keep_vm);
}
