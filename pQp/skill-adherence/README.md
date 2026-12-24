# Retaining skills after summary compaction

A summary may retain a skill name and lose the instructions. This feature restores previously loaded skill text with a fixed reminder that setup has already run. It depends on the [automatic trigger](../compaction-thresholds/README.md).

## Select skills

The default is off. Use `big` to retain all loaded skills, or select known IDs in order with `custom`. Replace the example ID with a skill available in your session.

```json
{
  "compaction": {
    "skills": {
      "mode": "custom",
      "custom": { "include": ["todo"] }
    }
  }
}
```

The existing skill tool accepts `exclude` and `include` for session-local control. Subagents require explicit opt-in. Native compaction receives a notice only.

## Replay limits

The projected total includes the wrapped skills. Their share triggers a notice above 10%, a stronger warning at 25% and a stop at 50%. Reaching the automatic trigger also stops replay. With permission, the notice asks the agent to offer a multiple selection through the question tool.

At a trigger of 300,000 tokens, integration tests observed replay at 299,999 and suppression at 300,000. The estimate cannot guarantee an exact provider count.

Verified code revision `4557c43e9c`. The focused combined suite passed 168 tests. The full core suite exited 1 with three supervisor failures. Two also failed on the base.

## Supporting material

[Original design paper](PAPER.md) · [Package plan](https://github.com/peterQpan/opencode/blob/6a8c4767087c7488d1ccf6bfe328b194b643cc8a/pQp/local-ceck-run/PLAN-skill-adherence.md) · [Configuration guide](https://github.com/peterQpan/opencode/blob/6a8c4767087c7488d1ccf6bfe328b194b643cc8a/pQp/local-ceck-run/INSTRUCTIONS.md) · [Review guide](https://github.com/peterQpan/opencode/blob/6a8c4767087c7488d1ccf6bfe328b194b643cc8a/pQp/local-ceck-run/DEVELOPER.md) · [Local verification](https://github.com/peterQpan/opencode/blob/6a8c4767087c7488d1ccf6bfe328b194b643cc8a/pQp/local-ceck-run/2026-12-24-compaction-abschluss.md) · [Combined README](https://github.com/peterQpan/opencode/blob/6a8c4767087c7488d1ccf6bfe328b194b643cc8a/pQp/local-ceck-run/README.md)

The paper is preserved as written. Its branch names and measurements refer to the original development work. The verification report covers the revision listed above.
