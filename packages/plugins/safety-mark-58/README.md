# Safety Mark 58 for OpenCode

The MarkVII 100 safety layer, ported to OpenCode as a plugin: every tool call is
tiered, LOCKED calls need your approval, everything is written to an audit log,
and only you can flip the bypass switch.

## What it does

**Tiers.** Every tool call and permission request is classified:

| Tier | Calls | Behavior |
| --- | --- | --- |
| INFO | read, glob, grep, list, webfetch, websearch, todo, session-search, ... | Logged, runs |
| GUARDED | edit, write, patch, cd, artifact, image-generate, video-generate | Logged, runs (OpenCode's own file permissions still apply) |
| LOCKED | shell, subagent, automation, machine, unknown tools | Logged, and an `allow` is escalated to `ask`, so you confirm it |

**Escalation.** Destructive patterns in a call's input bump any tier to LOCKED:
`rm -rf`, `sudo`, `mkfs`, `dd if=`, `git push --force`, `git reset --hard`,
`chmod 777`, `shutdown`, `curl ... | sh`, fork bombs, `DROP TABLE`, writes into
`/dev/sd*`, and more. A false positive only costs you one extra confirmation;
nothing is ever blocked silently.

**Audit log.** Every call, gate decision and result is appended to
`.opencode/safety_audit.jsonl` in the project, one JSON object per line, with a
timestamp, the tier, the tool or action, the call ID, the session, and a 500
character summary of the input. Bypassed calls are marked `"bypass": true`.

**Bypass.** Set `{ "safety_bypass": true }` in `.opencode/safety-mark-58.json`
in the project. The file is read once at plugin startup, so a change needs a
restart of OpenCode. There is deliberately no tool, command or config path the
model can use to toggle it: the switch is yours. While it is on, LOCKED calls
run straight through, and every one of them is still written to the audit log
marked bypassed.

## Config

`.opencode/safety-mark-58.json` (all keys optional):

```json
{
  "safety_bypass": false,
  "unknown_tier": "LOCKED",
  "tiers": {
    "shell": "LOCKED",
    "webfetch": "INFO"
  },
  "audit_path": ".opencode/safety_audit.jsonl"
}
```

- `unknown_tier` is what any tool or action not in the built-in map gets.
  `LOCKED` is the Mark-LI default (unknown means confirm). Set `GUARDED` if
  third-party MCP tools should run without a prompt.
- `tiers` overrides the tier for any tool or action by name.
- `audit_path` moves the audit log; it is relative to the project directory
  unless absolute.

## Loading it

From inside this repository, OpenCode picks the plugin up through the config
(`opencode.json`):

```json
{
  "plugin": ["@opencode/plugin-safety-mark-58"]
}
```

In a project you want protected without installing the package, the single file
`index.ts` also runs directly as a local plugin from `.opencode/plugin/`.

## Notes

- The gate rides OpenCode's permission system: it escalates `allow` to `ask`
  through the `permission.evaluate` hook, so "allow always" answers still save
  through OpenCode as usual, and unattended sessions (automations, background
  runs) keep OpenCode's own rule that an escalated ask must be explicitly
  allowed or it is denied.
- Read-only tools may never pass through a permission check, so some INFO calls
  are audited without a `gate` line. That is the audit working, not a gap: a
  read cannot mutate anything.
