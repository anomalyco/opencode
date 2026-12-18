# OpenCode Core Tear Models

Composable model-based tests (`@anomaly/tear`) for the seven root core systems of `@opencode/core`. Each model drives the **real** Effect services over a private, per-trial SQLite database (with only external boundaries such as network and LLMs stubbed), checks open-world-safe invariants after every step, and shrinks failures to deterministic `tpbt1_` replay tokens.

## Two implementations per system

Every system directory contains:

- `app.ts` — structural `<System>App` interface (extending its dependency `*App` interfaces) and a `open<System>App()` harness over `openPersistentDatabase()` with coordinated `restart()`.
- `simple.ts` / `simple.tear.ts` — high-level contract (`tier: "simple"`): small action set and core invariants.
- `detailed.ts` / `detailed.tear.ts` — thorough contract (`tier: "detailed"`): edge cases, error paths, concurrency races (`concurrency: 2`), and simulated restart recovery (`restartWeight: 2`).

**Composition rule:** Whenever a model (simple _or_ detailed) depends on another system, it extends that dependency's **`simple`** slice—never its `detailed` slice. `compose.ts` enforces `tier: "simple"` on `deps` both in TypeScript and at runtime, computes the deduplicated topological closure (so diamond dependencies are mounted and checked once), and coordinates simulated process restarts across every active slice via `onRestart`.

## Dependency DAG

```text
event-bus
├── plugin-config
└── interactions
    └── location-lifecycle
        └── session-history
            └── session-execution
                └── jobs-subagents
```

_(Transitive dependencies are deduplicated automatically by `resolveSlices` in `compose.ts`.)_

| System               | ID prefix / namespace            | Direct `deps` (all `simple`)                                         | What it covers                                                                                                                                                                                                                              |
| -------------------- | -------------------------------- | -------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `event-bus`          | `eb-`                            | _(none)_                                                             | Durable/ephemeral `Bus` events, sequence monotonicity, atomic `commit` rollback, replay, `SpaceRows` revisions/tombstones/purge, `BlobStore`                                                                                                |
| `plugin-config`      | `pc-`                            | `event-bus`                                                          | Replayable scoped `State` transforms, `PluginHooks`, async `Plugin`/`PluginSupervisor` activation & failure isolation, `Config` patches/reloads, `Flag` overrides                                                                           |
| `interactions`       | `int_` / `per_int_` / `frm_int_` | `event-bus`                                                          | `Permission` (including saved `always` rules across restart), `Form`, `Rpc`, `InteractionSettlement`, close/cancel/reply races                                                                                                              |
| `location-lifecycle` | `loc-`                           | `event-bus`, `interactions`                                          | `LocationServiceMap` caching/canonicalization, `LocationLifecycle` invalidation & shutdown, concurrent in-flight boots/failures, `retain` ref-counting, `LocationActivity`                                                                  |
| `session-history`    | `ses_sh_`                        | `event-bus`, `interactions`, `location-lifecycle`                    | Session CRUD/adoption, projection integrity, `revert` (stage/clear/commit), `fork`, `move` (with interaction settlement), `remove` cascade, `compaction`                                                                                    |
| `session-execution`  | `ses_se_`                        | `event-bus`, `interactions`, `location-lifecycle`, `session-history` | `SessionInbox` admission/idempotency/conflicts, steer vs. FIFO queue ordering, cancel/mode toggle, multi-step tools + mid-run steer, LLM retries/errors, `SessionRunCoordinator` coalescing, shutdown claim preservation & `SessionRestart` |
| `jobs-subagents`     | `job_js_` / `ses_js_`            | `event-bus`, `session-history`, `session-execution`                  | `Job` lifecycle/immutability/progress/cancel races, `SubagentJob` / `SubagentCompletion` / `SubagentReport` delivery & held-report recheck, 3-level `SessionStopTree`, `JobRecovery` / `SessionRestart`                                     |

## Running the models

Run from `packages/core` using the workspace `tear` binary (`@anomaly/tear`):

```sh
# Single model
../../node_modules/.bin/tear test models/event-bus/simple.tear.ts --runs 25 --seed 1
../../node_modules/.bin/tear test models/session-execution/detailed.tear.ts --runs 25 --seed 1

# Replay a failure deterministically
../../node_modules/.bin/tear test models/<system>/detailed.tear.ts --test <id> --replay <tpbt1_TOKEN> --twice
```

## Notes for adding or editing slices

- Keep invariants **open-world safe**: higher-level slices share the same `Database`, `Bus`, and `LocationServiceMap`, so assert facts about your own namespaced IDs plus global structural invariants rather than closed-world table row counts.
- Keep state, replies, and snapshots deterministic and JSON-serializable (no wall-clock timestamps or random IDs).
- Pass a **string** as the 3rd argument to `assert(cond, name, message)` in `@anomaly/tear/mbt` `0.3.1`.
- Prompt-cache byte stability is already covered separately by `packages/core/test/instructions/cache/prompt-cache.tear.ts`.
