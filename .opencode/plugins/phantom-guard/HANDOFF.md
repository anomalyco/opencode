# HANDOFF: phantom-guard — registration fix + audit hardening (updated 2026-12-31)

## What broke

phantom-guard existed on disk but was never registered — a dead tool call went uncorrected because the plugin never loaded. This gap ran unnoticed for 7 days (Dec 23–30) and every session in that window — including the entire HackerOne run (Oct 5–Dec 19) — had zero loop protection.

Root cause: opencode does NOT auto-scan `plugins/` for global plugins. They must be listed in `opencode.jsonc`. The schema's singular `"plugin"` key is deprecated; the correct key is `"plugins"` (plural, array). Paths must be absolute — `~` is not expanded.

## The fix

In `~/.config/opencode/opencode.jsonc`:

```jsonc
"plugins": [
  "/home/openchamber/.config/opencode/plugins/phantom-guard"
],
```

## Installation rule (never skip)

**Copy the plugin dir AND wire it in — both steps, every time.** An unregistered plugin is a dead plugin. After any install or config change:

1. Plugin dir exists at the registered path
2. `"plugins"` key present in `opencode.jsonc` (plural, absolute path)
3. Module loads under node
4. plugin-file reload or service restart confirmed from live logs

## Machine status (2026-12-31)

| Host | Config tree | Status |
|------|-------------|--------|
| jellyfin host | bind-mounted from sandbox (`/opt/openchamber/data/opencode/config`) | Registered + loaded. Plugin-file edits hot-reload through file watchers; restart after config changes unless live logs prove reload. |
| second instance | `/opt/openchamber/data/opencode/config` (owner `instance owner`) | Plugin dir pushed Dec 29, registered (line 3). Polish pass Dec 30: push the updated `index.js`, `README.md`, `package.json`, and test scripts here, preserving `instance owner` ownership; back up `opencode.jsonc` first. |

## Current state (2026-12-31 audit)

- Rule set: 42 rules across literal forms, bracket pseudo-labels, raw-XML markup (including `review` and `execute`, whitespace-tolerant forms, `function_calls`, and `antml:*`), malformed wrapper openers, historical transcript headers and field labels, invisible-whitespace normalization, and pipe wrappers.
- Hardening: fast-bail prefilter (skip rule loop when text has no `< > [ (` chars), named exports (`REWRITES`, `rewriteText`) so tests import real code, guards for non-array `messages`, null message/part entries, missing `system`, and independent plugin generations.
- System instruction: single push with dedupe guard (marker prefix `phantom-guard instruction:`).
- Test suites: pg-audit 94/94, pg-trigger 30/30 + controls — all pass on the audited build.
- Post-compaction sweep (2026-12-30, session (recorded locally)): zero unexplained pseudo-call literals in stored messages; one poisoned call surfaced an error and recovered on retry — the loop working as designed.

## Verification (run on each host after any change)

```bash
# 1. Config has the key (plural, absolute path)
grep -A2 '"plugins"' ~/.config/opencode/opencode.jsonc

# 2. Plugin module loads
node --input-type=module -e "import('/home/openchamber/.config/opencode/plugins/phantom-guard/index.js').then(m=>console.log('OK:', m.default.id))"
# expect: OK: phantom-guard

# 3. Test suites pass
node ~/.config/opencode/plugins/phantom-guard/pg-audit.mjs   # expect: 94 pass, 0 fail
node ~/.config/opencode/plugins/phantom-guard/pg-trigger.mjs  # expect: 30 pass, 0 fail, controls OK

# 4. After opencode restart, confirm hook is active — no pseudo-call literals in new messages:
#    (grep stored messages for the literal forms — zero unexplained hits = working)
```

Plugin file edits hot-reload via file watchers (verified 2026-12-31 on both boxes — edits reload within seconds, no restart). Config-file (opencode.jsonc) reload behavior is version-dependent and was NOT re-verified today; restart remains the safe path after config changes. Full effect at next session boundary.

## Never-break checklist

- [ ] `"plugins"` key present (plural — singular is deprecated)
- [ ] Absolute path, no `~`
- [ ] Plugin dir exists at the path
- [ ] Module loads under node (command above)
- [ ] pg-audit and pg-trigger suites pass on the on-disk build
- [ ] opencode restarted since the config change
- [ ] AGENTS.md section reflects the registration rule

## Push to .10 (manual, sudo required)

1. Copy `index.js`, `README.md`, `package.json`, `pg-audit.mjs`, `pg-trigger.mjs`, `pg-probe.mjs`, `HANDOFF.md` to `/opt/openchamber/data/opencode/config/plugins/phantom-guard/`.
2. Preserve `instance owner:instance owner` ownership (`sudo chown instance owner:instance owner`).
3. Back up `opencode.jsonc` before touching it (`opencode.jsonc.bak-<date>`).
4. Run steps 1–3 of the verification commands on .10.
