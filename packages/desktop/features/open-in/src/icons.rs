//! Native OS app-bundle path discovery and off-thread icon rasterization for Open in apps
//! without static vector marks in `rune_theme_opencode::app_icons` (such as macOS Finder,
//! Terminal, TextMate, Warp, and Xcode).

#[cfg(target_os = "macos")]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rune::{Image, ImageCache, Waker};

#[cfg(target_os = "macos")]
use crate::{APPS, Detected, FILE_MANAGER, FINDER};

#[cfg(target_os = "macos")]
const FINDER_BUNDLE_ID: &str = "com.apple.finder";

/// Guaranteed macOS system bundle paths for built-in apps without static SVG marks, used before
/// background detection finishes.
pub(crate) fn default_bundle_path(icon_id: &str) -> Option<&'static Path> {
    #[cfg(target_os = "macos")]
    {
        match icon_id {
            FINDER => Some(Path::new("/System/Library/CoreServices/Finder.app")),
            "terminal" => Some(Path::new("/System/Applications/Utilities/Terminal.app")),
            _ => None,
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = icon_id;
        None
    }
}

/// Queries macOS LaunchServices (`NSWorkspace`) in one `osascript` call for both installed apps
/// and their on-disk `.app` bundle paths (including Finder).
#[cfg(target_os = "macos")]
pub(crate) fn detect_macos(bundles: &[&'static str]) -> Detected {
    let list = std::iter::once(FINDER_BUNDLE_ID)
        .chain(bundles.iter().copied())
        .map(|b| format!("\"{b}\""))
        .collect::<Vec<_>>()
        .join(",");
    let script = format!(
        "ObjC.import('AppKit');var w=$.NSWorkspace.sharedWorkspace;[{list}].map(function(i){{var u=w.URLForApplicationWithBundleIdentifier(i);if(u.isNil())return '';var p=u.path;return (!p||p.isNil())?i:i+'\\t'+ObjC.unwrap(p)}}).filter(Boolean).join('\\n')"
    );
    let out = crate::run(std::process::Command::new("/usr/bin/osascript").args(["-l", "JavaScript", "-e", &script]))
        .unwrap_or_default();
    parse_macos_detected(bundles, &out)
}

#[cfg(target_os = "macos")]
fn parse_macos_detected(bundles: &[&'static str], out: &str) -> Detected {
    let mut by_bundle: HashMap<&str, Option<&str>> = HashMap::new();
    for line in out.lines() {
        if let Some((bundle, path)) = line.split_once('\t') {
            by_bundle.insert(bundle, (!path.is_empty()).then_some(path));
        } else if !line.is_empty() {
            by_bundle.entry(line).or_insert(None);
        }
    }
    let mut bundle_paths = HashMap::new();
    if let Some(Some(path)) = by_bundle.get(FINDER_BUNDLE_ID).copied() {
        bundle_paths.insert(FILE_MANAGER.1, PathBuf::from(path));
    }
    let mut apps = Vec::new();
    for &bundle in bundles {
        if let Some(path_opt) = by_bundle.get(bundle).copied() {
            apps.push(bundle);
            if let Some(path) = path_opt
                && let Some(app) = APPS.iter().find(|a| a.open_with == bundle)
            {
                bundle_paths.insert(app.icon, PathBuf::from(path));
            }
        }
    }
    Detected { apps, bundle_paths }
}

/// Cached native app-bundle icons (`ImageCache::app_icon_scaled`) keyed by `(bundle_path, scale)`.
#[derive(Default)]
pub(crate) struct NativeIconStore {
    cache: Option<ImageCache>,
    images: Vec<(PathBuf, u32, Image)>,
}

impl NativeIconStore {
    pub(crate) fn set_waker(&mut self, waker: Waker) {
        self.cache = Some(ImageCache::new(waker));
        self.images.clear();
    }

    pub(crate) fn get_or_load(&mut self, path: &Path, scale: f32, waker: &Option<Waker>) -> Option<Image> {
        let scale_int = if scale.is_finite() { scale.clamp(2.0, 4.0).round() as u32 } else { 2 };
        if let Some((_, _, img)) = self.images.iter().find(|(p, s, _)| p.as_path() == path && *s == scale_int) {
            return img.error().is_none().then(|| img.clone());
        }
        let cache = self
            .cache
            .get_or_insert_with(|| ImageCache::new(waker.clone().unwrap_or_else(|| Arc::new(|| {}))));
        let img = cache.app_icon_scaled(path, 16.0, scale_int as f32);
        let ok = img.error().is_none();
        self.images.push((path.to_path_buf(), scale_int, img.clone()));
        ok.then_some(img)
    }
}
