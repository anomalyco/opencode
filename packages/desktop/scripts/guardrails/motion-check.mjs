// Enforces structural motion and disclosure invariants across `crates/session-view/src/`:
//   1. Collapse `.h(0.0)` wrapper containers (including `body-wrap`, `steps-box`, `summary-box`,
//      conditional `if open { held } else { held.h(0.0) }.child(...)`, or any `el()` binding that
//      sets `.h(0.0)` and wraps `.child(`) must use `col()` so `.h(0.0)` acts on the main axis
//      rather than cross-stretching children on Frame 0.
//   2. Animated `.growth(...)` (excluding `GrowthSpec::default()`) paired with `.virtual_rows(`
//      in the same enclosing function must also call `.whole_rows()` so virtualization matches
//      integer-point row stacking.
//   3. `Drum::new(` inside `reasoning_in_row` must set `.pad_y(TRIGGER_INSET)` (or `.pad_y(6.0)`)
//      so its vertical fade window fits flush inside 28 pt disclosure triggers, and disclosure
//      header/wrapper bindings (`head`, `trigger`, `bar`, `lane`, `out`) must not apply negative
//      `.mt(-...)`.
//   4. Every `.sticky_top(` in `crates/session-view/src/` must carry an opaque `.fill(` (rejecting
//      `TRANSPARENT` / `.alpha(0.0)` / zero-alpha constructors) on the same chain or preceding
//      assignment of that binding (opt out with `// motion-check: spacer`).
//   5. Disclosure containers chaining `body_slot` / `steps-box` / `summary-box` must not set
//      `.gap(` on the parent container, and `if open || shutting` / `if open || closing` blocks
//      must not mutate in-flow vertical box geometry (`.pt(`, `.pb(`, `.py(`, `.mt(`, `.mb(`,
//      `.my(`) on disclosure headers (`head`, `trigger`, `bar`, `lane`) or outer wrappers
//      (`out`, `c`, `card`).
//
// Add `// motion-check: ok` on the flagged line (or immediately above it) to opt out intentionally.
// Runs on Bun or Node >= 18. Usage: node scripts/guardrails/motion-check.mjs
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { extractBalanced, gitLsFiles, stripRust } from "./rust-scan.mjs";

const root = join(fileURLToPath(new URL("../..", import.meta.url)));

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

function escapeOk(rawLines, lineNum, extraTag = null) {
  const cur = rawLines[lineNum - 1] ?? "";
  const prev = rawLines[lineNum - 2] ?? "";
  const match = (s) =>
    s.includes("// motion-check: ok") || (extraTag !== null && s.includes(extraTag));
  return match(cur) || match(prev);
}

// Extracts the fluent statement containing `pos` at balanced paren/bracket/brace depth.
function extractStmt(src, pos) {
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
    } else if (dp === 0 && db === 0 && dk === 0 && c === ";") {
      break;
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
    } else if (dp === 0 && db === 0 && dk === 0 && c === ";") {
      break;
    }
    end++;
  }
  return { text: src.slice(start, end), start, end };
}

function extractFnBody(cleanSrc, fnName) {
  const re = new RegExp(`\\bfn\\s+${fnName}\\b`);
  const m = re.exec(cleanSrc);
  if (!m) return null;
  const openBrace = cleanSrc.indexOf("{", m.index + m[0].length);
  if (openBrace === -1) return null;
  const bal = extractBalanced(cleanSrc, openBrace, "{", "}");
  if (!bal) return null;
  return { body: bal.content, start: openBrace + 1, end: bal.endIdx - 1 };
}

// Finds the enclosing `fn` body span `{ start, end }` containing `pos` (with no arbitrary char cap).
function findEnclosingFnScope(cleanSrc, pos) {
  const fnRe = /\bfn\s+[A-Za-z_][A-Za-z0-9_]*\b/g;
  let best = null;
  let m;
  while ((m = fnRe.exec(cleanSrc)) !== null) {
    if (m.index > pos) break;
    // Skip past parameter list / return type / where clause to the function's opening `{`.
    let i = m.index + m[0].length;
    let dp = 0, da = 0;
    while (i < cleanSrc.length) {
      const c = cleanSrc[i];
      if (c === "(") dp++;
      else if (c === ")") dp = Math.max(0, dp - 1);
      else if (c === "<") da++;
      else if (c === ">" && cleanSrc[i - 1] !== "-" && cleanSrc[i - 1] !== "=") da = Math.max(0, da - 1);
      else if (dp === 0 && da === 0 && (c === "{" || c === ";")) break;
      i++;
    }
    if (cleanSrc[i] !== "{") continue;
    const bal = extractBalanced(cleanSrc, i, "{", "}");
    if (bal && pos >= i + 1 && pos < bal.endIdx) {
      best = { start: i + 1, end: bal.endIdx - 1 };
    }
  }
  return best ?? { start: 0, end: cleanSrc.length };
}

// Returns true iff `text` contains at least one `.fill(...)` call with a non-transparent argument.
function hasOpaqueFill(text) {
  const fillRe = /\.fill\s*\(/g;
  let m;
  while ((m = fillRe.exec(text)) !== null) {
    const openParen = text.indexOf("(", m.index);
    const bal = openParen === -1 ? null : extractBalanced(text, openParen, "(", ")");
    if (!bal) continue;
    const arg = bal.content.trim();
    if (!arg) continue;
    const isTransparent =
      /\btransparent\b/i.test(arg) ||
      /\.alpha\s*\(\s*0(?:\.0*)?(?:_?f32)?\s*\)/.test(arg) ||
      /\b(?:rgba|srgba|hsla|oklcha|Color::new)\s*\([^)]*,\s*0(?:\.0*)?(?:_?f32)?\s*\)/i.test(arg);
    if (!isTransparent) return true;
  }
  return false;
}

// Replaces balanced `(...)`, `[...]`, `{...}` bodies with empty pairs so regexes only inspect
// top-level method chains on the receiver itself, never nested `.child(...)` builders.
function stripBalancedGroups(text) {
  let out = "";
  let dp = 0, db = 0, dk = 0;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === "(") { if (dp === 0 && db === 0 && dk === 0) out += "("; dp++; }
    else if (c === ")") { dp = Math.max(0, dp - 1); if (dp === 0 && db === 0 && dk === 0) out += ")"; }
    else if (c === "{") { if (dp === 0 && db === 0 && dk === 0) out += "{"; db++; }
    else if (c === "}") { db = Math.max(0, db - 1); if (dp === 0 && db === 0 && dk === 0) out += "}"; }
    else if (c === "[") { if (dp === 0 && db === 0 && dk === 0) out += "["; dk++; }
    else if (c === "]") { dk = Math.max(0, dk - 1); if (dp === 0 && db === 0 && dk === 0) out += "]"; }
    else if (dp === 0 && db === 0 && dk === 0) out += c;
  }
  return out;
}

// Walks top-level chained `.method(...)` calls starting right after a receiver at `pos`,
// returning `{ name, offset }` for every method call in the chain without descending into args.
function walkMethodChain(src, pos) {
  const methods = [];
  let i = pos;
  while (i < src.length) {
    while (i < src.length && /\s/.test(src[i])) i++;
    if (src[i] !== ".") break;
    i++;
    while (i < src.length && /\s/.test(src[i])) i++;
    const nameStart = i;
    while (i < src.length && /[A-Za-z0-9_]/.test(src[i])) i++;
    if (i === nameStart) break;
    const name = src.slice(nameStart, i);
    while (i < src.length && /\s/.test(src[i])) i++;
    if (src[i] === ":" && src[i + 1] === ":") {
      i += 2;
      if (src[i] === "<") {
        let da = 1;
        i++;
        while (i < src.length && da > 0) {
          if (src[i] === "<") da++;
          else if (src[i] === ">" && src[i - 1] !== "-" && src[i - 1] !== "=") da--;
          i++;
        }
      }
      while (i < src.length && /\s/.test(src[i])) i++;
    }
    if (src[i] !== "(") break;
    methods.push({ name, offset: nameStart });
    const bal = extractBalanced(src, i, "(", ")");
    if (!bal) break;
    i = bal.endIdx;
  }
  return methods;
}

const QUICK_RE = /\.h\s*\(\s*0|body-wrap|steps-box|summary-box|body_slot|\bopen\s*\|\|\s*(?:shutting|closing)\b|\b(?:shutting|closing)\s*\|\|\s*open\b|\.virtual_rows(?:_key_with)?\s*\(|Drum::new|\.mt\s*\(\s*-|\.sticky_top\s*\(/;
const files = gitLsFiles(root, "crates/session-view/src/*.rs", "crates/session-view/src/**/*.rs");
const violations = [];

for (const rel of files) {
  const abs = join(root, rel);
  if (!existsSync(abs)) continue;
  const raw = readFileSync(abs, "utf8");
  if (!QUICK_RE.test(raw)) continue;
  const clean = stripRust(raw);
  const rawLines = raw.split(/\r?\n/);
  const lineAt = buildLineIndex(clean);

  // Rule 1: `.h(0.0)` collapse wrapper containers must use `col()`, never `el()`.
  {
    const h0Re = /\.h\s*\(\s*0(?:\.0*)?(?:_?f32)?\s*\)/g;
    let m;
    while ((m = h0Re.exec(clean)) !== null) {
      const lineNum = lineAt(m.index);
      if (escapeOk(rawLines, lineNum)) continue;
      const stmt = extractStmt(clean, m.index);
      const afterInStmt = clean.slice(m.index, stmt.end);
      const hasChildAfter = /\.child(?:ren)?\s*\(/.test(afterInStmt);
      const usesEl = /\bel\s*\(\s*\)/.test(stmt.text);
      if (usesEl && hasChildAfter) {
        violations.push(
          `${rel}:${lineNum}: collapse \`.h(0.0)\` wrapper uses \`el()\` instead of \`col()\` (cross-stretches children on Frame 0)`
        );
        continue;
      }
      // Also catch multi-statement and conditional wrappers
      // (`let held = el()...; out = out.child(if open { held } else { held.h(0.0) }.child(summary));`).
      const recvMatch = clean.slice(Math.max(0, m.index - 40), m.index).match(/\b([a-z_][a-z0-9_]*)\s*$/);
      if (recvMatch) {
        const varName = recvMatch[1];
        const fnScope = findEnclosingFnScope(clean, m.index);
        const before = clean.slice(fnScope.start, m.index);
        const after = clean.slice(m.index, Math.min(fnScope.end, m.index + 400));
        const initEl = new RegExp(`\\blet\\s+(?:mut\\s+)?${varName}\\s*=\\s*el\\s*\\(\\s*\\)`).test(before);
        const wrapsChild =
          hasChildAfter ||
          new RegExp(`\\b${varName}\\s*\\.child(?:ren)?\\s*\\(`).test(after) ||
          /^\s*\.\s*h\s*\([^)]*\)\s*\}\s*\.child(?:ren)?\s*\(/.test(after);
        if (initEl && wrapsChild) {
          violations.push(
            `${rel}:${lineNum}: collapse \`.h(0.0)\` wrapper \`${varName}\` initialized with \`el()\` instead of \`col()\``
          );
        }
      }
    }
    // Directly guard named collapse wrapper keys anywhere in session-view.
    const bwRe = /\bel\s*\(\s*\)\s*\.key\s*\(\s*"(body-wrap|steps-box|summary-box)"\s*\)/g;
    while ((m = bwRe.exec(clean)) !== null) {
      const lineNum = lineAt(m.index);
      if (!escapeOk(rawLines, lineNum)) {
        violations.push(`${rel}:${lineNum}: \`${m[1]}\` container must use \`col()\`, not \`el()\``);
      }
    }
  }

  // Rule 2: Animated `.growth(...)` + `.virtual_rows(` / `.virtual_rows_key_with(` in the same function must chain `.whole_rows()`.
  {
    const vrRe = /\.virtual_rows(?:_key_with)?\s*\(/g;
    let m;
    while ((m = vrRe.exec(clean)) !== null) {
      const lineNum = lineAt(m.index);
      if (escapeOk(rawLines, lineNum)) continue;
      const stmt = extractStmt(clean, m.index);
      const growthRe = /\.growth\s*\(/g;
      let gm;
      let animatedGrowth = false;
      let hasWhole = /\.whole_rows\s*\(\s*\)/.test(stmt.text);
      const inspectText = (text) => {
        growthRe.lastIndex = 0;
        while ((gm = growthRe.exec(text)) !== null) {
          const openParen = text.indexOf("(", gm.index);
          const bal = openParen === -1 ? null : extractBalanced(text, openParen, "(", ")");
          const arg = bal ? bal.content.trim() : "";
          if (!/^(?:rune::)?GrowthSpec::default\(\)$/.test(arg)) {
            animatedGrowth = true;
          }
        }
        if (/\.whole_rows\s*\(\s*\)/.test(text)) hasWhole = true;
      };
      inspectText(stmt.text);
      // If `virtual_rows` is called on a previously assigned variable (`stack = stack...virtual_rows(...)`),
      // inspect all declarations/assignments to that binding across the full enclosing function scope.
      if (!animatedGrowth || !hasWhole) {
        const target = stmt.text.trim().match(/^(?:let\s+(?:mut\s+)?\w+\s*=\s*)?(?:(\w+)\s*=\s*)?(\w+)\s*\./);
        const varName = target?.[2];
        if (varName && varName !== "col" && varName !== "el" && varName !== "row") {
          const fnScope = findEnclosingFnScope(clean, m.index);
          const prefix = clean.slice(fnScope.start, stmt.start);
          const bindRe = new RegExp(`(?:\\blet\\s+(?:mut\\s+)?|\\b)${varName}\\s*=[^=][\\s\\S]*?;`, "g");
          let dm;
          while ((dm = bindRe.exec(prefix)) !== null) {
            inspectText(dm[0]);
          }
        }
      }
      if (animatedGrowth && !hasWhole) {
        violations.push(
          `${rel}:${lineNum}: animated \`.growth(...)\` with \`.virtual_rows(\` must call \`.whole_rows()\``
        );
      }
    }
  }

  // Rule 3: `Drum::new(` in `reasoning_in_row` must set `.pad_y(TRIGGER_INSET)` (or `.pad_y(6.0)`),
  // and disclosure header bindings (`head` / `trigger`) must not use negative `.mt(-...)`.
  if (rel === "crates/session-view/src/style.rs") {
    const fnInfo = extractFnBody(clean, "reasoning_in_row");
    if (fnInfo) {
      const drumRe = /\bDrum::new\s*\(/g;
      let m;
      while ((m = drumRe.exec(fnInfo.body)) !== null) {
        const absIdx = fnInfo.start + m.index;
        const lineNum = lineAt(absIdx);
        if (escapeOk(rawLines, lineNum)) continue;
        const stmt = extractStmt(clean, absIdx);
        if (!/\.pad_y\s*\(\s*(?:(?:crate::style::)?TRIGGER_INSET|6(?:\.0*)?(?:_?f32)?)\s*\)/.test(stmt.text)) {
          violations.push(
            `${rel}:${lineNum}: \`Drum\` inside \`reasoning_in_row\` must set \`.pad_y(TRIGGER_INSET)\` so it sits flush inside the 28 pt trigger`
          );
        }
      }
    }
  }
  {
    const checkNegMt = (binding, chainPos) => {
      for (const meth of walkMethodChain(clean, chainPos)) {
        if (meth.name !== "mt") continue;
        const openParen = clean.indexOf("(", meth.offset);
        const bal = openParen === -1 ? null : extractBalanced(clean, openParen, "(", ")");
        if (!bal || !bal.content.trim().startsWith("-")) continue;
        const lineNum = lineAt(meth.offset);
        if (escapeOk(rawLines, lineNum)) continue;
        violations.push(
          `${rel}:${lineNum}: disclosure header/wrapper \`${binding}\` uses negative \`.mt(-...)\` (leaks outside header box)`
        );
      }
    };
    const recvRe = /\b(head|trigger|bar|lane|out)\b/g;
    let m;
    while ((m = recvRe.exec(clean)) !== null) {
      const prev = m.index > 0 ? clean[m.index - 1] : "";
      if (prev === "." || prev === ":") continue;
      checkNegMt(m[1], m.index + m[0].length);
    }
    const initRe = /\blet\s+(?:mut\s+)?(head|trigger|bar|lane|out)\s*=\s*(?:col|row|el)\s*\(\s*\)/g;
    while ((m = initRe.exec(clean)) !== null) {
      checkNegMt(m[1], m.index + m[0].length);
    }
  }

  // Rule 4: `.sticky_top(` in `crates/session-view/src/` must have an opaque `.fill(`.
  {
    const stickyRe = /\.sticky_top\s*\(/g;
    let m;
    while ((m = stickyRe.exec(clean)) !== null) {
      const lineNum = lineAt(m.index);
      if (escapeOk(rawLines, lineNum, "// motion-check: spacer")) continue;
      const stmt = extractStmt(clean, m.index);
      let opaqueFill = hasOpaqueFill(stmt.text);
      if (!opaqueFill) {
        const assignMatch = stmt.text.trim().match(/^([a-z_][a-z0-9_]*)\s*=\s*\1\b/);
        if (assignMatch) {
          const varName = assignMatch[1];
          const fnScope = findEnclosingFnScope(clean, m.index);
          const lookback = clean.slice(fnScope.start, stmt.start);
          const declRe = new RegExp(`\\blet\\s+(?:mut\\s+)?${varName}\\b`, "g");
          let lastDecl = -1;
          let dm;
          while ((dm = declRe.exec(lookback)) !== null) lastDecl = dm.index;
          const scope = lastDecl >= 0 ? lookback.slice(lastDecl) : lookback;
          // Only inspect statements targeting `varName` (declaration or reassignment).
          const varStmtRe = new RegExp(`(?:\\blet\\s+(?:mut\\s+)?|\\b)${varName}\\s*=[^=][\\s\\S]*?;`, "g");
          let vm;
          while ((vm = varStmtRe.exec(scope)) !== null) {
            if (hasOpaqueFill(vm[0])) {
              opaqueFill = true;
              break;
            }
          }
        }
      }
      if (!opaqueFill) {
        violations.push(
          `${rel}:${lineNum}: \`.sticky_top(\` without an opaque \`.fill(\` (add \`.fill(p.bg_base)\` or \`// motion-check: spacer\`)`
        );
      }
    }
  }

  // Rule 5a: Parent containers chaining `body_slot` / `steps-box` / `summary-box` must not set `.gap(`.
  {
    const boxVars = new Map();
    const boxDeclRe = /\blet\s+(?:mut\s+)?([a-z_][a-z0-9_]*)\s*=[^;]*?\.key\s*\(\s*"(steps-box|summary-box)"\s*\)/g;
    let bm;
    while ((bm = boxDeclRe.exec(clean)) !== null) {
      const fnScope = findEnclosingFnScope(clean, bm.index);
      const list = boxVars.get(bm[1]) ?? [];
      list.push({ kind: bm[2], fnStart: fnScope.start, fnEnd: fnScope.end });
      boxVars.set(bm[1], list);
    }
    const childRe = /\.child(?:ren)?\s*\(/g;
    let cm;
    while ((cm = childRe.exec(clean)) !== null) {
      const openParen = clean.indexOf("(", cm.index);
      const bal = openParen === -1 ? null : extractBalanced(clean, openParen, "(", ")");
      if (!bal) continue;
      const arg = bal.content;
      let slotKind = null;
      if (/\bbody_slot\s*\(/.test(arg)) {
        slotKind = "body_slot";
      } else {
        const directBox = arg.match(/"(steps-box|summary-box)"/);
        if (directBox) {
          slotKind = directBox[1];
        } else {
          for (const [vName, defs] of boxVars) {
            if (!new RegExp(`\\b${vName}\\b`).test(arg)) continue;
            const hit = defs.find((d) => cm.index >= d.fnStart && cm.index <= d.fnEnd);
            if (hit) {
              slotKind = hit.kind;
              break;
            }
          }
        }
      }
      if (!slotKind) continue;
      const lineNum = lineAt(cm.index);
      if (escapeOk(rawLines, lineNum)) continue;
      const stmt = extractStmt(clean, cm.index);
      let hasParentGap = /\.gap\s*\(/.test(stripBalancedGroups(stmt.text));
      if (!hasParentGap) {
        const target = stmt.text.trim().match(/^(?:let\s+(?:mut\s+)?\w+\s*=\s*)?(?:(\w+)\s*=\s*)?(\w+)\s*\./);
        const varName = target?.[2];
        if (varName && varName !== "col" && varName !== "el" && varName !== "row") {
          const fnScope = findEnclosingFnScope(clean, cm.index);
          const prefix = clean.slice(fnScope.start, stmt.start);
          const declRe = new RegExp(`\\blet\\s+(?:mut\\s+)?${varName}\\b`, "g");
          let lastDecl = -1;
          let dm;
          while ((dm = declRe.exec(prefix)) !== null) lastDecl = dm.index;
          const scope = lastDecl >= 0 ? prefix.slice(lastDecl) : prefix;
          const bindRe = new RegExp(`(?:\\blet\\s+(?:mut\\s+)?|\\b)${varName}\\s*=[^=][\\s\\S]*?;`, "g");
          let vm;
          while ((vm = bindRe.exec(scope)) !== null) {
            if (/\.gap\s*\(/.test(stripBalancedGroups(vm[0]))) {
              hasParentGap = true;
              break;
            }
          }
        }
      }
      if (hasParentGap) {
        violations.push(
          `${rel}:${lineNum}: disclosure parent chaining \`${slotKind}\` must not set \`.gap(\` (leaves a residual flex gap while closing)`
        );
      }
    }
  }

  // Rule 5b: `if open || shutting` / `if open || closing` blocks must not mutate in-flow vertical
  // box geometry (`.pt(`, `.pb(`, `.py(`, `.mt(`, `.mb(`, `.my(`) on disclosure headers
  // (`head`, `trigger`, `bar`, `lane`) or outer wrappers (`out`, `c`, `card`).
  {
    const condRe = /\bif\b[^{;]*?(?:\bopen\s*\|\|\s*(?:shutting|closing)\b|\b(?:shutting|closing)\s*\|\|\s*open\b)[^{;]*?\{/g;
    const vboxMethods = new Set(["pt", "pb", "py", "mt", "mb", "my"]);
    let cm;
    while ((cm = condRe.exec(clean)) !== null) {
      const openBrace = cm.index + cm[0].length - 1;
      const bal = extractBalanced(clean, openBrace, "{", "}");
      if (!bal) continue;
      const bodyStart = openBrace + 1;
      const body = bal.content;
      const recvRe = /\b(head|trigger|bar|lane|out|c|card)\b/g;
      let rm;
      while ((rm = recvRe.exec(body)) !== null) {
        const prev = rm.index > 0 ? body[rm.index - 1] : "";
        if (prev === "." || prev === ":") continue;
        const methods = walkMethodChain(body, rm.index + rm[0].length);
        for (const meth of methods) {
          if (!vboxMethods.has(meth.name)) continue;
          const lineNum = lineAt(bodyStart + meth.offset);
          if (escapeOk(rawLines, lineNum)) continue;
          violations.push(
            `${rel}:${lineNum}: conditional in-flow \`.${meth.name}(\` on disclosure header/wrapper \`${rm[1]}\` inside \`if open || shutting/closing\` (causes single-frame jump on state transitions)`
          );
        }
      }
    }
  }
}

if (violations.length > 0) {
  console.error("motion-check: structural motion/disclosure violations found:");
  for (const v of violations) console.error(`  ${v}`);
  process.exit(1);
}

console.log(`motion-check: ok (${files.length} files scanned)`);
