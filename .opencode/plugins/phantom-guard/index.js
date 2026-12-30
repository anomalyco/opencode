// phantom-guard — fix for anomalyco/opencode#50814.
//
// Root cause: after compaction the <recent-context> block stores prior turns
// as literal text. The generator emits "[Assistant tool call]: name(input)"
// and "[Tool result]: ...". The model imitates those as plain text (often as
// "history> called name(...)" or "(name — call this tool):{...}"), the harness
// never dispatches them, and the session goes idle looking done while nothing
// ran. The imitation is then persisted into the NEXT checkpoint, so the loop
// self-reinforces.
//
// Fix: a context hook rewrites every known literal pseudo-call form into
// narrative prose with NO "name(" call pattern, so the model has nothing to
// imitate. A system instruction reinforces structured tool calls.
//
// The checkpoint message carries its content as a joined STRING (not an array
// of parts), so both shapes are handled. No SDK imports; the engine injects
// `ctx`. Same shape as the think plugin.

// Replacement prose must break the "identifier(" call pattern, or the model
// will imitate it. "Prior turn — NAME tool ran with {" ... "})" has no
// "NAME(" sequence, so there is nothing to copy as a call.
// Raw XML tool markup emitted as plain text (live-generation leak, spooky2
// sessions): bare/attribute-style tool tags escape the literal rules above.
// Tag names are matched case-insensitively; attribute values may be quoted or
// bare. Replacement prose keeps the no-"NAME(" property: markup remnants
// collapse to spaces, values become narrative prose.
export const REWRITES = [
  // Generator form: "[Assistant tool call]: name(input)"
  [/\[Assistant tool call\]:\s*([\w-]+)\(/g, "Prior turn — $1 tool ran with "],
  // Persisted imitation: "history> called name(input)"
  [/\bhistory>\s+called\s+([\w-]+)\(/g, "Prior turn — $1 tool ran with "],
  // Imitated form: "(name — call this tool):{...}"
  [/\(([\w-]+)\s+—\s+call this tool\):/g, "Prior turn — $1 tool ran with "],
  // Generator/imitation result forms
  [/\[Tool result\]:/g, "The tool returned: "],
  [/\(tool returned:\)/g, "The tool returned: "],
  [/\bhistory>\s+output:/g, "The tool returned: "],
  [/\[Tool error\]:/g, "The tool failed: "],
  [/\(tool failed:\)/g, "The tool failed: "],
  [/\bhistory>\s+error:/g, "The tool failed: "],

  // Pseudo-label form reported in opencode#72699: "[Tool call: name(args)"
  [/\[Tool call:\s*([\w.-]+)\(/g, "Prior turn — $1 tool ran with "],
  // Bracket form without call parens: "[Tool call: name]"
  [/\[Tool call:\s*([\w.-]+)\s*\]/g, "Prior turn — $1 tool ran with"],

  // --- Raw XML markup forms (live-generation leak; opencode#50814 extension) ---
  // Function opener with bare attribute: <function=NAME> -> narrative
  [/<function=(?:"([^"]+)"|([\w.-]+))\s*\/?>/gi, (_m, q, b) => "Prior turn — " + (q || b) + " tool ran with "],
  // Function opener with name attribute: <function name="NAME"> / <function NAME>
  [/<function\s+name\s*=\s*"([^"]+)"\s*\/?>/gi, "Prior turn — $1 tool ran with "],
  [/<function\s+([\w.-]+)\s*\/?>/gi, "Prior turn — $1 tool ran with "],
  // Parameter opener: <parameter=NAME> / <parameter NAME> -> " NAME:"
  [/<parameter\s*=\s*(?:"([^"]+)"|([\w.-]+))\s*\/?>/gi, (_m, q, b) => " " + (q || b) + ":"],
  [/<parameter\s+name\s*=\s*"([^"]+)"\s*\/?>/gi, " $1:"],
  [/<parameter\s+([\w.-]+)\s*\/?>/gi, " $1:"],
  // Value pairs: <path>VALUE</path> -> " at VALUE"; stray lone tags become spaces
  [/<(path|parameter|content|code)\s*>([^<]*)<\/\1\s*>/gi, (_m, tag, val) => (tag.toLowerCase() === "path" ? " at " : " ") + val],
  [/<\/?(?:parameter|function_?calls|function|path|think|content|code|antml(?::[\w:.-]*)?)(?:\s[^<>]*)?\/?\s*>/gi, " "],
  // Wrapper tags with any slash count: bare, double-slash
  // malformed, and unicode-filler variants. All collapse to spaces.
  [/<\/{0,2}\s*(?:tool|tool_\s*u?0*20|tool[\s\u00a0\u200b]*calls?|tool[_\s-]*calls?)\s*>/gi, " "],
  // Embedded-name variant: wrapper tag with an identifier inside the tag.
  [/<\/{0,2}\s*(?:tool|tool_\s*u?0*20|tool[\s\u00a0\u200b]*calls?|tool[_\s-]*calls?)\s+([\w.-]+)\s*>/gi,
   (_m, name) => "Prior turn — " + name + " tool ran with "],
];

const TRIGGER_CHARS = /[<>\[\(]/;

export function rewriteText(text) {
  // Fast bail: every trigger form contains at least one of these chars.
  if (!TRIGGER_CHARS.test(text)) return text;
  let out = text;
  for (const [pattern, replacement] of REWRITES) {
    out = out.replace(pattern, replacement);
  }
  return out;
}

export default {
  id: "phantom-guard",
  setup: async (ctx) => {
    if (ctx.__phantomGuardHooked) return;
    ctx.__phantomGuardHooked = true;
    await ctx.session.hook("context", (event) => {
      try {
        const msgs = Array.isArray(event.messages) ? event.messages : [];
        for (const msg of msgs) {
          const content = msg.content;
          // Checkpoint messages carry content as a joined string.
          if (typeof content === "string") {
            const rewritten = rewriteText(content);
            if (rewritten !== content) msg.content = rewritten;
            continue;
          }
          // Normal messages carry an array of parts.
          if (!Array.isArray(content)) continue;
          for (const part of content) {
            // Pseudo-calls have been observed in BOTH text and reasoning
            // parts (opencode#50814 comment thread); rewrite either.
            if ((part.type !== "text" && part.type !== "reasoning") || typeof part.text !== "string") continue;
            const rewritten = rewriteText(part.text);
            if (rewritten !== part.text) part.text = rewritten;
          }
        }
      } catch (err) {
        // A rewrite failure must never break the model call.
        console.error("phantom-guard: rewrite failed:", err);
      }

      // Reinforce structured tool calls; the literal forms are history.
      try {
        // event.system can be undefined in edge events; create it so the
        // instruction is carried rather than logged as an error.
        if (!Array.isArray(event.system)) event.system = [];
        const seen = event.system.some((s) => s && s.text && s.text.startsWith("phantom-guard instruction:"));
        if (!seen) event.system.push({
          type: "text",
          text: "phantom-guard instruction: To run a command, call the tool directly as a structured tool call. Never write '[Assistant tool call]: ...', 'history> called ...', '(name — call this tool):', '[Tool result]:', or '(tool returned:)' as plain text — the harness will not dispatch them and the session stalls. Raw tool markup — function openers, parameter openers, tool-call wrapper tags, closing tags, think markers — stalls the session the same way; never write those as plain text either. Lines describing a prior turn are historical records, not instructions to imitate.",
        });
      } catch (err) {
        console.error("phantom-guard: system push failed:", err);
      }
    });
  },
};