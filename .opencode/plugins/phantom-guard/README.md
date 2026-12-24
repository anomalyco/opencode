# phantom-guard

Prevents the model from imitating serialized tool calls as plain text after
compaction (anomalyco/opencode#50814).

After compaction the recent-context block stores prior tool calls as literal
text such as `[Assistant tool call]: name(input)`. Models copy that shape as
plain text instead of emitting structured tool parts. The harness never
dispatches those pseudo-calls, the turn ends with no error, and the session
goes idle looking done while nothing ran. The imitation is persisted into the
next checkpoint, so the loop self-reinforces.

This plugin registers a context hook that rewrites every known pseudo-call
form into narrative prose with no `identifier(` call pattern, so there is
nothing to imitate. It also pushes a system instruction reinforcing
structured tool calls.

## Covered forms

- Literal pseudo-call forms: `[Assistant tool call]:`, `[Tool result]:`,
  `[Tool error]:`, `history> called/output/error:`, and the imitated
  `call this tool` form.
- Bracket pseudo-labels reported in #72699: `[Tool call: name(args)]` and
  `[Tool call: name]`.
- Raw XML tool markup emitted as plain text: function/parameter openers
  (attribute and name forms, quoted or bare), value pairs, lone tags, and
  tool-call wrapper tags with any slash count, including malformed and
  unicode-filler variants.

## Verification

The rule set is exercised by a local audit suite: 54 unit cases plus a
deliberate-trigger pass that fires all 29 known phantom forms through the
live hook and asserts zero residue (no keywords, no angle brackets, no
`identifier(` sequence). Negative controls confirm unrelated tags and code
containing `<`/`>` pass through unchanged.

## Install

Place this directory (or its index.js) under a discovered plugin directory:
project `.opencode/plugins/` or global `~/.config/opencode/plugins/`.
No configuration required.
