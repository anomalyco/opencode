# Prompt-cache model

Prompt-cache stability is critical. A provider caches the prefix of each request, and any byte that changes inside
that prefix makes the next request pay for the whole prompt again. `prompt-cache.tear.ts` encodes the contract the
instruction system keeps with the cache, and it should rarely change. Loosening an invariant or adding an allowed
rebuild needs a deliberate decision and evidence that the change can't be avoided.

## What it drives

`harness.ts` runs the real session runner, instruction sources and instruction state over one database, with a fake
provider that records each request and compiles it to the body that would be sent. The test picks seeded sequences of:

- steps, including a turn whose tool call edits `AGENTS.md` between two model calls
- adding, removing, pinning, unpinning and redescribing Code Mode tools, top-level and namespaced
- attaching and detaching MCP servers, changing their instructions, and flapping a server between two steps
- `AGENTS.md` changes, agent switches (build, Plan, an agent with its own instructions), date rollover and hours passing
- turning Code Mode off and on, compaction, forks, reverts
- process restarts (state reloaded from the database) and plugin load-order changes

## Invariants

Checked on the provider request bytes after every step:

1. **prefix-stable**: each request resends the previous request's messages byte for byte and appends. Text appended to
   the last message already sent counts as appending, since providers cache a token prefix. A revert keeps the prefix
   up to the reverted prompt, and a fork's first request keeps its parent's up to the fork point.
2. **view-equals-truth**: the baseline in the request plus the update notices in it, folded in order, equal a fresh
   read of every instruction source. A difference the source would render as nothing doesn't count.
3. **no-op-silence**: a notice only names sources an action could have changed. A flap that ends before the next step
   and a plugin reorder send nothing.
4. No contradictions after a revert or fork: the fork and the reverted session are held to 2 and 3 like any other.
5. **restart-determinism**: after a restart, 1 and 3 hold as if nothing happened.

## Allowed rebuilds

Counted as `allowed-rebuild` events, never as failures:

- **compaction**: the history before it becomes a summary and the instruction baseline is rendered fresh.
- **tool definitions**: the set of directly callable tools changed (Code Mode turned off or on, or an agent's
  permissions changing direct tools while Code Mode is off). Tool definitions come before everything else in a
  request, and the system prompt names the direct tools, so this can't keep the cache. The conversation after the
  system prompt is still checked.

A deploy that changes how instructions render, and decoding a catalog stored in the legacy format, also rebuild the
baseline once. They aren't modeled here.

## Running

From `packages/core`:

```sh
bun run test:tear                       # the fixed-seed budget CI runs
bun run test:tear:long                  # ten minutes of fresh seeds
bunx tear test test/instructions/cache/prompt-cache.tear.ts --replay <token>
```
