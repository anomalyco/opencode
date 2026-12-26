// Checks high-signal app-side descender-clipping patterns that Rune's text_clip cannot fix on its own:
//   1. Tight monospace line-height (`TOOL_CODE.lh(<17)` or `.mono()` `TextStyle` with `lh / size < 1.28`)
//      combined with `.truncate_fade` or `.live_text`.
//   2. Single-line `text_input(` / `field(` combining `.single_line()` with `.truncate_fade` without
//      a `lh >= 20` line box (or explicit `.h(>= 20)` / smaller font with >= 2 pt headroom).
//   3. 2D horizontal-fade `clip_fade_linear(l, 0.0, r, 0.0)` or tight `row()...clip_soft(0.0)`
//      hugging `text(...)` without vertical ink clearance (`.h(>= 20)`, `.h_full()`,
//      `.min_h(>= 20)`, `.py(...)`, `.pt(...)+.pb(...)`, `.size(_, >= 20)`, or top+bottom
//      `.pin(...)`). Single-axis `.clip_x()`, `.clip_fade_x(...)`, `.clip_fade_x_edges(...)`,
//      and `.clip_fade_x_linear(...)` inherit vertical clip bounds from the enclosing ancestor
//      and are safe horizontal-only clippers without vertical padding workarounds.
//
// Add `// text-clip: ok` on the flagged line (or immediately above it) to opt out intentionally.
// Runs on Bun or Node >= 18. Usage: node scripts/guardrails/text-clip.mjs
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { extractBalanced, gitLsFiles, isMain, splitTopLevel, stripRust } from "./rust-scan.mjs";

const defaultRoot = join(fileURLToPath(new URL("../..", import.meta.url)));

const SKIP = [
  "apps/desktop/src/shell/perf/",
  "apps/desktop/src/plugin_host/native/perf.rs",
  "apps/browser-engine/",
  "apps/office-engine/",
];
const accepts = (f) => !SKIP.some((p) => f === p || f.startsWith(p));

const QUICK_RE = /\bTOOL_CODE\b|\.(?:mono|single_line|clip_fade_linear|clip_soft)(?:\s|\/\/[^\n]*\n)*\(/;
const ZERO_RE = /^0+(?:\.0*)?(?:_?f32)?$/;
const NUM_RE = /^([0-9]+(?:\.[0-9]+)?)(?:_?f32)?$/;

function buildLineIndex(src) {
  const starts = [0];
  for (let i = 0; i < src.length; i++) {
    if (src[i] === "\n") starts.push(i + 1);
  }
  return (idx) => {
    let lo = 0;
    let hi = starts.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (starts[mid] <= idx) lo = mid;
      else hi = mid - 1;
    }
    return lo + 1;
  };
}

function isZeroExpr(s) {
  return ZERO_RE.test(s.trim());
}

function parseNum(s) {
  const m = s.trim().match(NUM_RE);
  return m ? Number(m[1]) : null;
}

function escapeOk(rawLines, lineNum) {
  const cur = rawLines[lineNum - 1] ?? "";
  const prev = rawLines[lineNum - 2] ?? "";
  return cur.includes("// text-clip: ok") || prev.includes("// text-clip: ok");
}

// Extracts the single fluent expression / statement around `pos` at balanced paren/bracket/brace depth.
function extractExpr(src, pos) {
  let start = pos;
  let dp = 0, db = 0, dk = 0;
  while (start > 0) {
    const c = src[start - 1];
    if (c === ")") dp++;
    else if (c === "(") {
      if (dp === 0) break;
      dp--;
    } else if (c === "}") db++;
    else if (c === "{") {
      if (db === 0) break;
      db--;
    } else if (c === "]") dk++;
    else if (c === "[") {
      if (dk === 0) break;
      dk--;
    } else if (dp === 0 && db === 0 && dk === 0) {
      if (c === ";" || c === ",") break;
      if (c === ">" && src[start - 2] === "=") break;
      if (c === "=" && src[start - 2] !== "=" && src[start - 2] !== "!" && src[start - 2] !== "<" && src[start - 2] !== ">" && src[start] !== ">" && src[start] !== "=") break;
    }
    start--;
  }

  let end = pos;
  dp = 0; db = 0; dk = 0;
  while (end < src.length) {
    const c = src[end];
    if (c === "(") dp++;
    else if (c === ")") {
      if (dp === 0) break;
      dp--;
    } else if (c === "{") db++;
    else if (c === "}") {
      if (db === 0) break;
      db--;
    } else if (c === "[") dk++;
    else if (c === "]") {
      if (dk === 0) break;
      dk--;
    } else if (dp === 0 && db === 0 && dk === 0) {
      if (c === ";" || c === ",") break;
    }
    end++;
  }
  return { text: src.slice(start, end), start, end };
}

// Finds the most recent `let [mut] <name> = <init>;` completed before `pos` within ~3000 chars
// (skipping an enclosing shadowing binding such as `let x = if cond { x } else { x.clip(...) };`).
function findLetInit(src, pos, name) {
  const winStart = Math.max(0, pos - 3000);
  const window = src.slice(winStart, pos);
  const re = new RegExp(`\\blet\\s+(?:mut\\s+)?${name}\\b(?:\\s*:[^=]+)?\\s*=`, "g");
  const matches = [];
  let m;
  while ((m = re.exec(window)) !== null) matches.push(m);
  for (let i = matches.length - 1; i >= 0; i--) {
    const eqEnd = winStart + matches[i].index + matches[i][0].length;
    const init = extractExpr(src, eqEnd);
    if (init.end <= pos) return init.text;
  }
  return "";
}

// Strips balanced `.child(...)` / `.children(...)` arguments so parent-level checks do not inspect children.
function stripChildArgs(expr) {
  let out = "";
  let i = 0;
  while (i < expr.length) {
    const m = expr.slice(i).match(/^\.(?:child|children)\s*\(/);
    if (m) {
      const open = i + m[0].length - 1;
      const bal = extractBalanced(expr, open, "(", ")");
      if (bal) {
        out += ".child()";
        i = bal.endIdx;
        continue;
      }
    }
    out += expr[i];
    i++;
  }
  return out;
}

// Collects `const NAME: ... = TextStyle::new(size, ...).lh(lh)...` and `.mono()` info per file.
function collectStyleConsts(src) {
  const styles = new Map();
  const re = /\b(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Z_][A-Z0-9_]*)\s*:[^=]*=\s*([^;]+);/g;
  let m;
  while ((m = re.exec(src)) !== null) {
    const [, name, rhs] = m;
    const lineIdx = m.index;
    const tc = rhs.match(/\bTOOL_CODE\s*\.\s*lh\s*\(\s*([^)]+)\s*\)/);
    if (tc) {
      const lh = parseNum(tc[1]);
      if (lh !== null) styles.set(name, { size: 13.0, lh, mono: true, idx: lineIdx, isToolCode: true });
      continue;
    }
    const ts = rhs.match(/\bTextStyle::new\s*\(\s*([^,]+),/);
    const lhM = rhs.match(/\.lh\s*\(\s*([^)]+)\s*\)/);
    if (ts && lhM) {
      const size = parseNum(ts[1]);
      const lh = parseNum(lhM[1]);
      if (size !== null && lh !== null) {
        styles.set(name, { size, lh, mono: /\.mono\s*\(\s*\)/.test(rhs), idx: lineIdx, isToolCode: false });
      }
    }
  }
  return styles;
}

const ANY_CLIP_RE = /\.(clip_x|clip_fade_x(?:_edges|_linear)?|clip_y|clip_soft|clip_fade(?:_linear)?)\s*\(/g;
const HORIZ_ONLY_CLIP_RE = /^clip_(?:x|fade_x(?:_edges|_linear)?)$/;

// Rune's `set_clip_with_axes` is last-call-wins: single-axis horizontal clips inherit vertical
// bounds from the enclosing ancestor, whereas 2D `clip_soft`/`clip_fade*` reset `ClipAxes::Both`.
function lastClipIsHorizontalOnly(chain) {
  const own = stripChildArgs(chain);
  let last = null;
  for (const m of own.matchAll(ANY_CLIP_RE)) {
    last = m[1];
  }
  return last !== null && HORIZ_ONLY_CLIP_RE.test(last);
}

function hasVerticalClearance(chain, constNums) {
  const own = stripChildArgs(chain);
  if (/\.h_full\s*\(\s*\)/.test(own)) return true;

  for (const m of own.matchAll(/\.(?:h|min_h)\s*\(/g)) {
    const bal = extractBalanced(own, m.index + m[0].length - 1, "(", ")");
    if (!bal) continue;
    const arg = bal.content.trim();
    const n = parseNum(arg) ?? constNums.get(arg) ?? null;
    if (n !== null && n >= 20.0) return true;
    // Additive padding on a line height, e.g. `line + 2.0 * PAD`.
    if (/\+\s*[0-9]/.test(arg) && !/line\s*$/.test(arg)) return true;
  }

  for (const m of own.matchAll(/\.size\s*\(/g)) {
    const bal = extractBalanced(own, m.index + m[0].length - 1, "(", ")");
    if (!bal) continue;
    const parts = splitTopLevel(bal.content);
    if (parts.length === 2) {
      const h = parseNum(parts[1]) ?? constNums.get(parts[1].trim()) ?? null;
      if (h !== null && h >= 20.0) return true;
    }
  }

  for (const m of own.matchAll(/\.py\s*\(/g)) {
    const bal = extractBalanced(own, m.index + m[0].length - 1, "(", ")");
    if (bal && bal.content.trim() && !isZeroExpr(bal.content)) return true;
  }

  let hasPt = false;
  let hasPb = false;
  for (const m of own.matchAll(/\.(pt|pb)\s*\(/g)) {
    const bal = extractBalanced(own, m.index + m[0].length - 1, "(", ")");
    if (bal && bal.content.trim() && !isZeroExpr(bal.content)) {
      if (m[1] === "pt") hasPt = true;
      else hasPb = true;
    }
  }
  if (hasPt && hasPb) return true;

  for (const m of own.matchAll(/\.pin\s*\(/g)) {
    const bal = extractBalanced(own, m.index + m[0].length - 1, "(", ")");
    if (!bal) continue;
    const parts = splitTopLevel(bal.content);
    if (parts.length === 4 && /^Some\s*\(/.test(parts[1].trim()) && /^Some\s*\(/.test(parts[3].trim())) {
      return true;
    }
  }

  return false;
}

function collectNumericConsts(src) {
  const nums = new Map();
  const re = /\b(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Z_][A-Z0-9_]*)\s*:\s*f32\s*=\s*([^;]+);/g;
  let m;
  while ((m = re.exec(src)) !== null) {
    const n = parseNum(m[2]);
    if (n !== null) nums.set(m[1], n);
  }
  return nums;
}

function hasFadeOrLive(expr) {
  return /\.truncate_fade(?:_width)?\s*\(|\.live_text\s*\(/.test(expr);
}

function identUsedWithFadeOrLive(src, name, afterIdx = 0) {
  const re = new RegExp(`\\.(?:font|live_text)\\s*\\([^)]*\\b${name}\\b`, "g");
  re.lastIndex = afterIdx;
  let m;
  while ((m = re.exec(src)) !== null) {
    const expr = extractExpr(src, m.index).text;
    if (hasFadeOrLive(expr)) return m.index;
  }
  return -1;
}

export function createTextClipCheck({ log = console.log, error = console.error } = {}) {
  let found = 0;

  function report(file, rawLines, line, msg) {
    if (escapeOk(rawLines, line)) return;
    const compact = (rawLines[line - 1] ?? "").trim().replace(/\s+/g, " ");
    error(`  ERROR  ${file}:${line}  ${msg}: ${compact}`);
    found++;
  }

  function visit(f, raw, shared) {
    if (!accepts(f)) return;
    if (
      !raw.includes("TOOL_CODE") &&
      !raw.includes(".mono") &&
      !raw.includes(".single_line") &&
      !raw.includes(".clip_fade_linear") &&
      !raw.includes(".clip_soft")
    ) return;
    if (!raw.includes("/*") && !QUICK_RE.test(raw)) return;

    const rawLines = shared ? shared.getLines() : raw.split(/\r?\n/);
    const src = shared ? shared.getCleanBlank() : stripRust(raw, { blankStrings: true });
    const lineOf = buildLineIndex(src);
    const styleConsts = collectStyleConsts(src);
    const numConsts = collectNumericConsts(src);

    // Rule 1a: Named `const` tight mono styles used with `.truncate_fade` / `.live_text`.
    for (const [name, st] of styleConsts) {
      if (!st.mono) continue;
      const tight = st.isToolCode ? st.lh < 17.0 : st.lh / st.size < 1.28;
      if (!tight) continue;
      const useIdx = identUsedWithFadeOrLive(src, name, 0);
      if (useIdx !== -1) {
        report(
          f,
          rawLines,
          lineOf(st.idx),
          `tight mono TextStyle \`${name}\` (${st.size}/${st.lh}, ratio ${(st.lh / st.size).toFixed(2)}) clips descenders under truncate_fade/live_text (use lh >= 20 or ratio >= 1.28)`,
        );
      }
    }

    // Rule 1b: Inline or `let`-bound `TOOL_CODE.lh(<17)` combined with `.truncate_fade` / `.live_text`.
    for (const m of src.matchAll(/\bTOOL_CODE\s*\.\s*lh\s*\(\s*([^)]+)\s*\)/g)) {
      const lh = parseNum(m[1]);
      if (lh === null || lh >= 17.0) continue;
      const lineStart = src.lastIndexOf("\n", m.index) + 1;
      const prefix = src.slice(lineStart, m.index);
      if (/\bconst\s+[A-Z_][A-Z0-9_]*\b/.test(prefix)) continue; // handled in 1a

      const expr = extractExpr(src, m.index).text;
      if (hasFadeOrLive(expr)) {
        report(
          f,
          rawLines,
          lineOf(m.index),
          `\`TOOL_CODE.lh(${lh})\` clips OpenMono descenders under truncate_fade/live_text (use \`TOOL_CODE\` 13/20)`,
        );
        continue;
      }
      const letM = prefix.match(/\blet\s+(?:mut\s+)?([a-z_][a-z0-9_]*)\b[^=]*=/);
      if (letM) {
        const useIdx = identUsedWithFadeOrLive(src, letM[1], m.index);
        if (useIdx !== -1 && useIdx - m.index < 1200) {
          report(
            f,
            rawLines,
            lineOf(m.index),
            `\`TOOL_CODE.lh(${lh})\` (\`${letM[1]}\`) clips OpenMono descenders under truncate_fade/live_text (use \`TOOL_CODE\` 13/20)`,
          );
        }
      }
    }

    // Rule 1c: Inline `TextStyle::new(size, ...).mono().lh(lh)` (either order) with ratio < 1.28 under truncate_fade/live_text.
    for (const m of src.matchAll(/\bTextStyle::new\s*\(\s*([^,]+),/g)) {
      const lineStart = src.lastIndexOf("\n", m.index) + 1;
      const prefix = src.slice(lineStart, m.index);
      if (/\bconst\s+[A-Z_][A-Z0-9_]*\b/.test(prefix)) continue; // handled in 1a
      const snippet = src.slice(m.index, m.index + 160).split(/[;\n]/)[0];
      if (!/\.mono\s*\(\s*\)/.test(snippet)) continue;
      const lhM = snippet.match(/\.lh\s*\(\s*([^)]+)\s*\)/);
      if (!lhM) continue;
      const size = parseNum(m[1]);
      const lh = parseNum(lhM[1]);
      if (size === null || lh === null || lh / size >= 1.28) continue;

      const expr = extractExpr(src, m.index).text;
      if (hasFadeOrLive(expr)) {
        report(
          f,
          rawLines,
          lineOf(m.index),
          `tight mono TextStyle (${size}/${lh}, ratio ${(lh / size).toFixed(2)}) clips descenders under truncate_fade/live_text (use ratio >= 1.28)`,
        );
        continue;
      }
      const letM = prefix.match(/\blet\s+(?:mut\s+)?([a-z_][a-z0-9_]*)\b[^=]*=/);
      if (letM) {
        const useIdx = identUsedWithFadeOrLive(src, letM[1], m.index);
        if (useIdx !== -1 && useIdx - m.index < 1200) {
          report(
            f,
            rawLines,
            lineOf(m.index),
            `tight mono TextStyle \`${letM[1]}\` (${size}/${lh}, ratio ${(lh / size).toFixed(2)}) clips descenders under truncate_fade/live_text (use ratio >= 1.28)`,
          );
        }
      }
    }

    // Rule 2: `.single_line()` + `.truncate_fade` on `text_input(` / `field(` without `lh >= 20`.
    for (const m of src.matchAll(/\.single_line\s*\(\s*\)/g)) {
      const exprInfo = extractExpr(src, m.index);
      const expr = exprInfo.text;
      if (!/\.truncate_fade(?:_width)?\s*\(/.test(expr)) continue;
      const callM = expr.match(/\b(?:text_input|field)\s*\(/);
      if (!callM) continue;

      const open = callM.index + callM[0].length - 1;
      const bal = extractBalanced(expr, open, "(", ")");
      if (!bal) continue;
      const args = splitTopLevel(bal.content);
      if (args.length < 2) continue;
      const styleArg = args[1].trim();

      let safe = false;
      // Inline `.lh(N)` where N >= 20
      const inlineLh = styleArg.match(/\.lh\s*\(\s*([^)]+)\s*\)/);
      if (inlineLh) {
        const n = parseNum(inlineLh[1]);
        if (n !== null && n >= 20.0) safe = true;
        if (/\.max\s*\(\s*([0-9]+(?:\.[0-9]+)?)\s*\)/.test(inlineLh[1])) {
          const mn = Number(inlineLh[1].match(/\.max\s*\(\s*([0-9]+(?:\.[0-9]+)?)\s*\)/)[1]);
          if (mn >= 20.0) safe = true;
        }
      }
      // Explicit `.h(>= 20)` on the field chain itself
      if (!safe && hasVerticalClearance(expr, numConsts)) {
        safe = true;
      }
      // Local `const` font with `lh >= 20` or sub-13 pt font with >= 2 pt headroom above Inter 1.21x natural height
      if (!safe && /^[A-Z_][A-Z0-9_]*$/.test(styleArg)) {
        const st = styleConsts.get(styleArg);
        if (st && (st.lh >= 20.0 || (st.size < 13.0 && st.lh - st.size * 1.21 >= 2.0))) {
          safe = true;
        }
      }
      // Local `let style = style.lh(...max(>= 20))` or `.lh(>= 20)` before the call
      if (!safe && /^[a-z_][a-z0-9_]*$/.test(styleArg)) {
        const init = findLetInit(src, exprInfo.start, styleArg);
        const initLh = init.match(/\.lh\s*\(\s*([^;]+)\s*\)/);
        if (initLh) {
          const n = parseNum(initLh[1]);
          if (n !== null && n >= 20.0) safe = true;
          const maxM = initLh[1].match(/\.max\s*\(\s*([0-9]+(?:\.[0-9]+)?)\s*\)/);
          if (maxM && Number(maxM[1]) >= 20.0) safe = true;
        }
      }

      if (!safe) {
        report(
          f,
          rawLines,
          lineOf(exprInfo.start + callM.index),
          `single-line input with \`.truncate_fade()\` needs \`lh >= 20.0\` (or \`.h(>= 20.0)\`) to keep descenders unclipped`,
        );
      }
    }

    // Rule 3a: Horizontal-only `clip_fade_linear(l, 0.0, r, 0.0)` without vertical clearance.
    for (const m of src.matchAll(/\.clip_fade_linear\s*\(/g)) {
      const open = m.index + m[0].length - 1;
      const bal = extractBalanced(src, open, "(", ")");
      if (!bal) continue;
      const args = splitTopLevel(bal.content);
      if (args.length !== 4) continue;
      const [left, top, right, bottom] = args;
      if (!isZeroExpr(top) || !isZeroExpr(bottom)) continue;
      if (isZeroExpr(left) && isZeroExpr(right)) continue;

      const exprInfo = extractExpr(src, m.index);
      let combined = exprInfo.text;
      const recvM = combined.trim().match(/^([a-z_][a-z0-9_]*)\s*\./);
      if (recvM) {
        const init = findLetInit(src, exprInfo.start, recvM[1]);
        if (init) combined = `${init} ${combined}`;
      }

      if (!lastClipIsHorizontalOnly(combined) && !hasVerticalClearance(combined, numConsts)) {
        report(
          f,
          rawLines,
          lineOf(m.index),
          `horizontal-only \`clip_fade_linear\` clips both axes; prefer single-axis \`.clip_fade_x_linear(left, right)\` or add vertical clearance (\`.h(>= 20)\`, \`.h_full()\`, \`.min_h(>= 20)\`, \`.py(...)\`, or vertical \`.pin(...)\`)`,
        );
      }
    }

    // Rule 3b: Tight `row()...clip_soft(0.0)` directly hugging `text(...)` without vertical clearance.
    for (const m of src.matchAll(/\.clip_soft\s*\(\s*([^)]+)\s*\)/g)) {
      if (!isZeroExpr(m[1])) continue;
      const exprInfo = extractExpr(src, m.index);
      const expr = exprInfo.text;
      if (!/^\s*row\s*\(\s*\)/.test(expr)) continue;
      if (lastClipIsHorizontalOnly(expr)) continue;
      const textFonts = [...expr.matchAll(/\.child\s*\(\s*(?:text|rich)\s*\([\s\S]*?\.font\s*\(\s*([^)]+)\s*\)/g)].map((x) => x[1].trim());
      if (textFonts.length === 0) continue;
      const allTallFonts = textFonts.every((arg) => {
        const lhM = arg.match(/\.lh\s*\(\s*([^)]+)\s*\)/);
        if (lhM) {
          const n = parseNum(lhM[1]);
          if (n !== null && n >= 20.0) return true;
        }
        const st = styleConsts.get(arg);
        return Boolean(st && st.lh >= 20.0);
      });
      if (allTallFonts) continue;
      if (!hasVerticalClearance(expr, numConsts)) {
        report(
          f,
          rawLines,
          lineOf(m.index),
          `tight \`row().clip_soft(0.0)\` hugging \`text(...)\` clips both axes; prefer single-axis \`.clip_x()\` or add vertical clearance (\`.h(>= 20)\`, \`.h_full()\`, \`.min_h(>= 20)\`, \`.py(...)\`, or vertical \`.pin(...)\`)`,
        );
      }
    }
  }

  return {
    accepts,
    visit,
    finish() {
      log(`text clip: errors: ${found}`);
      return found > 0 ? 1 : 0;
    },
  };
}

export function runTextClip(options = {}) {
  const root = options.root ?? defaultRoot;
  const check = createTextClipCheck(options);
  for (const f of gitLsFiles(root, "apps/*.rs", "crates/*.rs", "features/*.rs")) {
    if (!accepts(f)) continue;
    let raw;
    try { raw = readFileSync(join(root, f), "utf8"); } catch (err) { if (err?.code === "ENOENT") continue; throw err; }
    check.visit(f, raw);
  }
  return check.finish();
}

if (isMain(import.meta.url)) {
  const status = runTextClip();
  if (status) process.exit(status);
}
