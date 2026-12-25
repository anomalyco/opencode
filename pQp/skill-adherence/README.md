# Retaining skills after summary compaction

A summary may retain a skill name and lose the instructions. This feature restores previously loaded skill text with a fixed reminder that setup has already run. It uses OpenCode’s existing buffered ceiling.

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

The integration cases set a 300,000-token ceiling through the existing buffer and check replay just below it and suppression at equality. Token estimates may differ from provider counts.

## Design

[Skill adherence paper](PAPER.md)

## Guided agent setup

Load the `skill-adherence-setup` skill from `.opencode/skills/skill-adherence-setup/SKILL.md` to discuss configuration and review agent instruction files. The [current-branch agent instructions](INSTRUCTIONS.md) list the supported settings, mandatory user decision gates, optional backup, and rollback.
