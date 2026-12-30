//! Prior-exit classification for the GPU startup probe (`gpu_probe`).
//!
//! Reads `<data>/last-exit.bin` (via `LaunchEnv::read_previous_exit`) and `<logs>/last-fault.txt`
//! only when a leftover `renderer-gpu-probe` marker is found at launch. Both files must have
//! `modified >= marker.modified` so older crashes never trigger a false fallback to CPU.

#![forbid(unsafe_code)]

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

use super::super::host::PreviousExitKind;

const MAX_FAULT_LOG_BYTES: u64 = 64 * 1024;
const MAX_MODULE_NAME_BYTES: usize = 64;

/// Exact lowercase Windows graphics runtime, compositor, shader compiler, and vendor UMD DLLs.
#[rustfmt::skip]
const GPU_MODULES_EXACT: &[&str] = &[
    // Direct3D / DXGI / DirectComposition / WARP / shader compilers / Vulkan / GL
    "d3d12.dll", "d3d12core.dll", "d3d12sdklayers.dll", "d3d11.dll", "d3d11on12.dll",
    "d3d10warp.dll", "d3d9on12.dll", "dxgi.dll", "dxcore.dll", "dcomp.dll",
    "dxcompiler.dll", "dxil.dll", "vulkan-1.dll", "opengl32.dll", "libegl.dll", "libglesv2.dll",
    // AMD
    "amdihk64.dll", "amdihk32.dll", "aticfx64.dll", "aticfx32.dll", "atidxx64.dll", "atidxx32.dll",
    "atiuxp64.dll", "atiuxpag.dll", "atiumd64.dll", "atiumdag.dll", "atig6pxx.dll", "atio6axx.dll",
    // Intel
    "igc64.dll", "igc32.dll", "igc1264.dll", "igc1464.dll", "igc1432.dll",
    "igd11dxva64.dll", "igd12dxva64.dll", "ig9icd64.dll", "ig11icd64.dll", "ig12icd64.dll",
    "igxelpicd64.dll",
    // NVIDIA (never match `nvda*`, which is the NVDA screen reader)
    "nvapi64.dll", "nvdxgimm.dll", "nvppex.dll", "nvpresent64.dll", "nvrtum64.dll",
    // Virtualized GPUs (Parallels / VirtualBox)
    "prl_umdd.dll", "prl_gldd.dll", "prl_vkdd.dll", "vboxd3d9.dll", "vboxogl.dll", "vboxsvga.dll",
];

/// Lowercase `.dll` filename prefixes for graphics UMDs with per-architecture or version suffixes
/// (e.g. `amdxc64.dll`, `igd12umd64.dll`, `igd12um64xel.dll`, `nvwgf2umx.dll`, `nvgpucomp64.dll`).
#[rustfmt::skip]
const GPU_MODULE_PREFIXES: &[&str] = &[
    "d3dcompiler_", "amdxc", "amdxx", "amdvlk",
    "igd12um", "igd10um", "igd10iumd", "igdgmm", "igvk",
    "nvwgf2um", "nvldumd", "nvgpucomp", "nvoglv",
    "qcdx12", "qcdx11", "qcvulkan", "vm3dum", "vm3dgl",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PriorExit {
    GpuFault,
    UnattributedOsFault,
    NonGpuFault,
    Clean,
    Interrupted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaultLog {
    None,
    GpuModule,
    NonGpuModule,
    FatalWithoutModule,
}

fn is_gpu_module(name: &str) -> bool {
    if name.len() > MAX_MODULE_NAME_BYTES || !name.is_ascii() {
        return false;
    }
    let mut buf = [0u8; MAX_MODULE_NAME_BYTES];
    for (dst, src) in buf.iter_mut().zip(name.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    let Ok(lower) = core::str::from_utf8(&buf[..name.len()]) else { return false };
    lower.ends_with(".dll")
        && (GPU_MODULES_EXACT.contains(&lower)
            || GPU_MODULE_PREFIXES.iter().any(|prefix| lower.starts_with(prefix)))
}

fn module_from_place(token: &str) -> Option<&str> {
    let (module, _) = token.trim().split_once("+0x")?;
    let module = module.trim();
    (!module.is_empty() && module != "?").then_some(module)
}

fn parse_fault_log(text: &str) -> FaultLog {
    let mut in_fatal = false;
    let mut saw_fatal = false;
    let mut saw_named = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("opencode-rune:   #") {
            if !in_fatal {
                continue;
            }
            let place = rest.trim_start_matches(|c: char| c.is_ascii_digit()).trim_start();
            if let Some(module) = module_from_place(place) {
                if is_gpu_module(module) {
                    return FaultLog::GpuModule;
                }
                saw_named = true;
            }
            continue;
        }
        in_fatal = false;
        let Some(after_prefix) = line.strip_prefix("opencode-rune ") else { continue };
        let Some((_, rest)) = after_prefix.split_once(": ") else { continue };
        let body = match rest.strip_prefix("at=") {
            Some(after_at) => after_at.split_once(' ').map_or("", |(_, tail)| tail),
            None => rest,
        };
        if body.starts_with("fatal exception 0x") {
            in_fatal = true;
            saw_fatal = true;
            if let Some((_, place)) = body.rsplit_once(" at ")
                && let Some(module) = module_from_place(place)
            {
                if is_gpu_module(module) {
                    return FaultLog::GpuModule;
                }
                saw_named = true;
            }
        } else if body.starts_with("fatal signal ") {
            in_fatal = true;
            saw_fatal = true;
        }
    }
    match (saw_fatal, saw_named) {
        (false, _) => FaultLog::None,
        (true, true) => FaultLog::NonGpuModule,
        (true, false) => FaultLog::FatalWithoutModule,
    }
}

fn read_fault_log(logs_dir: &Path, armed_at: SystemTime) -> Option<(FaultLog, SystemTime)> {
    let path = logs_dir.join("last-fault.txt");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let modified = meta.modified().ok()?;
    if modified < armed_at {
        return None;
    }
    let mut file = std::fs::File::open(&path).ok()?;
    // `place.rs` appends the fatal record after any earlier first-chance or caught-panic entries.
    if meta.len() > MAX_FAULT_LOG_BYTES {
        file.seek(SeekFrom::End(-(MAX_FAULT_LOG_BYTES as i64))).ok()?;
    }
    let mut buf = Vec::with_capacity(meta.len().min(MAX_FAULT_LOG_BYTES) as usize);
    file.take(MAX_FAULT_LOG_BYTES).read_to_end(&mut buf).ok()?;
    Some((parse_fault_log(&String::from_utf8_lossy(&buf)), modified))
}

pub(super) fn classify_prior_exit(armed_at: Option<SystemTime>) -> PriorExit {
    let Some(armed_at) = armed_at else { return PriorExit::Interrupted };
    let env = super::super::adapter::launch_env();
    let fresh_exit = (env.read_previous_exit)().filter(|&(_, modified)| modified >= armed_at);
    let fresh_fault = (env.logs_dir)().and_then(|dir| read_fault_log(&dir, armed_at));
    if let Some((PreviousExitKind::Clean, exit_at)) = fresh_exit {
        if let Some((FaultLog::GpuModule, fault_at)) = fresh_fault
            && fault_at > exit_at
        {
            return PriorExit::GpuFault;
        }
        return PriorExit::Clean;
    }
    let exit_kind = fresh_exit.map(|(kind, _)| kind);
    let fault = fresh_fault.map_or(FaultLog::None, |(fault, _)| fault);
    match (exit_kind, fault) {
        // Windows OOM exceptions and commit-short `SIGABRT` also write a `last-fault.txt` stack;
        // commit exhaustion touching a GPU DLL must not permanently disable GPU rendering.
        (Some(PreviousExitKind::OutOfMemory), _) => PriorExit::NonGpuFault,
        (_, FaultLog::GpuModule) => PriorExit::GpuFault,
        (_, FaultLog::NonGpuModule) | (Some(PreviousExitKind::OtherFatal), _) => {
            PriorExit::NonGpuFault
        }
        (Some(PreviousExitKind::OsException), FaultLog::None | FaultLog::FatalWithoutModule)
        | (None | Some(PreviousExitKind::Interrupted), FaultLog::FatalWithoutModule) => {
            PriorExit::UnattributedOsFault
        }
        (Some(PreviousExitKind::Clean), _) => PriorExit::Clean,
        (None | Some(PreviousExitKind::Interrupted), FaultLog::None) => PriorExit::Interrupted,
    }
}
