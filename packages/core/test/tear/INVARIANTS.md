# Location reload and permission checks: model invariants

`location-reload.model.ts` drives the real `LocationServiceMap`, Location lifecycle and
`Permission` of `packages/core` (`location-reload.host.ts`). One trial owns one temporary
directory, one database and one `ManagedRuntime`; `close` interrupts its asks, releases its
borrowed graph and disposes the runtime, so trials cannot leak Locations into each other.

A trial borrows a Location graph the way a running step does (`LocationServiceMap.contextEffect`
held in a scope), makes permission checks on it, and can reload or invalidate the Location
between those checks. The model does not need to know when a real world would reload; it only
requires that the reload never changes the answer to a check it does not affect.

Run from the repository root:

```sh
bunx tear test packages/core/test/tear/location-reload.model.ts --runs 12 --max-steps 12
```

Keep batches small (a handful of trials) and run them on a large machine. A trial boots a full
Location graph (plugins, providers, database) and a reload boots another; two trials at a time is
plenty. Each trial takes about a second once the host is warm.

## Invariants

### `reload-keeps-calls` (the named invariant)

**Meaning:** a Location reload never fails an in-flight permission check it does not affect. A
check the rules allow still succeeds when it is made on the graph a running call borrowed before
the reload. The reload has no opinion about that check, so it must not turn the check into a
decline.

**Planted bug:** the pre-fix `Permission.close` sets `closed = true` and every later `assert`
dies with `Permission.DeclinedError` before evaluating any rule. The model's borrowed
`checkBorrowed` after `reload` observes exactly that.

Shortest counterexample with the pre-fix file:

```
1. borrow
2. reload
3. checkBorrowed   -> Permission.DeclinedError
```

### `reload-keeps-pending-ask`

**Meaning:** a pending ask is not settled by the reload. Its waiter is still pending after the
reload, and only the user's reply can settle it. With the fix the ask is re-raised on the rebuilt
Location; the model checks the waiter, not where the prompt is rendered, so it holds either way.

**Planted bug:** the pre-fix `Permission.close` fails every pending deferred with
`DeclinedError` (and publishes `permission.replied` reject as if the user had said No), so the
ask ends at the reload without a reply.

Shortest counterexample with the pre-fix file:

```
1. borrow
2. askCurrent per_1   -> pending
3. reload             -> the ask is already declined
```

### `reply-reaches-pending-ask`

**Meaning:** after any number of reloads, a user reply made on the current Location finds the
ask and settles it. The reply must not come back not-found because the reload dropped the ask.

**Planted bug:** pre-fix, `reply` on the rebuilt Location returns `Permission.NotFoundError`
because the pre-reload ask was already failed and never moved.

### `reply-settles-ask`

**Meaning:** the waiting check ends with the reply the user gave: allow (`once`) succeeds, reject
declines. A reload in between does not change what the reply settles.

**Planted bug:** pre-fix, the waiter ends as `DeclinedError` after a reload, regardless of the
reply, including a reply of `once`.

### `no-phantom-decline` (optional)

**Meaning:** no check ends in `Permission.DeclinedError` unless a reply rejected it. This is the
user-visible failure from the incident: an allowed check, or an unanswered ask, reported as if
the user had said No.

**Planted bug:** the same `Permission.close` decline. It is checked after `reply-reaches-pending-ask`,
so a reload-dropped ask usually reports the more precise identity first; it still catches a decline
that a successful reply did not cause.

### Sanity invariants

These catch host/model wiring mistakes rather than the permission bug:

- `ask-stays-pending`: a started ask registers as pending and does not settle before a reply.
- `current-check-succeeds`: an allowed check on the current Location succeeds.
- `borrow-held`, `borrow-released`: the borrowed graph is held exactly while the model holds it.
- `reload-succeeds`, `invalidate-succeeds`: the lifecycle action itself works.

## Planted-bug run

```sh
cd <clone on a large machine>
git show origin/dev:packages/core/src/permission.ts > packages/core/src/permission.ts
bunx tear test packages/core/test/tear/location-reload.model.ts --runs 12 --max-steps 12 --keep-going
git checkout -- packages/core/src/permission.ts
```

The pre-fix file is only a test input: no switch in the model or host reads it, and the fixed
tree is restored before committing. Never loosen an assertion to make the pre-fix run pass.
