# Usage-limit resume

## Part 1: Behavior

**Goal.** When a model provider's usage window runs out, such as a Claude plan's five-hour allowance, the session
pauses, shows when it will continue, and continues by itself once the window resets. The user does not have to send a
message again. The behavior applies to every provider that tells OpenCode when its limit resets.

**Why now.** Today a session retries a refused call about ten times, waiting at most 15 minutes between tries, and then
fails. A five-hour window is therefore never waited out, and the session stops with an error.

### Scenarios

- **Claude plan window.** Given a Claude plan session whose five-hour window is exhausted and reports a reset three
  hours away, When the agent's step runs, Then the session shows the retry countdown with the window's error message,
  waits until the reset, and runs the same step again from the reloaded history.
- **HTTP provider with a long `retry-after`.** Given a provider answers 429 with `retry-after: 18000`, When the step
  runs, Then the session waits 5 hours. Ten short retries are not spent first.
- **OpenCode Go limit.** Given OpenCode Console refuses a request with a Go limit error whose `resetsAt` is two hours
  ahead, When the step runs, Then the session waits until that time. A workspace budget refusal that also names a reset
  still fails at once, because a budget reset is a spending decision, not a usage window.
- **Short throttle.** Given a provider answers 429 with `retry-after: 20`, Then the session retries as it does today.
- **Window too far away.** Given the reset is more than seven days away, Then the step fails at once with the existing
  error message.
- **Pause budget.** Given the provider still refuses after three usage-window pauses in one step, Then the step fails.
- **Interruption.** Given the user interrupts a paused session, Then the pause ends and the turn stops, as it does for
  any retry wait.
- **No reset time.** Given a limit with no reset time (a spend cap, a billing quota, or a provider that sends no
  `retry-after`), Then the session fails as it does today. OpenCode does not guess a reset.
- **One-shot calls.** Given a one-shot call such as a title or a one-off generation, Then it never pauses. It fails as
  it does today.
- **Flag off.** Given `usage_limit_resume` is off, Then every scenario above behaves as it does today.

### Acceptance criteria

- A usage window longer than 15 minutes pauses the step until the reset, up to seven days, for at most three pauses per
  step.
- A pause publishes the existing `session.retry.scheduled` event with `at` set to the resume time and the provider's
  error as its error. No new public event or field is added.
- A pause does not spend the transient retry budget. A later short throttle in the same step still gets its normal
  retries.
- A Claude plan limit that names its reset becomes a quota error (`AIError.QuotaExceeded`) whose `retryAfterMs` is the
  wait: the reset time minus the moment the refusal was observed.
- Behavior with the flag off is unchanged. No existing test changes expectation.

## Part 2: Technical

### Contracts

- `ModelRetry.Input` gains `pauseForUsage?: boolean`. Only the session runner sets it. One-shot calls and
  `ModelRetry.retry` leave it unset.
- `usageWindowWait(input, now)` returns the wait in milliseconds when all of these hold:
  - `pauseForUsage` is true.
  - The reason is `RateLimit` or `QuotaExceeded`.
  - The wait is `cause.retryAfterMs`, or, when that is unset, the `resetsAt` minus `now` in the body of an OpenCode Go
    refusal (a body that names `GoUsageLimitError`).
  - The wait is greater than `RETRY_AFTER_MAX` (15 minutes).
- A usage-window decision returns `{ attempt, delay, retry }`. `retry` is true when the wait is at most seven days and
  fewer than three pauses have happened in this step. The decision ignores the proposed `retry` flag, because waiting for
  the window to reset is what makes the retry worthwhile.
- A usage-window decision does not advance the general schedule or the unreachable-host schedule.
- `SessionRunnerRetry.Input` gains `pauseForUsage?: boolean`. `runStep` in `packages/core/src/session/runner/llm.ts` sets
  it from `flags.enabled("usage_limit_resume")`.
- The wait itself reuses `SessionRunnerRetry.make().wait`, which publishes `session.retry.scheduled` and sleeps. The
  execution claim is held for the whole wait, so the existing restart recovery resumes the step.
- Claude plan limits need no Claude-specific code. `convert-claude-stream.ts` already turns a limited refusal into an
  `AIError.QuotaExceeded` whose `retryAfterMs` is the reset minus the observation time, and whose `body` carries the
  rejected window. The pause reads those fields like any provider's. A limit without a reset has no `retryAfterMs`, so it
  does not pause.
- Flag: `usage_limit_resume` in `packages/schema/src/config/flag.ts`. It is on in local and dev builds and off in
  releases, and it is not opt-in-only.

### Constraints

- No route or event changes. The flag key does change the generated API surface: the config flag list appears in
  `packages/protocol/openapi.json` and in the TypeScript and Rust clients, so those are regenerated.
- The non-pause path keeps `RETRY_AFTER_MAX`. Only usage-window pauses use longer waits.
- Compaction (`packages/core/src/session/compaction.ts`) keeps its current policy call and does not pause in this slice.
- Pause precision is the provider's precision. A `retry-after` is whole seconds, and a reset in a body is as precise as
  the body.
- With several Claude accounts, the pause uses the reset of the last account that refused. It does not wait for the
  earliest reset among them.
- A restart during a pause resumes the step. Each recovery counts against the recovery attempt accounting that already
  exists. That accounting is unchanged here.

### Slices and TDD plan

1. Tests first, in `packages/core/test/session-runner-retry.test.ts`. Cover these cases:
   - A five-hour `RateLimit` pauses with the exact delay when the flag is on.
   - The same error keeps the 15-minute cap when the flag is off.
   - A `QuotaExceeded` with a reset pauses even though its proposed retry flag is false.
   - A reset over seven days fails at once.
   - The fourth pause in one step fails.
   - A Go refusal's `resetsAt` is used when no `retry-after` is present, and a budget's `resetsAt` is not.
2. Implement `usageWindowWait` and the pause branch in `model-retry.ts`, and wire `pauseForUsage` through
   `session/runner/retry.ts` and `runner/llm.ts`. Add the flag to `flag.ts`.
3. Run the checks listed under CI impact.

### CI impact

- Changes touch `packages/core` and `packages/schema`. Run `bun run check` from the repository root and the core tests
  from `packages/core`.
- No GUI package changes, so `bun run lint:changed` is not required.
- The repository's GitHub workflows need no change. No `.changeset` file is added, as AGENTS.md requires.
- Run `bun run generate` in `packages/protocol` and `packages/client`, as AGENTS.md requires after a public protocol
  change. The new flag key is in the generated OpenAPI document and clients, and the Rust client's API files are
  regenerated too.

### Open items for the reviewer

- The TUI footer shows the wait in seconds ("Retrying in 17999s"). A friendlier duration is a separate, UI-only change.
- Compaction does not pause. A limit hit during compaction still fails the step.
- OpenCode Console `resetsAt` is read with the same regex the TUI uses. A change of envelope shape would need a matching
  change here.
- Workspace and per-model budgets are not paused for, even when their refusal names a reset. Pausing for them would be
  a product decision of its own.
- OpenCode Console's `FreeLimitGoActiveError` is never paused for, even when it carries a reset or a long `retry-after`,
  because switching models fixes it, as upstream's `QuotaExceeded.isRetryable` already assumes. Covered by a test.
