//! The changes a script made to files (`session-ui/src/tools/tool-renderer.tsx`'s
//! `ScriptChanges`, `timeline-next.css:48-88`, `opencode#67341`):
//! each changed file renders as its own separate rounded card separated by `CARD_GAP` (`16 pt` /
//! `--timeline-gap-s`), merging repeated diff-bearing changes to the same path under one card
//! ([`super::files::group`]). A change without a diff (past the size cap, a binary file, counts
//! alone) renders as a 32 pt bordered counts card ([`super::files::counts_row`]), also separated
//! by `CARD_GAP`.

use opencode_kit::model::ToolStatus;
use rune::{El, col};
use serde_json::{Value, json};

use super::{Call, Ctx};
use crate::TimelineHost;
use crate::palette::Pal;

/// The id of the change at offset `index` of script `script` in assistant message `msg`: its
/// card's call and disclosure key. Providers can reuse a call id across messages, so the message
/// is part of it. A key holds no `/`, so the path stays out of it.
pub fn change_id(msg: &str, script: &str, index: usize) -> String {
    format!("{msg}-{script}-file-{index}")
}

/// Whether change `file` draws as a card rather than a row of counts, as `changedFileDiff`
/// reads it: a patch with lines in it.
pub fn is_card(file: &Value) -> bool {
    use crate::activity::rules::count;
    file["patch"].is_string() && (count(&file["additions"]) > 0 || count(&file["deletions"]) > 0)
}

/// The one-file patch call's metadata change `file` draws through, built only when its card does.
fn payload(file: &Value) -> Value {
    use crate::activity::rules::count;
    let status = file["status"].as_str().unwrap_or("modified");
    json!({ "files": [{ "file": file["file"], "patch": file["patch"], "additions": count(&file["additions"]), "deletions": count(&file["deletions"]), "status": status }] })
}

/// Between a patch group and whatever is beside it, and between a script's changes and the files
/// edited beside them: `--timeline-gap-s` (`timeline-next.css`).
pub const CARD_GAP: f32 = 16.0;

/// Where each script's Output row goes under `full_codemode` (`scriptOutputLayout`,
/// `packages/session-ui/src/timeline/script-output.ts`): after its last change when its changes
/// draw right after it, else under its steps.
#[derive(Default)]
pub struct OutputPlacement<'a> {
    /// Script part IDs whose Output row moves after their changes.
    pub after_changes: std::collections::HashSet<&'a str>,
    /// Keyed by `change_id(msg, script, index)`: the script ID and trimmed output text to draw
    /// right after that change.
    pub output_after: std::collections::HashMap<String, (&'a str, String)>,
}

/// A script's changes, `(msg, script, index, file)` in order (`timeline-next/row.tsx:70-85`,
/// `timeline-next.css:48-88`). Each entry in `metadata.files` renders as its own individual
/// rounded card (diff accordion or 32 pt bordered counts card), separated by [`CARD_GAP`] (`16 pt`),
/// without merging multiple edits to the same path across separate script steps.
pub fn changes<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx,
    list: &[(&str, &str, usize, &Value)],
    output_after: &std::collections::HashMap<String, (&str, String)>,
) -> El {
    let mut out = col().key("script-changes").w_full();
    let mut has_above = false;
    for &(msg, script, index, file) in list {
        let id = change_id(msg, script, index);
        let item = if is_card(file) {
            let probe = Call {
                id: &id,
                name: "patch",
                status: &ToolStatus::Completed,
                input: &Value::Null,
                metadata: file,
            };
            let drawn = super::cached(s, p, cx, &[probe], || {
                let metadata = payload(file);
                let call = Call { metadata: &metadata, ..probe };
                super::files::group(s, p, cx, &[call])
            });
            col().key(format!("change-{id}")).w_full().child(drawn)
        } else {
            super::files::counts_row(s, p, cx, format!("change-{id}"), file)
        };
        // Both patch cards and 32 pt bordered counts cards separate by CARD_GAP (timeline-next.css:48-51).
        out = out.child(if has_above { item.mt(CARD_GAP) } else { item });
        has_above = true;
        if let Some((script_id, text)) = output_after.get(&id).filter(|(_, t)| !t.is_empty()) {
            // `margin-top: calc(var(--timeline-gap-m) - var(--execute-line-trim))` (20 - 2 = 18 pt, `timeline-next.css:80`, `opencode#67434`).
            out = out.child(super::execute::output_row(s, p, cx.session, script_id, text, true).mt(crate::timeline::rhythm::M - 2.0));
        }
    }
    out
}
