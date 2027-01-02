// Read-only verification probe for phantom-guard.
// Outputs ONLY: counts and masked structural tag shapes. No raw leak text.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
const __dirname = dirname(fileURLToPath(import.meta.url));

const target = join(__dirname, "index.js");
const mod = await import("file://" + target);
const REWRITES = mod.REWRITES;
const rewriteText = mod.rewriteText;
console.log("rules on disk: " + REWRITES.length);

// Structural keyword: any tool-markup tag name (brackets stripped in output).
const KW = /<\/?(?:function|parameter|path|think|content|code|tool[\s\u00a0\u200b_-]*calls?|antml[:\w]*|Assistant tool call|Tool result|Tool error)\b/gi;
// Call-pattern residue: identifier immediately followed by "(" (what the model imitates).
const CALL = /\b[\w-]+\(/g;

for (const f of ["leak-54428.txt", "leak-66896.txt"]) {
  const t = readFileSync(__dirname + "/" + f, "utf8");
  const r = rewriteText(t);

  // Tag shapes: bracketed tokens, values masked, brackets stripped for safe display.
  const shapes = new Map();
  for (const tok of t.match(/<[^<>]{0,60}>/g) || []) {
    const masked = tok.replace(/[=]\S+/g, "=V").replace(/"/g, "").replace(/^[<>]+|[<>]+$/g, "");
    shapes.set(masked, (shapes.get(masked) || 0) + 1);
  }

  const kwBefore = (t.match(KW) || []).length;
  const kwAfter = (r.match(KW) || []).length;
  const callBefore = (t.match(CALL) || []).length;
  const callAfter = (r.match(CALL) || []).length;
  const angleBefore = (t.match(/[<>]/g) || []).length;
  const angleAfter = (r.match(/[<>]/g) || []).length;

  // Non-markup preservation: lines containing no structural keyword must be byte-identical.
  const beforeLines = t.split("\n"), afterLines = r.split("\n");
  let linesChecked = 0, linesMismatch = 0;
  for (let i = 0; i < beforeLines.length; i++) {
    if (!KW.test(beforeLines[i])) { linesChecked++; if (beforeLines[i] !== (afterLines[i] ?? "")) linesMismatch++; }
    KW.lastIndex = 0;
  }

  console.log("=== " + f + " ===");
  console.log("  tag shapes (values masked, brackets stripped):");
  for (const [s, n] of shapes) console.log("    x" + n + "  " + JSON.stringify(s));
  console.log("  structural keywords: before=" + kwBefore + " after=" + kwAfter + (kwAfter === 0 ? "  CLEAN" : "  RESIDUE"));
  console.log("  call-pattern (name()) residue: before=" + callBefore + " after=" + callAfter + (callAfter === 0 ? "  CLEAN" : "  RESIDUE"));
  console.log("  angle brackets: before=" + angleBefore + " after=" + angleAfter);
  console.log("  non-markup lines: checked=" + linesChecked + " mismatched=" + linesMismatch);
}

// Rule (g)-equivalent: unrelated tags and plain prose must pass through unchanged.
const prose = "Plain prose with an unrelated <div> tag and a normal <b>bold</b> stays. Code like if (a < b) && (c > d) is untouched.";
console.log("=== synthetic prose ===");
console.log("  unchanged: " + (rewriteText(prose) === prose ? "YES" : "NO"));
const markupish = 'Prior turn — execute tool ran with  code: if (a < b) { print(x -> y) }  ';
console.log("  markupish rewritten (no function/parameter keywords left): " +
  ((rewriteText(markupish).match(KW) || []).length === 0 ? "YES" : "NO"));
