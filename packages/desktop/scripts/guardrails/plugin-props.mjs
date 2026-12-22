// Every prop a built-in plugin passes to a `ui.<node>(...)` call must be one the contract gives that
// node (crates/opencode-plugin-spec/contract.json: the node's props type, with what it extends). A
// prop the host doesn't know is ignored at run time, so a typo or a wished-for prop (`autofocus` on
// a button before the contract gave it, #664) silently does nothing.
// Checks the props object literals of `ui.<node>(` calls in tracked `plugins/**/*.js`: the first
// argument, and the second/third when it is an object literal (the `(style, props, children)` form).
// Known misses are listed, one `path node prop` per line, in scripts/plugin-props-exceptions.txt:
// a ratchet; a listed miss that is gone must be removed from the list.
// Runs on Bun or Node >= 18. Usage: node scripts/guardrails/plugin-props.mjs [--list]
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(fileURLToPath(new URL("../..", import.meta.url)));
const contract = JSON.parse(readFileSync(join(root, "crates/opencode-plugin-spec/contract.json"), "utf8"));
const types = new Map(contract.types.map((t) => [t.name, t]));
const fieldsOf = (name, seen = new Set()) => {
  const t = types.get(name);
  if (!t || seen.has(name)) return [];
  seen.add(name);
  return [...(t.fields ?? []).map((f) => f.name), ...(t.extends ?? []).flatMap((b) => fieldsOf(b, seen))];
};
const allowed = new Map(contract.nodes.map((n) => [n.name, new Set(fieldsOf(n.props))]));

// JavaScript source with comments and string literal contents blanked (same length), so braces
// and object keys are found only in code. Template literal `${...}` expressions stay visible.
function blank(src) {
  let out = "";
  let i = 0;
  const tplBraceStack = [];
  while (i < src.length) {
    const c = src[i];
    const next = src[i + 1];
    if (c === "/" && next === "/") {
      const end = src.indexOf("\n", i);
      const stop = end < 0 ? src.length : end;
      out += " ".repeat(stop - i);
      i = stop;
      continue;
    }
    if (c === "/" && next === "*") {
      const end = src.indexOf("*/", i + 2);
      const stop = end < 0 ? src.length : end + 2;
      out += src.slice(i, stop).replace(/[^\n]/g, " ");
      i = stop;
      continue;
    }
    if (c === '"' || c === "'") {
      let j = i + 1;
      while (j < src.length && src[j] !== c && src[j] !== "\n") j += src[j] === "\\" ? 2 : 1;
      out += c + " ".repeat(Math.max(0, j - i - 1)) + (src[j] === c ? c : "");
      i = src[j] === c ? j + 1 : j;
      continue;
    }
    if (c === "`" || (c === "}" && tplBraceStack.length > 0 && tplBraceStack[tplBraceStack.length - 1] === 0)) {
      if (c === "}") {
        tplBraceStack.pop();
        out += "}";
      } else {
        out += "`";
      }
      i++;
      while (i < src.length) {
        if (src[i] === "\\") {
          out += "  ".slice(0, Math.min(2, src.length - i));
          i += 2;
          continue;
        }
        if (src[i] === "`") {
          out += "`";
          i++;
          break;
        }
        if (src[i] === "$" && src[i + 1] === "{") {
          out += "${";
          tplBraceStack.push(0);
          i += 2;
          break;
        }
        out += src[i] === "\n" ? "\n" : " ";
        i++;
      }
      continue;
    }
    if (tplBraceStack.length > 0) {
      if (c === "{") tplBraceStack[tplBraceStack.length - 1]++;
      else if (c === "}") tplBraceStack[tplBraceStack.length - 1]--;
    }
    out += c;
    i++;
  }
  return out;
}

// The index just past the bracket that closes the one at `open`.
function close(code, open) {
  let depth = 0;
  for (let i = open; i < code.length; i++) {
    const c = code[i];
    if (c === "{" || c === "(" || c === "[") depth++;
    else if (c === "}" || c === ")" || c === "]") {
      depth--;
      if (depth === 0) return i + 1;
    }
  }
  return code.length;
}

// The top-level arguments of the call whose `(` is at `open`: [start, end) of each.
function args(code, open) {
  const out = [];
  let depth = 0;
  let start = open + 1;
  for (let i = open; i < code.length; i++) {
    const c = code[i];
    if (c === "{" || c === "(" || c === "[") depth++;
    else if (c === "}" || c === ")" || c === "]") {
      depth--;
      if (depth === 0) {
        out.push([start, i]);
        return out;
      }
    } else if (c === "," && depth === 1) {
      out.push([start, i]);
      start = i + 1;
    }
  }
  return out;
}

// The keys at the top level of the JS object literal spanning [open, end):
// handles `key: val`, shorthand `key,` / `key }`, method shorthand `key(...) {`,
// and skips `...spread` and computed `[expr]: val`.
function keys(code, open, end) {
  const out = [];
  let depth = 0;
  let expectKey = true;
  for (let i = open; i < end; i++) {
    const c = code[i];
    if (c === "{" || c === "(" || c === "[") {
      if (depth === 1 && c === "[") expectKey = false;
      depth++;
      continue;
    }
    if (c === "}" || c === ")" || c === "]") {
      depth--;
      continue;
    }
    if (depth !== 1) continue;
    if (c === ",") {
      expectKey = true;
      continue;
    }
    if (!expectKey || /\s/.test(c)) continue;
    if (code.startsWith("...", i)) {
      expectKey = false;
      i += 2;
      continue;
    }
    if (/[A-Za-z_$]/.test(c)) {
      const m = /^(?:async\s+)?([A-Za-z_$][A-Za-z0-9_$]*)\s*([:,}(])/.exec(code.slice(i, Math.min(end, i + 100)));
      if (m) {
        out.push({ key: m[1], at: i });
        i += m[0].length - 2;
      }
      expectKey = false;
      continue;
    }
    expectKey = false;
  }
  return out;
}

const misses = [];
let calls = 0;
let tables = 0;
const pluginJsFiles = execFileSync("git", ["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "plugins/**/*.js"], {
  cwd: root,
  maxBuffer: 32 * 1024 * 1024,
})
  .toString("utf8")
  .split("\0")
  .filter((f) => f && existsSync(join(root, f)));
for (const file of pluginJsFiles) {
  const src = readFileSync(join(root, file), "utf8");
  const code = blank(src);
  const line = (at) => code.slice(0, at).split("\n").length;
  for (const m of code.matchAll(/\bui\.([A-Za-z_][A-Za-z0-9_]*)\s*\(/g)) {
    const node = m[1];
    const known = allowed.get(node);
    if (!known) continue;
    // Every argument that is an object literal with keys: props, a style, or props over a style
    // (`ui.text(s, STYLE, { ... })`); a children array starts with `[`.
    for (const [a, b] of args(code, m.index + m[0].length - 1).slice(0, 3)) {
      let i = a;
      while (/\s/.test(code[i] ?? "")) i++;
      if (code[i] !== "{") continue;
      const found = keys(code, i, close(code, i));
      if (found.length) tables++;
      for (const k of found) if (!known.has(k.key)) misses.push({ file, line: line(k.at), node, prop: k.key });
      if (b < i) break;
    }
    calls++;
  }
}

const exceptionsPath = "scripts/plugin-props-exceptions.txt";
let listed = [];
try {
  listed = readFileSync(join(root, exceptionsPath), "utf8").split(/\r?\n/).map((l) => l.trim()).filter((l) => l && !l.startsWith("#"));
} catch {}
const id = (x) => `${x.file} ${x.node} ${x.prop}`;
const found = new Set(misses.map(id));
const errors = [
  ...misses.filter((x) => !listed.includes(id(x))).map((x) => `${x.file}:${x.line}: ui.${x.node} has no prop \`${x.prop}\` in the contract: the host ignores it`),
  ...listed.filter((l) => !found.has(l)).map((l) => `${exceptionsPath}: "${l}" no longer occurs: remove it`),
];
if (process.argv.includes("--list")) for (const x of misses) console.log(`${x.file}:${x.line} ui.${x.node} ${x.prop}`);
for (const e of errors) console.error(`  ERROR  ${e}`);
// A listed line is `path node prop` with no line number, so one line covers every use of that prop on that node in the file.
const covered = misses.filter((x) => listed.includes(id(x))).length;
console.log(`plugin props: ${calls} ui calls, ${tables} props tables checked; ${misses.length} unknown prop use(s): ${covered} covered by ${listed.length} listed line(s), ${misses.length - covered} not listed; ${errors.length} error(s)`);
process.exit(errors.length ? 1 : 0);
