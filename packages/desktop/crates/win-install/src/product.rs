//! The identity a build installs under: what people see, and the ids Windows keys it by.

/// The app's executable in the install root.
pub const EXE: &str = "opencode-desktop.exe";
/// Who Apps & features and the exe's version resource (CompanyName) say made the app: `OpenCode`,
/// as OpenCode Desktop shows in both. A display name only; the signature the updater trusts is
/// the certificate's (`updater::windows::EXPECTED_PUBLISHER` in the app).
pub const PUBLISHER: &str = "OpenCode";
pub const HOMEPAGE: &str = "https://opencode.ai";
/// The production scheme and app ID from `packages/desktop/electron-builder.config.ts`.
pub const OPENCODE_SCHEME: &str = "opencode";
pub const STABLE_ID: &str = "ai.opencode.desktop";
/// The id prefix for Rune builds other than production.
pub(crate) const FAMILY: &str = "anomaly.opencode-rune";

/// The release channel `channel` names when it is an app of its own beside dev's: `stable` or
/// `beta`, as OpenCode Desktop ships Dev, Beta and its production app side by side, each under
/// its own name, AppUserModelID, scheme, install folder and data folder
/// (`electron-builder.config.ts`). Dev keeps the family's own identity, so every dev install
/// updates in place.
pub fn side_by_side(channel: Option<&str>) -> Option<&'static str> {
    match channel {
        Some("stable") => Some("stable"),
        Some("beta") => Some("beta"),
        _ => None,
    }
}

/// The name a build of `channel` shows when its title isn't set: `OpenCode (Rune)` for dev and
/// local builds, `OpenCode` for stable (the production app), and the channel after the dev name
/// for beta, so their Start menu entries and Apps & features entries differ from dev's.
pub fn default_name(channel: Option<&str>) -> &'static str {
    match side_by_side(channel) {
        Some("stable") => "OpenCode",
        Some(_) => "OpenCode (Rune) Beta",
        None => "OpenCode (Rune)",
    }
}

fn default_id(channel: Option<&str>) -> &'static str {
    match channel {
        Some("stable") => STABLE_ID,
        Some("beta") => "anomaly.opencode-rune.beta",
        None | Some("" | "local") => "anomaly.opencode-rune.dev",
        _ => FAMILY,
    }
}

fn default_scheme(channel: Option<&str>) -> &'static str {
    match channel {
        Some("stable") => OPENCODE_SCHEME,
        Some("beta") => "opencode-rune-beta",
        None | Some("" | "local") => "opencode-rune-dev",
        _ => "opencode-rune",
    }
}

/// One build's identity: its name, its AppUserModelID and its own URL scheme, from the same
/// environment variables the release workflows set for every artifact of a build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Product {
    name: String,
    folder: String,
    id: String,
    scheme: String,
    version: String,
}

impl Product {
    /// The build's identity from its compile-time environment (`OPENCODE_RUNE_WINDOW_TITLE`,
    /// `OPENCODE_RUNE_BUNDLE_ID`, `OPENCODE_RUNE_BUILD_CHANNEL`, `OPENCODE_RUNE_URL_SCHEME`). A
    /// local build (no channel, or `local`) has its own id and scheme, so it never takes a
    /// release's notifications, links or taskbar button. Stable and beta have their own
    /// ([`side_by_side`]); dev keeps the family's.
    pub fn from_build(title: Option<&str>, bundle_id: Option<&str>, channel: Option<&str>, scheme: Option<&str>, version: &str) -> Product {
        fn set(v: Option<&str>) -> Option<&str> {
            v.filter(|v| !v.is_empty())
        }
        let name = set(title).unwrap_or_else(|| default_name(channel));
        // Stable's name is the plain `OpenCode`, which is also the folder OpenCode Desktop installs
        // under, so its install folder keeps the name it had until its location is decided on its own.
        let folder_name = if set(title).is_none() && side_by_side(channel) == Some("stable") { STABLE_FOLDER_NAME } else { name };
        Product {
            name: name.to_owned(),
            folder: folder_of(folder_name),
            id: set(bundle_id).unwrap_or_else(|| default_id(channel)).to_owned(),
            scheme: set(scheme).unwrap_or_else(|| default_scheme(channel)).to_ascii_lowercase(),
            version: version.to_owned(),
        }
    }

    /// What people see: the Start menu entry, Apps & features, the toasts' sender.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The AppUserModelID: the taskbar button, the toasts, and the uninstall entry's key.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The app's own URL scheme: toast clicks (`<scheme>://notification/…`) and the app's links.
    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    /// The namespace for single-instance locks. The data folder identifies the instance within it.
    pub fn family(&self) -> &str {
        FAMILY
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// The same build under another AppUserModelID: a harness run's scratch identity, so its
    /// taskbar button, jump list and toasts (and any registration a proof writes for them) are
    /// its own, never an install's or another run's.
    pub fn with_id(mut self, id: impl Into<String>) -> Product {
        self.id = id.into();
        self
    }

    /// The COM class of the app's toast activator (`{xxxxxxxx-xxxx-4xxx-8xxx-xxxxxxxxxxxx}`): one
    /// per AppUserModelID, the same in every build of it, from the id's FNV-1a hash. The install
    /// registers it (`CustomActivator`, `LocalServer32`); the app serves it while it runs.
    pub fn toast_activator(&self) -> String {
        let hash = self.id.bytes().fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128, |h, b| (h ^ u128::from(b)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b));
        let h = (hash & !(0xf << 76) | (0x4 << 76)) & !(0x3 << 62) | (0x2 << 62);
        format!("{{{:08x}-{:04x}-{:04x}-{:04x}-{:012x}}}", h >> 96, (h >> 80) & 0xffff, (h >> 64) & 0xffff, (h >> 48) & 0xffff, h & 0xffff_ffff_ffff)
    }
    /// The install folder's name: the name without parentheses (`OpenCode Rune`).
    pub fn folder(&self) -> String {
        self.folder.clone()
    }
}

/// What stable's install folder is made from, as its name was before it became `OpenCode`.
const STABLE_FOLDER_NAME: &str = "OpenCode (Rune) Stable";

fn folder_of(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut need_space = false;
    for ch in name.chars() {
        if matches!(ch, '(' | ')') {
            continue;
        }
        if ch.is_whitespace() {
            need_space = !out.is_empty();
        } else {
            if need_space {
                out.push(' ');
                need_space = false;
            }
            out.push(ch);
        }
    }
    out
}
