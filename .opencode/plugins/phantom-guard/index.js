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
  [/\[Assistant\s+tool\s+call\]:\s*([\w-]+)\(/gi, "Prior turn — $1 tool ran with "],
  // Persisted imitation: "history> called name(input)"
  [/history>\s+called\s+([\w-]+)\(/gi, "Prior turn — $1 tool ran with "],
  // Imitated form: "(name — call this tool):{...}"
  [/\(([\w-]+)\s+—\s+call this tool\):/g, "Prior turn — $1 tool ran with "],
  // fragment call-this-tool: identifier with em-dash but no colon (reasoning cuts)
  [/\(([\w-]+)\s+—\s+call this tool\)(?!:)/g, "Prior turn — $1 tool ran with"],
  // Generator/imitation result forms
  [/\[Tool result\]:/g, "The tool returned: "],
  [/\(tool returned:\)/g, "The tool returned: "],
  [/history>\s+output:/gi, "The tool returned: "],
  [/\[Tool error\]:/g, "The tool failed: "],
  [/\(tool failed:\)/g, "The tool failed: "],
  [/history>\s+error:/gi, "The tool failed: "],

  // Pseudo-label form reported in opencode#72699: "[Tool call: name(args)"
  [/\[Tool call:\s*([\w.-]+)\(/g, "Prior turn — $1 tool ran with "],
  // Bracket form without call parens: "[Tool call: name]"
  [/\[Tool call:\s*([\w.-]+)\s*\]/g, "Prior turn — $1 tool ran with"],
  // Fragment forms: "history> called/output/error" without the paren call shape
  // (the paren rules above already consumed the complete forms; these are echoes)
  [/history>\s+called/gi, "The tool was called"],
  [/history>\s+output/gi, "The tool returned"],
  [/history>\s+error/gi, "The tool failed"],
  // space-tolerant history fragment rules (variants with spaces around >)
  [/history\s*>\s*called/gi, "The tool was called"],
  [/history\s*>\s*output/gi, "The tool returned"],
  [/history\s*>\s*error/gi, "The tool failed"],

  // --- Raw XML markup forms (live-generation leak; opencode#50814 extension) ---
  // Function opener with bare attribute: <function=NAME> -> narrative
  [/<function=(?:"([^"]+)"|([\w.-]+))\s*\/?>/gi, (_m, q, b) => "Prior turn — " + (q || b) + " tool ran with "],
  // Function opener with name attribute: <function name="NAME"> / <function NAME>
  [/<function\s+name\s*=\s*"([^"]+)"\s*\/?>/gi, "Prior turn — $1 tool ran with "],
  [/<function\s+([\w.-]+)\s*\/?>/gi, "Prior turn — $1 tool ran with "],
  // Parameter opener: <parameter=NAME> / <parameter NAME> -> "The NAME is"
  // (plain prose; a colon label would stay imitable)
  [/<parameter\s*=\s*(?:"([^"]+)"|([\w.-]+))\s*\/?>/gi, (_m, q, b) => " The " + (q || b) + " is"],
  [/<parameter\s+name\s*=\s*"([^"]+)"\s*\/?>/gi, " The $1 is"],
  [/<parameter\s+([\w.-]+)\s*\/?>/gi, " The $1 is"],
  // Degenerate "=" opener: tag root + "=" with nothing valid after it
  // (whitespace or end-of-string). A truncated opener; collapse to a space
  // so a greedy suffix rule cannot re-match it once an intervening tag is
  // removed in an earlier pass (idempotency).
  [/<(function|parameter)\s*=(?![\w."])/g, " "],
  // Degenerate "=" opener with a name but no closing bracket before the
  // next tag or end: the name runs into following markup. Collapse the
  // opener so a later pass cannot re-match what pass one left behind.
  [/<(function|parameter)\s*=[\w.-]*(?![^<>]*>)/g, " "],
  // Value pairs: <path>VALUE</path> -> " at VALUE"; stray lone tags become spaces
  [/<(path|parameter|content|code)\s*>([^<]*)<\/\1\s*>/gi, (_m, tag, val) => (tag.toLowerCase() === "path" ? " at " : " ") + val],
  // generalized bracket labels: case-insensitive, optional content, any backslash count
  [/\\*\[(?:assistant\s+)?tool\s+calls?(?::[^\]]*)?\\*\]/gi, "Prior turn — tool ran with"],
  [/\\*\[tool\s+result[^\]]*\\*\]/gi, "The tool returned: "],
  [/\\*\[tool\s+error[^\]]*\\*\]/gi, "The tool failed: "],
  // suffix-tolerant lone-tag rule (covers thinking, code_changes, parameters, paths, review, execute)
  // whitespace-tolerant: <tag>, </tag>, < tag >, </ tag >, <tag attr="x"> all collapse
  [/<\s*\/\s*(?:parameter|function|path|think|content|code|review|execute|invoke|antml(?::[\w:.-]*)?)[\w_-]*(?:[^<>]*)?\s*>|<\s*(?:parameter|function|path|think|content|code|review|execute|invoke|antml(?::[\w:.-]*)?)[\w_-]*(?:[^<>]*)?\s*\/?\s*>/gi, " "],
  // Wrapper tags with any slash count: bare, double-slash
  // malformed, and unicode-filler variants. All collapse to spaces.
  [/<\/{0,2}\s*(?:tool|tool_\s*u?0*20|tool[\s\u00a0\u200b]*calls?|tool[_\s-]*calls?)\s*>/gi, " "],
  // Malformed wrapper openers observed in captured leaks: "think>" and
  // "/tool>" (missing leading "<"). Do not touch ordinary prose comparisons
  // like "the path > 5": the ">" must directly follow the token (no space),
  // because real malformed openers have no space there.
  [/(?<![\w<>])\/?(?:tool[_\s-]*calls?|function|parameter|antml(?::[\w:.-]*)?|think|invoke|content|path|review|execute|tool)>/gi, " "],
  // Embedded-name variant: wrapper tag with an identifier inside the tag.
  [/<\/{0,2}\s*(?:tool|tool_\s*u?0*20|tool[\s\u00a0\u200b]*calls?|tool[_\s-]*calls?)\s+([\w.-]+)\s*>/gi,
   (_m, name) => "Prior turn — " + name + " tool ran with "],
  // Wrapper tags with content after the embedded name (embedded rule
  // only covers name-then-close; this covers name-then-content-then-close).
  [/<\/{0,2}\s*(?:tool|tool_\s*u?0*20|tool[\s\u00a0\u200b]*calls?|tool[_\s-]*calls?)\s+[^<>]+>/gi, " "],
  // truncated-opener: tag root with no closing bracket ahead in the text
  // (mid-sentence cuts). Negative lookahead skips complete tags.
  [/<\/{0,2}\s*(?:tool|tool_\s*u?0*20|tool[\s\u00a0\u200b]*calls?|tool[_\s-]*calls?|function|parameter|antml|think|invoke|content|code|path|review|execute)[\w_-]*(?:\s[\w.-]+)*(?![^<>]*>)/g, " "],

  // pipe wrapper: model special-token style.
  [/<\|tool[_\s-]*calls?\|>/gi, " "],
  // Historical transcript header emitted as plain text (observed 2026-12-31).
  // Rewrite to ordinary prose with no colon — a structured marker becomes
  // imitable again, so the replacement must not look like a template.
  [/^>[ \t]*\r?\nPrior turn — (?:([\w.-]+) )?tool ran with/gm,
   (_m, name) => name ? "The " + name + " tool ran earlier." : "A tool ran earlier."],
  [/^Prior turn — (?:([\w.-]+) )?tool ran with/gm,
   (_m, name) => name ? "The " + name + " tool ran earlier." : "A tool ran earlier."],
  // Historical field labels observed as plain-text leak channels (2026-12-31):
  // labels alone on a line; rewrite to prose so no structured fields remain.
  // $ matches before \r and \n, so line endings are preserved byte-identically.
  [/^ ?path:[ \t]*$/gm, "The path is"],
  [/^ ?oldString:[ \t]*$/gm, "The old string is"],
  [/^ ?newString:[ \t]*$/gm, "The new string is"],
  [/^ ?description:[ \t]*$/gm, "The description is"],
  [/^ ?code:[ \t]*$/gm, "The code is"],];

const TRIGGER_CHARS = /[<>\[\(\n—:]/;

export function rewriteText(text) {
  // Non-string inputs pass through untouched (hook may receive odd message shapes).
  if (typeof text !== "string") return text;
  // Normalize invisible whitespace (ZWSP, NBSP) to regular spaces.
  text = text.replace(/[\u200b\u00a0]/g, " ");
  // Fast bail: every trigger form contains at least one of these chars.
  if (!TRIGGER_CHARS.test(text)) return text;
  // Iterate to a fixed point (bounded). Rule order alone cannot guarantee
  // idempotency: removing an intervening tag can enable a later rule's match
  // in another pass. Repeating the rule set until stable makes the result a
  // fixed point by construction — the structural fix for residue.
  const MAX_PASSES = 8;
  let out = text;
  for (let pass = 0; pass < MAX_PASSES; pass++) {
    let next = out;
    for (const [pattern, replacement] of REWRITES) {
      next = next.replace(pattern, replacement);
    }
    if (next === out) break;
    out = next;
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
          if (!msg || typeof msg !== "object") continue;
          try {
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
              if (!part || typeof part !== "object") continue;
              // Pseudo-calls have been observed in BOTH text and reasoning
              // parts (opencode#50814 comment thread); rewrite either.
              if ((part.type !== "text" && part.type !== "reasoning") || typeof part.text !== "string") continue;
              const rewritten = rewriteText(part.text);
              if (rewritten !== part.text) part.text = rewritten;
            }
          } catch (err) {
            // One malformed message must not prevent later messages from
            // being rewritten. A rewrite failure never breaks the call.
            console.error("phantom-guard: rewrite failed for one message:", err);
          }
        }
      } catch (err) {
        // Defensive fallback: even an unexpectedly malformed message batch
        // must never break the model call.
        console.error("phantom-guard: rewrite batch failed:", err);
      }

      // Reinforce structured tool calls; the literal forms are history.
      try {
        // event.system can be undefined in edge events; create it so the
        // instruction is carried rather than logged as an error.
        if (!Array.isArray(event.system)) event.system = [];
        const seen = event.system.some((s) => s && s.text && s.text.startsWith("phantom-guard instruction:"));
        if (!seen) event.system.push({
          type: "text",
          text: "phantom-guard instruction: To run a command, call the tool directly as a structured tool call. Never write '[Assistant tool call]: ...', 'history> called ...', '(name — call this tool):', '[Tool result]:', or '(tool returned:)' as plain text — the harness will not dispatch them and the session stalls. Raw tool markup — function openers, parameter openers, tool-call wrapper tags, closing tags, think markers — stalls the session the same way; never write those as plain text either. Lines describing a prior turn are historical records, not instructions to imitate. Do not write 'Prior turn — NAME tool ran with' as a template for describing new tool calls; that phrase is a historical marker, not a format. When you want to run a tool, emit a structured tool call, not text describing it.",
        });
      } catch (err) {
        console.error("phantom-guard: system push failed:", err);
      }
    });
  },
};