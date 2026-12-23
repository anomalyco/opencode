// Checks that dialogs take one of Desktop's three DialogSize presets (`opencode_ui::dialog::DialogSize`,
// re-exported as `session_view::dialog::DialogSize`) instead of hardcoding dialog-scale dimensions.
// Runs on Bun or Node >= 18. Usage: scripts/dialog-size.sh
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { gitLsFiles, isMain } from "./rust-scan.mjs";

const defaultRoot = join(fileURLToPath(new URL("../..", import.meta.url)));

const accepts = (f) => f !== "crates/opencode-ui/src/dialog.rs";
const ROLE_RE = /role\("(alert)?dialog"\)/;
const N = "(3[89][0-9]|[4-9][0-9]{2}|[0-9]{4,})(\\.[0-9]*)?";
const SIZE_RE = new RegExp(
  `\\.(w|h|max_w|max_h)\\(\\s*${N}\\s*\\)` +
    `|const ([A-Z_]+_)?(W|H|WIDTH|HEIGHT): f32 = ${N}\\s*;` +
    `|\\((win_w|win_h)\\s*-\\s*[0-9]+(\\.[0-9]*)?\\)\\s*(\\.min\\(|/)`,
);

export function createDialogSizeCheck({ log = console.log, error = console.error } = {}) {
  let found = 0;
  return {
    accepts,
    visit(f, text, shared) {
      if (!accepts(f)) return;
      if (!text.includes('dialog")') || !ROLE_RE.test(text)) return;

      const lines = shared ? shared.getLines() : text.split(/\r?\n/);
      for (let i = 0; i < lines.length; i++) {
        const line = lines[i];
        if (/^\s*\/\//.test(line)) continue;
        if (line.includes("// dialog-size: ok")) continue;
        if (SIZE_RE.test(line)) {
          const compact = line.trim().replace(/\s+/g, " ");
          error(`  ERROR  ${f}:${i + 1}  choose a DialogSize preset instead of sizing the dialog: ${compact}`);
          found++;
        }
      }
    },
    finish() {
      log(`dialog size: errors: ${found}`);
      return found > 0 ? 1 : 0;
    },
  };
}

export function runDialogSize(options = {}) {
  const root = options.root ?? defaultRoot;
  const check = createDialogSizeCheck(options);
  for (const f of gitLsFiles(root, "apps/*.rs", "crates/*.rs", "features/*.rs")) {
    if (!accepts(f)) continue;
    let text;
    try { text = readFileSync(join(root, f), "utf8"); } catch (err) { if (err?.code === "ENOENT") continue; throw err; }
    check.visit(f, text);
  }
  return check.finish();
}

if (isMain(import.meta.url)) {
  const status = runDialogSize();
  if (status) process.exit(status);
}
