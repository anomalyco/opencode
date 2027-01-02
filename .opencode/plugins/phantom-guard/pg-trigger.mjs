// Deliberate trigger audit: construct every known phantom form from char
// codes, push each through the REAL plugin hook, assert the output is clean.
// No raw angle-bracket text appears in this file's literals.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const LT = String.fromCharCode(60);
const GT = String.fromCharCode(62);
const OB = String.fromCharCode(0x5b); // [
const CB = String.fromCharCode(0x5d); // ]

const __dirname = dirname(fileURLToPath(import.meta.url));
const target = join(__dirname, "index.js");

// Import the real plugin module from disk.
const mod = await import("file://" + target);

// Capture the hook the plugin registers.
let hook = null;
const ctx = { session: { hook: async (name, cb) => { hook = cb; } } };
await mod.default.setup(ctx);
if (typeof hook !== "function") { console.log("FATAL: hook not registered"); process.exit(1); }

// Run one event through the hook, return rewritten text.
async function runThroughHook(text) {
  const ev = { messages: [{ content: text }], system: [] };
  await hook(ev);
  return ev.messages[0].content;
}

// Residue detectors.
const KW = /function|parameter|tool_call|tool calls|antml|think|Assistant tool call|Tool result|Tool error|Tool call:/gi;
const CALL = /\b[\w-]+\(/g;
const ANGLE = /[<>]/g;

const mask = (s) => s.replace(/[<>]/g, (c) => "0x" + c.charCodeAt(0).toString(16));

// Every known phantom form, built from codes.
const triggers = [
  ["gen literal",        OB + "Assistant tool call" + CB + ": execute(cmd)"],
  ["history called",     "history> called write(f)"],
  ["imitated",           "(execute — call this tool):{}"],
  ["tool result",        OB + "Tool result" + CB + ": xyz"],
  ["paren result",       "(tool returned:)"],
  ["history output",     "history> output: xyz"],
  ["tool error",         OB + "Tool error" + CB + ": bad"],
  ["paren error",        "(tool failed:)"],
  ["history error",      "history> error: bad"],
  ["tool call label p",  OB + "Tool call: execute(cmd)"],
  ["tool call label b",  OB + "Tool call: execute" + CB],
  ["attr bare",          LT + "function=execute" + GT],
  ["attr quoted",        LT + 'function="execute"' + GT],
  ["name quoted",        LT + 'function name="execute"' + GT],
  ["bare name",          LT + "function execute" + GT],
  ["param bare",         LT + "parameter=code" + GT],
  ["param quoted",       LT + 'parameter="code"' + GT],
  ["param name",         LT + 'parameter name="code"' + GT],
  ["path pair",          LT + "path" + GT + "/tmp/x" + LT + "/path" + GT],
  ["content pair",       LT + "content" + GT + "hi" + LT + "/content" + GT],
  ["lone think",         LT + "think" + GT],
  ["lone close think",   LT + "/think" + GT],
  ["lone antml invoke",  LT + "antml:invoke" + GT],
  ["lone antml call",    LT + "/antml:call" + GT],
  ["wrapper bare",       LT + "tool_call" + GT],
  ["wrapper close",      LT + "/tool_call" + GT],
  ["wrapper dblslash",   LT + "//tool calls" + GT],
  ["wrapper space",      LT + "tool calls" + GT],
  ["mixed literal+markup", OB + "Tool result" + CB + ": " + LT + "tool_call" + GT + "done" + LT + "/tool_call" + GT],
  ["historical transcript header", "> \nPrior turn — edit tool ran with \n code:\nconst result = 1;"],
];

let pass = 0, fail = 0;
for (const [name, input] of triggers) {
  const out = await runThroughHook(input);
  const kwLeft = (out.match(KW) || []).length;
  const angleLeft = (out.match(ANGLE) || []).length;
  // Call pattern is expected to survive only inside preserved code content;
  // for these pure-markup inputs it must be zero.
  const callLeft = (out.match(CALL) || []).length;
  const clean = kwLeft === 0 && angleLeft === 0 && callLeft === 0;
  if (clean) { pass++; }
  else {
    fail++;
    console.log("FAIL " + name + " kw=" + kwLeft + " angle=" + angleLeft + " call=" + callLeft);
    console.log("  in:  " + mask(input));
    console.log("  out: " + mask(out));
  }
}

// Negative control: clean prose must pass through byte-identical.
const prose = "No phantom here — just a normal sentence about nothing.";
const proseOut = await runThroughHook(prose);
const proseClean = proseOut === prose;
console.log("negative control (prose untouched): " + (proseClean ? "OK" : "FAIL"));

// Negative control: code with real < and > must NOT be rewritten.
const code = "if (a < b) && (x > y) then f(g) -> h";
const codeOut = await runThroughHook(code);
const codeClean = codeOut === code;
console.log("negative control (code untouched): " + (codeClean ? "OK" : "FAIL " + mask(codeOut)));

// Negative control: an exact historical header becomes a record; its code stays byte-identical.
const transcript = "> \nPrior turn — edit tool ran with \n code:\nconst value = 41 + 1;";
const transcriptOut = await runThroughHook(transcript);
const transcriptClean = transcriptOut.includes("The edit tool ran earlier.") && transcriptOut.includes("const value = 41 + 1;") && !transcriptOut.includes("Prior turn —");
console.log("negative control (historical record preserved): " + (transcriptClean ? "OK" : "FAIL " + mask(transcriptOut)));

console.log("=== deliberate trigger: " + pass + " pass, " + fail + " fail, controls " + ((proseClean && codeClean && transcriptClean) ? "OK" : "FAIL") + " ===");