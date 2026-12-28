//! Extension-filtered frame-tree parser for `browser.frames` and target inspection
//! (`packages/gui-plugins/src/browser/chromium.ts:2035-2075`).

use std::collections::HashSet;

use browser_policy::extension_origin;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::truncate_chars;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameInfo {
    pub id: String,
    #[serde(rename = "parentID", skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub url: String,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct ParsedFrameTree {
    /// Allowed page frames only (every extension frame and its subtree is omitted).
    pub frames: Vec<FrameInfo>,
    /// Frame IDs excluded because they (or an ancestor) belong to a browser extension.
    pub extension_frame_ids: HashSet<String>,
}

/// Parses a CDP `Page.getFrameTree` result, stripping any extension-originated frame and its
/// descendants so agent tools can never list, snapshot, evaluate, or wait inside extension UI.
pub fn parse_frame_tree(result: &Value) -> ParsedFrameTree {
    let mut out = ParsedFrameTree::default();
    if let Some(root) = result.get("frameTree") {
        walk(root, None, false, &mut out);
    }
    out
}

fn str_field<'a>(frame: &'a Value, key: &str) -> &'a str {
    frame.get(key).and_then(Value::as_str).unwrap_or("")
}

fn walk(node: &Value, parent_id: Option<&str>, in_ext: bool, out: &mut ParsedFrameTree) {
    let Some(frame) = node.get("frame") else { return };
    // Borrow the frame's fields from the CDP value and allocate only what is kept: an extension
    // frame owns just its ID, and a page frame's URL and name are copied once by `truncate_chars`.
    let id = str_field(frame, "id");
    let url = str_field(frame, "url");
    let ext = in_ext || extension_origin(url);
    if ext {
        if !id.is_empty() {
            out.extension_frame_ids.insert(id.to_owned());
        }
    } else if !id.is_empty() {
        out.frames.push(FrameInfo {
            id: id.to_owned(),
            parent_id: parent_id.map(str::to_owned),
            url: truncate_chars(url, 100_000),
            name: truncate_chars(str_field(frame, "name"), 2_048),
        });
    }
    if let Some(children) = node.get("childFrames").and_then(Value::as_array) {
        let next_parent = if ext || id.is_empty() { None } else { Some(id) };
        for child in children {
            walk(child, next_parent, ext, out);
        }
    }
}
