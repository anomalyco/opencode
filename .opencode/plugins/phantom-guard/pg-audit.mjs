// Full audit suite for phantom-guard: all rule categories, edge cases,
// and hook resilience. Every markup token is built from char codes so no
// raw angle-bracket text appears in this file's literals.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const LT = String.fromCharCode(60);
const GT = String.fromCharCode(62);

const __dirname = dirname(fileURLToPath(import.meta.url));
const target = join(__dirname, "index.js");
const mod = await import("file://" + target);
const REWRITES = mod.REWRITES;
console.log("rules loaded: " + REWRITES.length);

const rewriteText = mod.rewriteText;

// Display mask: angle brackets become hex codes so failure output is safe.
const mask = (s) => (typeof s === "string" ? s.replace(/[<>]/g, (c) => "0x" + c.charCodeAt(0).toString(16)) : String(s));

let pass = 0, fail = 0;
function assertion(name, condition, detail) {
  if (condition) pass++;
  else {
    fail++;
    console.log("FAIL " + name + (detail ? "\n  " + detail : ""));
  }
}
function check(name, input, expected) {
  const actual = rewriteText(input);
  assertion(name, actual === expected, "expected: " + JSON.stringify(mask(expected)) + "\n  actual: " + JSON.stringify(mask(actual)));
}

// --- Literal forms (original 9 rules) ---
check("gen form", "[Assistant tool call]: execute(foo)", "The execute tool ran earlier. foo)");
check("history called", "history> called write(bar)", "The write tool ran earlier. bar)");
check("imitated", "(execute — call this tool):{}", "The execute tool ran earlier. {}");
check("tool result", "[Tool result]: xyz", "The tool returned:  xyz");
check("paren result", "(tool returned:)", "The tool returned: ");
check("history output", "history> output: xyz", "The tool returned:  xyz");
check("tool error", "[Tool error]: bad", "The tool failed:  bad");
check("paren error", "(tool failed:)", "The tool failed: ");
check("history error", "history> error: bad", "The tool failed:  bad");

// --- Function openers (bare, quoted, name=, bare-name) ---
const FN = "The execute tool ran earlier. ";
check("attr bare", LT + "function=execute" + GT, FN);
check("attr quoted", LT + 'function="execute"' + GT, FN);
check("name quoted", LT + 'function name="execute"' + GT, FN);
check("bare name", LT + "function execute" + GT, FN);

// --- Parameter openers ---
check("param bare", LT + "parameter=code" + GT, " The code is");
check("param quoted", LT + 'parameter="code"' + GT, " The code is");
check("param name", LT + 'parameter name="code"' + GT, " The code is");

// --- Value pairs ---
check("path pair", LT + "path" + GT + "/tmp/x" + LT + "/path" + GT, " at /tmp/x");
check("content pair", LT + "content" + GT + "hello" + LT + "/content" + GT, " hello");
check("case-insensitive", LT + "Path" + GT + "/x" + LT + "/PATH" + GT, " at /x");

// --- Lone tags ---
for (const t of ["parameter", "function", "path", "think", "content", "code", "antml:invoke", "antml:call", "antml"]) {
  check("lone open " + t, LT + t + GT, " ");
  check("lone close " + t, LT + "/" + t + GT, " ");
}

// --- Wrapper tags (bare, slash, double-slash, unicode fillers) ---
const NB = String.fromCharCode(0xa0);
const ZW = String.fromCharCode(0x200b);
check("wrapper bare", LT + "tool_call" + GT, " ");
check("wrapper close", LT + "/tool_call" + GT, " ");
check("wrapper dblslash", LT + "//tool calls" + GT, " ");
check("wrapper dblslash2", LT + "//tool_call" + GT, " ");
check("wrapper space", LT + "tool calls" + GT, " ");
check("wrapper nbsp", LT + "tool" + NB + "calls" + GT, " ");
check("wrapper zwsp", LT + "tool" + ZW + "calls" + GT, " ");

// --- Embedded-name wrapper variant (live leak observed 2026-12-30) ---
check("embedded name", LT + "tool_call shell" + GT, "The shell tool ran earlier. ");
check("embedded name close", LT + "/tool_calls read" + GT, "The read tool ran earlier. ");

// --- invoke tags (evidence: anthropics/claude-code#65705) ---
check("invoke open", LT + "invoke" + GT, " ");
check("invoke close", LT + "/invoke" + GT, " ");
check("invoke with attr", LT + "invoke name=\"Bash\"" + GT, " ");

// --- execute tags (live leak observed 2026-12-31, pasted-context-1.txt) ---
check("execute open", LT + "execute" + GT, " ");
check("execute close", LT + "/execute" + GT, " ");
check("execute with code", LT + "execute" + GT + "code here" + LT + "/execute" + GT, " code here ");

// --- whitespace-tolerant tag forms (live audit 2026-12-31) ---
check("spaced open", LT + " execute " + GT + "x", " x");
check("spaced close", LT + "/ execute " + GT, " ");
check("attr spaced", LT + 'execute code="x" ' + GT + "y", " y");

// --- non-string inputs (live audit 2026-12-31: rewriteText(null) crashed) ---
check("null pass-through", null, null);
check("undefined pass-through", undefined, undefined);
check("number pass-through", 42, 42);

// --- Pseudo-label forms from opencode#72699 ---
check("tool call label paren", "[Tool call: execute(cmd)", "The execute tool ran earlier. cmd)");
check("tool call label bracket", "[Tool call: execute]", "The execute tool ran earlier.");

// --- Historical transcript header (exact observed plain-text leak) ---
check(
  "historical transcript header",
  "> \nPrior turn — edit tool ran with \n path:\n/home/x.js\n \n oldString:\nconst x = 1;",
  "The edit tool ran earlier. \nThe path is\n/home/x.js\n \nThe old string is\nconst x = 1;"
);
check(
  "historical transcript header without tool name",
  "Prior turn — tool ran with \n code:\nconst x = 1;",
  "A tool ran earlier. \nThe code is\nconst x = 1;"
);
check(
  "historical transcript header CRLF",
  "> \r\nPrior turn — edit tool ran with \r\n code:\r\nconst x = 1;",
  "The edit tool ran earlier. \r\nThe code is\r\nconst x = 1;"
);

// --- Edge cases ---
check("empty", "", "");
check("prose unchanged", "Plain text stays. No markup here.", "Plain text stays. No markup here.");
check("unrelated tags", "A <div> and <b>bold</b> stay.", "A " + LT + "div" + GT + " and " + LT + "b" + GT + "bold" + LT + "/b" + GT + " stay.");
check("code comparisons", "if (a < b) && (c > d) then x -> y", "if (a < b) && (c > d) then x -> y");
check("crlf preserved", "line one\r\nline two" + LT + "think" + GT, "line one\r\nline two ");
check("multiple wrappers", LT + "tool_call" + GT + " mid " + LT + "/tool_call" + GT, "  mid  ");

// --- Prose comparison forms survive (malformed-opener FP regression) ---
check("prose path comparison", "the path > 5", "the path > 5");
check("prose content comparison", "content > quality", "content > quality");
check("prose review comparison", "review > approve", "review > approve");
// Real malformed openers still collapse (space removed after token).
check("malformed opener think", "think>", " ");
check("malformed opener slash tool", "/tool>", " ");

// --- Header-only strings are not skipped by the fast bail ---
check("header with em-dash only", "Prior turn — shell tool ran with", "The shell tool ran earlier.");

// --- Exact field labels are not skipped by the fast bail (colon trigger) ---
check("exact path label", "path:", "The path is");
check("exact code label with leading space", " code:", "The code is");
check("exact oldString label", "oldString:", "The old string is");
check("colon-heavy prose unchanged", "note: this is a colon, not a label", "note: this is a colon, not a label");
check("time colon prose unchanged", "time: 12:30 PM", "time: 12:30 PM");
check("path value prose unchanged", "path: /tmp/x is a value", "path: /tmp/x is a value");

// --- Degenerate "=" opener (fuzz corpus P/909 regression) ---
// A dangling tag root + "=" with no value collapses to a space. Without this,
// a later pass re-matches greedily once an intervening tag is removed, so
// rewrite(rewrite(x)) != rewrite(x). Complete "=name" forms are unaffected.
check("degenerate function opener", LT + "function= trailing prose", "  trailing prose");
check("degenerate parameter opener", LT + "parameter= trailing prose", "  trailing prose");
check("degenerate function opener at end", LT + "function=", " ");
const p909 = "the path > 5 is wrong  " + LT + "function=  " + LT + "content" + GT + "  a > b CoMpArison";
const p909Once = rewriteText(p909);
assertion("P909 idempotent", rewriteText(p909Once) === p909Once, "once: " + mask(p909Once));
// Degenerate opener directly followed by another tag (fuzz P/738, P/904):
// the "=" must collapse even when the next char is a tag opener, not just
// whitespace or end-of-string.
const p738 = "newString:" + LT + "parameter=" + LT + "tool_call" + GT + "config value" + LT + "/tool_call" + GT + "history" + GT + " error:a " + GT + " b comparisonnewString:";
assertion("P738 idempotent", rewriteText(rewriteText(p738)) === rewriteText(p738), "once: " + mask(rewriteText(p738)));
const p904 = "The quick brown fox jumps over the lazy dog." + LT + "/tool_call" + GT + "return valueThe tool returned: " + LT + "function=" + LT + "think" + GT + "the path " + GT + " 5 is wrong" + LT + "/think" + GT;
assertion("P904 idempotent", rewriteText(rewriteText(p904)) === rewriteText(p904), "once: " + mask(rewriteText(p904)));

// --- Mixed literal + markup in one string ---
check("mixed", "[Tool result]: " + LT + "tool_call" + GT + "done" + LT + "/tool_call" + GT, "The tool returned:   done ");

// --- No-call-pattern property: narrative outputs contain no identifier( ---
const CALLRE = /\b[\w-]+\(/;
check("no paren in gen output", "[Assistant tool call]: shell(cmd)", "The shell tool ran earlier. cmd)");
console.log("paren-free narrative: " + (CALLRE.test("The shell tool ran earlier. cmd)") ? "BROKEN" : "OK"));

// --- Hook resilience: import plugin, mock ctx, exercise the hook ---
const pluginMod = await import("file://" + target);
let capturedHook = null;
const fakeCtx = { session: { hook: async (name, cb) => { capturedHook = cb; } } };
await pluginMod.default.setup(fakeCtx);
assertion("hook registered", typeof capturedHook === "function");

// string content rewritten
const ev1 = { messages: [{ content: LT + "tool_call" + GT + "x" + LT + "/tool_call" + GT }], system: [] };
await capturedHook(ev1);
assertion("string rewrite", ev1.messages[0].content === " x ", "actual: " + mask(ev1.messages[0].content));

// array parts rewritten
const ev2 = { messages: [{ content: [{ type: "text", text: LT + "think" + GT }] }], system: [] };
await capturedHook(ev2);
assertion("parts rewrite", ev2.messages[0].content[0].text === " ");

// non-text parts untouched
const ev3 = { messages: [{ content: [{ type: "image", url: "x" }] }], system: [] };
await capturedHook(ev3);
assertion("image part skip", ev3.messages[0].content[0].url === "x");

// reasoning parts rewritten (opencode#50814: pseudo-calls land in reasoning too)
const ev7 = { messages: [{ content: [{ type: "reasoning", text: LT + "tool_call" + GT + "x" + LT + "/tool_call" + GT }] }], system: [] };
await capturedHook(ev7);
assertion("reasoning rewrite", ev7.messages[0].content[0].text === " x ", "actual: " + mask(ev7.messages[0].content[0].text));

// null content does not throw
const ev4 = { messages: [{ content: null }], system: [] };
try { await capturedHook(ev4); assertion("null content", true); }
catch (e) { assertion("null content", false, String(e).slice(0, 80)); }

// null parts do not abort later parts
const evNullParts = { messages: [{ content: [null, 42, { type: "text", text: LT + "think" + GT }] }], system: [] };
try {
  await capturedHook(evNullParts);
  assertion("null part skip", evNullParts.messages[0].content[2].text === " ");
} catch (e) { assertion("null part skip", false, String(e).slice(0, 80)); }

// one throwing message does not abort later messages
const evThrowingMessage = {
  messages: [
    { get content() { throw new Error("bad message"); } },
    { content: [{ type: "text", text: LT + "think" + GT }] },
  ],
  system: [],
};
try {
  await capturedHook(evThrowingMessage);
  assertion("throwing message isolation", evThrowingMessage.messages[1].content[0].text === " ");
} catch (e) { assertion("throwing message isolation", false, String(e).slice(0, 80)); }

// missing event.system does not throw
const ev5 = { messages: [] };
try { await capturedHook(ev5); assertion("no system array", true); }
catch (e) { assertion("no system array", false, String(e).slice(0, 80)); }

// system instruction includes markup warning
const ev6 = { messages: [], system: [] };
await capturedHook(ev6);
const sysText = ev6.system.map((s) => s.text).join(" ");
assertion("system mentions markup", sysText.includes("Raw tool markup"));
assertion("system mentions literal forms", sysText.includes("[Assistant tool call]"));

console.log("=== summary: " + pass + " pass, " + fail + " fail ===");