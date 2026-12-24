# Automatic compaction thresholds

An earlier summary can keep a long session manageable while preserving the model's request capacity. The effective trigger is the smaller of the buffered ceiling and the configured target. Automatic decisions and background preparation use that same trigger.

## Configure a target

```json
{
  "compaction": {
    "thresholds": [
      { "context": 300000, "percent": "80%" },
      { "context": 600000, "percent": "50%" },
      { "context": 1300000, "percent": "30%" },
      { "context": 5000000, "percent": "12%" }
    ]
  }
}
```

These four classes apply by default. The smallest covering class wins, with the last class covering larger windows. A custom list replaces the defaults. Use an empty list to turn classes off.

Provider or model settings take precedence. An absolute `compactionThreshold` wins over `compactionThresholdPercent`. Without a known window the existing overflow behavior remains.

## Limits

Keep the target above the system prompt and retained context to avoid repeated compaction. With a 64,000-token input window the default 16,000-token minimum reserve caps the trigger at 48,000. Explicitly setting a 15% buffer instead gives a 54,400 ceiling and a 51,200 class trigger.

Verified code revision `90735f9b7f`. The focused checks passed 132 core tests and four schema tests.

## Supporting material

[Original design paper](PAPER.md) · [Package plan](https://github.com/peterQpan/opencode/blob/6a8c4767087c7488d1ccf6bfe328b194b643cc8a/pQp/local-ceck-run/PLAN-compaction-thresholds.md) · [Configuration guide](https://github.com/peterQpan/opencode/blob/6a8c4767087c7488d1ccf6bfe328b194b643cc8a/pQp/local-ceck-run/INSTRUCTIONS.md) · [Review guide](https://github.com/peterQpan/opencode/blob/6a8c4767087c7488d1ccf6bfe328b194b643cc8a/pQp/local-ceck-run/DEVELOPER.md) · [Local verification](https://github.com/peterQpan/opencode/blob/6a8c4767087c7488d1ccf6bfe328b194b643cc8a/pQp/local-ceck-run/2026-12-24-compaction-abschluss.md) · [Combined README](https://github.com/peterQpan/opencode/blob/6a8c4767087c7488d1ccf6bfe328b194b643cc8a/pQp/local-ceck-run/README.md)

The paper is preserved as written. Its branch names and measurements refer to the original development work. The verification report covers the revision listed above.

## Guided agent setup

Load the `compaction-threshold-setup` skill from `.opencode/skills/compaction-threshold-setup/SKILL.md` to discuss model-specific thresholds and safe setup. The [current-branch agent instructions](INSTRUCTIONS.md) list all settings, optional backup, validation, and rollback. The older linked configuration guide in Supporting material documents a historical revision.
