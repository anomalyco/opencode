//! Startup command-line parsing and accelerated vs. software OSR launch-mode negotiation.

use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Negotiated frame-production mode chosen before CEF initializes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchMode {
    /// Hardware-accelerated shared textures when supported by the host GPU and driver.
    Accelerated,
    /// Settled CPU / software OSR mode: skips GPU adapter/dmabuf probing and configures
    /// supported CEF software compositing for DOM/Canvas2D without forced ANGLE/Vulkan or
    /// unsafe SwiftShader.
    Software { reason: &'static str },
}

impl LaunchMode {
    pub fn resolve(args: &[String]) -> Self {
        if args.iter().any(|a| a == "--cpu-frames") {
            return Self::Software { reason: "host negotiated --cpu-frames" };
        }
        if env_truthy("OPENCODE_BROWSER_CPU_FRAMES") {
            return Self::Software { reason: "OPENCODE_BROWSER_CPU_FRAMES" };
        }
        #[cfg(target_os = "linux")]
        if env_truthy("LIBGL_ALWAYS_SOFTWARE") {
            return Self::Software { reason: "LIBGL_ALWAYS_SOFTWARE" };
        }
        Self::Accelerated
    }

    pub const fn is_software(self) -> bool {
        matches!(self, Self::Software { .. })
    }

    pub const fn reason(self) -> Option<&'static str> {
        match self {
            Self::Accelerated => None,
            Self::Software { reason } => Some(reason),
        }
    }
}

/// Optional microsecond startup trace emitter (`--trace-startup` or `OPENCODE_BROWSER_ENGINE_TRACE`).
#[derive(Clone, Copy)]
pub struct StartupTrace {
    entered: Instant,
    enabled: bool,
}

impl StartupTrace {
    pub fn new(args: &[String]) -> Self {
        let enabled = args.iter().any(|a| a == "--trace-startup")
            || std::env::var_os("OPENCODE_BROWSER_ENGINE_TRACE").is_some();
        Self { entered: Instant::now(), enabled }
    }

    pub fn step(&self, name: &str) {
        if self.enabled {
            let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            eprintln!(
                "engine-startup {name} {:.1} unix {:.6}",
                self.entered.elapsed().as_secs_f64() * 1e6,
                wall.as_secs_f64(),
            );
        }
    }
}

/// Parsed command-line startup arguments for the sidecar browser process.
pub struct StartupArgs {
    pub sock_path: PathBuf,
    pub ext_specs: Vec<String>,
    pub adapter_luid: Option<(i32, u32)>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub dmabuf_device: Option<String>,
    pub locale: Option<String>,
    pub launch_mode: LaunchMode,
    pub trace: StartupTrace,
}

impl StartupArgs {
    pub fn parse(args: &[String]) -> Self {
        let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1));
        let trace = StartupTrace::new(args);
        let launch_mode = LaunchMode::resolve(args);
        let ext_specs = args
            .windows(2)
            .filter(|w| w[0] == "--extension")
            .map(|w| w[1].clone())
            .collect();
        let sock_path = arg("--socket").map(PathBuf::from).unwrap_or_else(default_socket_path);
        // Never pin a GPU adapter or DRM render node when launching in negotiated software mode.
        let adapter_luid = if launch_mode.is_software() {
            None
        } else {
            arg("--adapter-luid")
                .and_then(|v| v.split_once(','))
                .and_then(|(high, low)| Some((high.parse::<i32>().ok()?, low.parse::<u32>().ok()?)))
        };
        let dmabuf_device = if launch_mode.is_software() {
            None
        } else {
            arg("--dmabuf-device").cloned()
        };
        let locale = arg("--lang").cloned();
        Self { sock_path, ext_specs, adapter_luid, dmabuf_device, locale, launch_mode, trace }
    }
}

/// Handles diagnostic CLI probes that exit immediately before starting CEF or binding sockets.
pub fn handle_early_probe(args: &[String]) -> Option<i32> {
    if args.iter().any(|a| a == "--print-cef-dir") {
        if let Some(dir) = option_env!("OPENCODE_CEF_DIR") {
            println!("{dir}");
        } else if let Some(dir) = cef_dll_sys::get_cef_dir() {
            println!("{}", dir.display());
        }
        return Some(0);
    }
    // Debug builds only: which profile and cookie key a start would use, without starting CEF (so
    // a proof never reaches the Keychain).
    #[cfg(target_os = "macos")]
    if cfg!(debug_assertions) && args.iter().any(|a| a == "--print-profile-decision") {
        let profile = crate::profile::Profile::open();
        println!(
            "key={} lasting={} root={}",
            crate::mac_app::cookie_key().name(),
            !profile.temporary,
            profile.root.display()
        );
        return Some(0);
    }
    None
}

fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

#[cfg(target_os = "linux")]
pub fn default_socket_path() -> PathBuf {
    crate::profile::xdg_dir("XDG_CACHE_HOME", ".cache").join("browser.sock")
}

#[cfg(target_os = "macos")]
pub fn default_socket_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(home)
        .join("Library/Caches/co.anomaly.opencode")
        .join(format!("browser-{uid}.sock"))
}

/// The app always passes `--socket`; this is for running the engine by hand.
#[cfg(windows)]
pub fn default_socket_path() -> PathBuf {
    std::env::temp_dir().join("co.anomaly.opencode").join("browser.sock")
}
