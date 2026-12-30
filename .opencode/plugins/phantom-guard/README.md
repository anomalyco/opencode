# phantom-guard

Local mitigation for opencode issue #50814 (phantom tool calls after compaction).

## The problem

opencode issue #50814: after an automatic compaction, the `<recent-context>` block holds prior turns as literal text — `[Assistant tool call]: shell({...})` / `[Tool result]: ...`. Models copy that format as plain text instead of emitting structured tool parts; the harness never dispatches them, the turn ends `finish=stop` with no error, and the session goes idle looking done. The model also fabricates the `[Tool result]:` block — plausible output for a command that never ran. Reproduced 2.0.14 → 2.4.5 across models and endpoints; trigger shape is `compaction.auto: true` + a `keep.tokens` window. The imitation then gets persisted into the NEXT checkpoint, so the loop self-reinforces.

## The fix (plugin)

`~/.config/opencode/plugins/phantom-guard/` — a context hook that rewrites every known pseudo-call form into narrative prose with no `identifier(` call pattern, so there is nothing for the model to imitate. A system instruction reinforces structured tool calls.

**20 rewrite rules**, in three families:

- **9 literal forms** — `[Assistant tool call]: name(...)`, `history> called name(...)`, `(name — call this tool):`, and the result/error variants (`[Tool result]:`, `(tool returned:)`, `history> output:`, `[Tool error]:`, `(tool failed:)`, `history> error:`).
- **2 bracket pseudo-labels** — from opencode#72699: `[Tool call: name(` and `[Tool call: name]`.
- **9 raw-XML-markup rules** — function openers (bare, quoted, name-attr, bare-name), parameter openers (same variants), value pairs (`<path>`, `<content>`, `<code>`), lone tags, and wrapper tags (bare, double-slash, unicode-filler, `function_calls`, `antml:*` wildcard with attribute tolerance).

Rewrites apply to **text and reasoning** parts (the thread confirms pseudo-calls land in reasoning; Qwen4 replays thinking into resends so leaks compound) and to checkpoint messages, which carry content as a joined string rather than an array.

Hardening since the first pass:

- **Fast-bail prefilter** — if a string contains none of `< > [ (`, it skips the rule loop entirely. Zero behavior change, measurable speedup on large contexts.
- **Named exports** (`REWRITES`, `rewriteText`) — test suites import the real code instead of regex-extracting it from source.
- **Guards** — non-array `event.messages`, missing `event.system`, and double `setup()` calls are all tolerated without throwing or duplicating the instruction.

Live watcher hot-reloads edits (verified reload==write time, zero errors).

## Installation = registration (never skip this)

**Copy the plugin dir AND wire it in — both steps, every time.** The plugin dir is NOT auto-scanned; an unregistered plugin is a dead plugin. This exact gap went unnoticed from Dec 23 to Dec 30, 2026: the plugin sat on disk, every session ran unprotected, and a tool call went uncorrected.

Install procedure (both steps required):

1. **Copy** the plugin dir to `~/.config/opencode/plugins/phantom-guard/` (or the project's `.opencode/plugins/`).
2. **Register** it in `opencode.jsonc` under `"plugins"` (plural — the schema's singular `"plugin"` key is deprecated), with an **absolute path** (`~` is not expanded):

```jsonc
"plugins": [
  "/home/openchamber/.config/opencode/plugins/phantom-guard"
],
```

3. **Restart** opencode — config changes do NOT hot-reload.
4. **Verify** registration is live:
   - `grep -A2 '"plugins"' ~/.config/opencode/opencode.jsonc` — expect the absolute path
   - `node --input-type=module -e "import('<plugin-dir>/index.js').then(m=>console.log('OK', m.default.id))"` — expect `OK phantom-guard`

**Never-break checklist** (run after any install or config change): plugin dir exists at the registered path → `"plugins"` key present → module loads → opencode restarted since the config change. See `HANDOFF.md` for the cross-machine push procedure and the full checklist.

## Test suites

- `pg-audit.mjs` — 54 checks: all rule categories, edge cases (empty, prose, code, CRLF, unrelated tags), hook resilience (string/array/null content, missing system, image-part skip, reasoning rewrite), and system-instruction coverage.
- `pg-trigger.mjs` — 29 deliberate triggers pushed through the real hook, plus negative controls (prose and code must pass through byte-identical).
- `pg-probe.mjs` — read-only probe over the captured leak files (`leak-54428.txt`, `leak-66896.txt`); reports structural-keyword and call-pattern residue.

Every markup token in these scripts is built from char codes, so no raw angle-bracket text appears in any literal — the harness cannot misparse the tests themselves.

## Upstream & test context

PR anomalyco/opencode#75527 (fork cybernetamd/opencode, branch compaction-imitation — serializer-side fix in compaction.ts + recent-text.ts; gap-analysis comment posted). Local plugin at `~/.config/opencode/plugins/phantom-guard/` (DCO signed); test scripts live in the same directory.
