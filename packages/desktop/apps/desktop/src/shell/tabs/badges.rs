//! The `tab-badges` scene: sidebar tabs whose projects are easy to get wrong, from Kit's own
//! tabs (Oct 30). A repo whose sessions keep an old project ID, a worktree under a folder of
//! worktrees that was once opened as a project, two repos under a parent folder (`~/code`) that
//! was once opened, each with the server's own icon, and a subfolder holding another app's icon.

use std::path::{Path, PathBuf};

use opencode_kit::model::{parse_projects, parse_session};
use serde_json::{Value, json};

use crate::App;
use crate::tabs::Tab;

/// Minimal valid ICNS (`icp4`) wrapping a 16×16 opaque `#131010` RGBA8 PNG (98 B), written two
/// folders down in the repos below so the icon finder (`icns_png`) finds and decodes a stray
/// embedded app icon without embedding the 57,479 B `stray-icon.icns` asset.
const STRAY_ICON: &[u8] = &[
    // ICNS header (magic + 98 B total) and `icp4` entry header (type + 90 B).
    0x69, 0x63, 0x6e, 0x73, 0x00, 0x00, 0x00, 0x62, 0x69, 0x63, 0x70, 0x34, 0x00, 0x00, 0x00, 0x5a,
    // PNG signature.
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
    // IHDR (16×16, 8-bit RGBA, CRC-32).
    0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x10,
    0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0xf3, 0xff, 0x61,
    // IDAT (zlib-compressed filter-0 solid `#131010ff` scanlines, 25 B, CRC-32).
    0x00, 0x00, 0x00, 0x19, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x10, 0x16, 0x10, 0xf8, 0x4f,
    0x09, 0x66, 0x18, 0x35, 0x60, 0xd4, 0x80, 0x51, 0x03, 0x86, 0x8b, 0x01, 0x00, 0x56, 0x64, 0x32,
    0x10, 0x72, 0x41, 0x7a, 0x24,
    // IEND (CRC-32).
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

const SIGNAL_SVG: &str = "PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAxNiAxNiI+PHJlY3Qgd2lkdGg9IjE2IiBoZWlnaHQ9IjE2IiBmaWxsPSIjMTExIi8+PGNpcmNsZSBjeD0iOCIgY3k9IjgiIHI9IjQiIGZpbGw9IiNmZjdhMWEiLz48L3N2Zz4=";
const PICKS_SVG: &str = "PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAxNiAxNiI+PHJlY3Qgd2lkdGg9IjE2IiBoZWlnaHQ9IjE2IiBmaWxsPSIjMTMxMDEwIi8+PHJlY3QgeD0iNCIgeT0iMyIgd2lkdGg9IjgiIGhlaWdodD0iMTAiIGZpbGw9IiNmZmYiLz48cmVjdCB4PSI2IiB5PSI3IiB3aWR0aD0iNCIgaGVpZ2h0PSI0IiBmaWxsPSIjNWE1ODU4Ii8+PC9zdmc+";

/// Where the scene's folders live: real ones, so a directory walk has something to find.
pub(crate) fn root() -> PathBuf {
    std::env::temp_dir().join("rune-desktop-tab-badges")
}

fn stray_icon(repo: &Path) {
    let dir = repo.join("apps/desktop/assets");
    std::fs::create_dir_all(&dir).ok();
    std::fs::write(dir.join("icon.icns"), STRAY_ICON).ok();
}

fn project(id: &str, dir: &str, icon: Option<&str>) -> Value {
    let mut p = json!({ "id": id, "canonical": dir, "vcs": "git", "time": { "created": 1, "updated": 1 }, "sandboxes": [] });
    if let Some(svg) = icon {
        p["icon"] = json!({ "url": (["data:image/svg+xml;base64,", svg].concat()) });
    }
    p
}

/// The scene's sessions: (id, title, project ID, directory).
pub(crate) fn sessions(root: &str) -> [(&'static str, &'static str, &'static str, String); 4] {
    [
        ("ses_badge_beacon", "BEACON", "beac0001", [root, "/beacon"].concat()),
        ("ses_badge_feature", "BEACON FEATURE", "beac0002", [root, "/worktrees/beacon-feature"].concat()),
        ("ses_badge_signal", "SIGNAL", "s1gn0001", [root, "/signal"].concat()),
        ("ses_badge_ios", "SIGNAL IOS", "p1ck0001", [root, "/signal-ios-loading"].concat()),
    ]
}

pub(crate) fn scene(s: &mut App) {
    let root = root();
    let r = root.to_string_lossy().into_owned();
    for repo in ["beacon", "signal", "signal-ios-loading", "worktrees/beacon-feature"] {
        std::fs::create_dir_all(root.join(repo)).ok();
    }
    stray_icon(&root.join("beacon"));
    stray_icon(&root.join("signal"));
    let projects = json!([
        // `~/code`, opened once: every repo below sits inside it.
        project("c0de0000", &r, None),
        // The folder of worktrees, opened once.
        project("w0rk0000", &[r.as_str(), "/worktrees"].concat(), None),
        // The repo, its sessions still on the project ID it had before it moved.
        project("beac0002", &[r.as_str(), "/beacon"].concat(), None),
        project("beac0001", &[r.as_str(), "/old/beacon-rewrite"].concat(), None),
        // Repos now in a folder of another name, each with the server's icon.
        project("s1gn0001", &[r.as_str(), "/voice"].concat(), Some(SIGNAL_SVG)),
        project("p1ck0001", &[r.as_str(), "/signal-ios-picks"].concat(), Some(PICKS_SVG)),
    ]);
    s.projects.extend(parse_projects(&projects));
    let mut tabs = s.tabs.first().cloned().into_iter().collect::<Vec<_>>();
    for (id, title, project, directory) in sessions(&r) {
        let info = json!({ "id": id, "projectID": project, "title": title, "location": { "directory": directory }, "time": { "created": 1, "updated": 1 } });
        s.sessions.push(parse_session(&info));
        tabs.push(Tab::session(id, title, directory));
    }
    *s.tabs = tabs;
}

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [("tab-badges", scene)]);

