### Issue for this PR

No issue: `/goal` already exists, so this is a small addition to it rather than a new feature. Happy to open one if you want the tracking.

### Type of change

- [x] New feature

### What does this PR do?

`/goal` accepts the reviewer's `done` on the conversation's evidence. This adds `--gate`, a command that must exit 0 before `done` is accepted:

```
/goal --gate "bun test" finish the migration
```

The gate runs with `/bin/sh -c` in the session's own directory (10-minute timeout), so it checks the work in place. A failing gate turns `done` into one more round, with `The gate failed (exit N): <last lines>` as the reason and a next step of fixing what it reports. A passing gate is necessary but not sufficient: the reviewer still decides. The gate survives `pause`/`resume`, `/goal` with no arguments shows it, and a new objective without one clears it. Nothing else about the loop changes — round cap, stall detection, wait limit and the boot check are as they are today.

### How did you verify your code works?

Two cases in `packages/core/test/plugin/goal.test.ts`:

- `--gate "true"` reaches `complete` after one review.
- a gate that fails once and then passes (it writes a marker file) produces a continuation containing `The gate failed (exit 1): building`, then completes on the second review with `rounds: 1`.

```
cd packages/core && bun test test/plugin/goal.test.ts
18 pass, 0 fail
```

`tsc --noEmit -p packages/core/tsconfig.json` is clean and prettier is applied to the three changed files.

### Screenshots / recordings

No UI change.

### Checklist

- [x] I have tested my changes locally
- [x] I have not included unrelated changes in this PR
