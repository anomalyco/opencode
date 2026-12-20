//! Declarative plugin capability bitmask (`plugin.toml` `capabilities = [...]`), tier privilege
//! policy, and human-readable labels for trust prompts and host denial diagnostics.

#![forbid(unsafe_code)]

use opencode_plugin_spec::{Capability, Manifest};

use crate::sources::Tier;

/// Compact bitmask of declared [`Capability`] flags (contract `1.20`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CapabilitySet(u16);

impl CapabilitySet {
    /// No privileged capabilities (UI and read-only access only).
    pub const EMPTY: Self = Self(0);

    /// Every capability defined by the host contract.
    pub const ALL: Self = Self((1u16 << 14) - 1);

    const fn bit(cap: Capability) -> u16 {
        match cap {
            Capability::Process => 1 << 0,
            Capability::Network => 1 << 1,
            Capability::WorkspaceWrite => 1 << 2,
            Capability::Terminal => 1 << 3,
            Capability::ServerWrite => 1 << 4,
            Capability::Servers => 1 << 5,
            Capability::Secrets => 1 << 6,
            Capability::Embeds => 1 << 7,
            Capability::Windows => 1 << 8,
            Capability::Microphone => 1 << 9,
            Capability::ClipboardRead => 1 << 10,
            Capability::Power => 1 << 11,
            Capability::ServerRpc => 1 << 12,
            Capability::Shaders => 1 << 13,
        }
    }

    /// Builds a capability set from an iterator of [`Capability`] values.
    #[allow(clippy::should_implement_trait)]
    pub fn from_iter(caps: impl IntoIterator<Item = Capability>) -> Self {
        let mut set = Self::EMPTY;
        for cap in caps {
            set.insert(cap);
        }
        set
    }

    /// The capabilities explicitly declared in `manifest.capabilities` (without tier expansion).
    pub fn declared(manifest: &Manifest) -> Self {
        Self::from_iter(manifest.capabilities.iter().copied())
    }

    /// Effective runtime capabilities for `manifest` at `tier`.
    ///
    /// Built-in, `--plugin-dir` dev, and explicit built-in override tiers receive host
    /// capabilities; third-party installed (`Tier::User`) and package (`Tier::Package`) plugins
    /// are fail-closed default-deny and receive only what `manifest.capabilities` declares.
    pub fn from_manifest(manifest: &Manifest, tier: Tier) -> Self {
        if is_privileged_tier(tier) {
            Self::ALL
        } else {
            Self::declared(manifest)
        }
    }

    /// Adds `cap` to this set.
    #[inline]
    pub fn insert(&mut self, cap: Capability) {
        self.0 |= Self::bit(cap);
    }

    /// Whether `cap` is present in this set.
    #[inline]
    pub const fn contains(self, cap: Capability) -> bool {
        (self.0 & Self::bit(cap)) != 0
    }

    /// Whether no privileged capabilities are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Number of capabilities in this set.
    #[inline]
    pub const fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    /// Iterates set capabilities in canonical contract order (`Capability::ALL`).
    pub fn iter(self) -> impl Iterator<Item = Capability> {
        Capability::ALL.iter().copied().filter(move |&cap| self.contains(cap))
    }
}

/// Whether `tier` holds built-in host privileges (bundled built-ins, `--plugin-dir` local dev,
/// and explicit `plugins-override/` built-in replacements).
///
/// Third-party installed (`Tier::User`) and package (`Tier::Package`) plugins are fail-closed
/// default-deny and never hold built-in admin privileges.
#[inline]
pub const fn is_privileged_tier(tier: Tier) -> bool {
    matches!(tier, Tier::Bundled | Tier::Dev | Tier::Override)
}

/// Whether a plugin at `tier` with effective `capabilities` is allowed to invoke `cap`.
#[inline]
pub const fn allows(tier: Tier, capabilities: CapabilitySet, cap: Capability) -> bool {
    is_privileged_tier(tier) || capabilities.contains(cap)
}

/// Whether `cap` grants high-impact access (process execution, network, filesystem writes,
/// terminals, server mutations, or OS keychain secrets) for visual emphasis in trust UI.
#[inline]
pub const fn is_high_impact(cap: Capability) -> bool {
    matches!(
        cap,
        Capability::Process
            | Capability::Network
            | Capability::WorkspaceWrite
            | Capability::Terminal
            | Capability::ServerWrite
            | Capability::Secrets
            | Capability::Shaders
    )
}

/// Translation key in `crates/opencode-i18n/locales/rune/en.json` describing `cap`.
pub const fn i18n_key(cap: Capability) -> &'static str {
    match cap {
        Capability::Process => "rune.plugins.trust.capabilities.process",
        Capability::Network => "rune.plugins.trust.capabilities.network",
        Capability::WorkspaceWrite => "rune.plugins.trust.capabilities.workspaceWrite",
        Capability::Terminal => "rune.plugins.trust.capabilities.terminal",
        Capability::ServerWrite => "rune.plugins.trust.capabilities.serverWrite",
        Capability::Servers => "rune.plugins.trust.capabilities.servers",
        Capability::Secrets => "rune.plugins.trust.capabilities.secrets",
        Capability::Embeds => "rune.plugins.trust.capabilities.embeds",
        Capability::Windows => "rune.plugins.trust.capabilities.windows",
        Capability::Microphone => "rune.plugins.trust.capabilities.microphone",
        Capability::ClipboardRead => "rune.plugins.trust.capabilities.clipboardRead",
        Capability::Power => "rune.plugins.trust.capabilities.power",
        Capability::ServerRpc => "rune.plugins.trust.capabilities.serverRpc",
        Capability::Shaders => "rune.plugins.trust.capabilities.shaders",
    }
}

/// Default English description of `cap` for non-localized diagnostics and fallbacks.
pub const fn label(cap: Capability) -> &'static str {
    match cap {
        Capability::Process => "Run local programs and handle credential prompts",
        Capability::Network => "Send HTTP and WebSocket network requests",
        Capability::WorkspaceWrite => "Create, edit, delete, or export workspace files",
        Capability::Terminal => "Create and control workspace terminals",
        Capability::ServerWrite => "Send actions and mutations to OpenCode servers",
        Capability::Servers => "Add server sources and switch connected servers",
        Capability::Secrets => "Read and store secrets in the system keychain",
        Capability::Embeds => "Open and control embedded web views and browser tabs",
        Capability::Windows => "Open and control auxiliary app windows",
        Capability::Microphone => "Record audio from your microphone",
        Capability::ClipboardRead => "Read content from your clipboard",
        Capability::Power => "Keep the display or system awake",
        Capability::ServerRpc => "Call server plugin RPC methods",
        Capability::Shaders => "Run custom GPU fragment shaders (WGSL)",
    }
}

/// Formats a comma-separated summary of declared capability tokens (empty when read-only).
pub fn summary(caps: CapabilitySet) -> String {
    caps.iter().map(Capability::as_str).collect::<Vec<_>>().join(", ")
}

/// Runtime error raised when a third-party plugin invokes an API without declaring `cap`.
pub fn denied_error(plugin_id: &str, api: &str, cap: Capability) -> String {
    format!(
        "{api}: plugin {plugin_id:?} does not declare required capability {:?} in plugin.toml",
        cap.as_str()
    )
}

/// Runtime error raised when a third-party plugin invokes a built-in-only administrative API.
pub fn builtin_only_error(plugin_id: &str, api: &str) -> String {
    format!("{api}: reserved for built-in plugins (denied for plugin {plugin_id:?})")
}