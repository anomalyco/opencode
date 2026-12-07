/**
 * The host for location-reload.model.ts: the real LocationServiceMap, Location
 * lifecycle and Permission of packages/core, one temporary directory and
 * database per trial.
 *
 * A trial boots its Location once (as a running step would), lets the model
 * borrow that graph, and drives permission checks through it. Every scope the
 * trial opens is closed in `close`, so one trial cannot leave a Location graph,
 * database or temp directory behind for the next.
 */
import fs from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { Cause, Context, Effect, Exit, Fiber, ManagedRuntime, Option, Scope } from "effect"
import { host } from "@anomaly/tear/mbt"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Watcher } from "@opencode/core/filesystem/watcher"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-services"
import { ModelsDev } from "@opencode/core/models-dev"
import { Permission } from "@opencode/core/permission"
import { Plugin } from "@opencode/core/plugin"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionTable } from "@opencode/core/session/sql"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { locationReload, type Action, type Obs, type Reply } from "./location-reload.model"

const SESSION = Session.ID.make("ses_tear_location_reload")

/** A running call's borrowed graph, held until it releases or the trial ends. */
type Borrow = { scope: Scope.Closeable; permission: Permission.Interface }

type Trial = {
  root: string
  runtime: ManagedRuntime.ManagedRuntime<LocationServiceMap.Service, never>
  ref: Location.Ref
  scope: Scope.Closeable
  borrow: Borrow | undefined
  asks: Map<string, Fiber.Fiber<void, unknown>>
  active: string | undefined
}

export const locationReloadHost = host(locationReload, {
  async open(req): Promise<Trial> {
    const dataDir = req.dataDir || os.tmpdir()
    await fs.mkdir(dataDir, { recursive: true })
    const root = await fs.mkdtemp(path.join(dataDir, "location-reload-"))
    const project = path.join(root, "project")
    await fs.mkdir(project, { recursive: true })
    // The agent rules: reading is allowed outright, probing asks the user.
    await fs.writeFile(
      path.join(project, "opencode.json"),
      JSON.stringify({
        permissions: [
          { action: "read", resource: "*", effect: "allow" },
          { action: "probe", resource: "*", effect: "ask" },
        ],
      }),
    )
    const dir = (name: string) => path.join(root, "global", name)
    const layer = AppNodeBuilder.build(LayerNode.group([Database.node, Bus.node, LocationServiceMap.node]), [
      Global.node.replace(
        Global.layerWith({
          home: dir("home"),
          data: dir("data"),
          cache: dir("cache"),
          config: dir("config"),
          state: dir("state"),
          tmp: dir("tmp"),
          bin: dir("cache/bin"),
          log: dir("data/log"),
          repos: dir("data/repos"),
        }),
      ),
      ModelsDev.node.replace(ModelsDev.configured({ fetch: false })),
      Watcher.node.replace(Watcher.configured({ enabled: false })),
    ])
    const runtime = ManagedRuntime.make(layer)
    const ref = Location.Ref.make({ directory: AbsolutePath.make(project) })
    const scope = await runtime.runPromise(Scope.make())
    // Boot the Location once and give the session a row, as a running call expects.
    await runtime.runPromise(
      Effect.gen(function* () {
        const locations = yield* LocationServiceMap.Service
        const context = yield* locations.contextEffect(ref).pipe(Effect.scoped)
        yield* Effect.gen(function* () {
          yield* (yield* Plugin.Service).awaitActivation
          const location = yield* Location.Service
          const database = yield* Database.Service
          yield* database.db
            .insert(SessionTable)
            .values({
              id: SESSION,
              project_id: location.project.id,
              slug: "location-reload",
              directory: project,
              title: "location reload",
              version: "test",
              agent: Agent.ID.make("build"),
            })
            .run()
            .pipe(Effect.orDie)
        }).pipe(Effect.provideContext(context))
      }),
    )
    return { root, runtime, ref, scope, borrow: undefined, asks: new Map(), active: undefined }
  },

  async act(app, action: Action): Promise<Obs> {
    switch (action.op) {
      case "borrow": {
        if (app.borrow) return { ok: false, borrows: 1, detail: "already borrowed" }
        const scope = await app.runtime.runPromise(Scope.make())
        const permission = await app.runtime.runPromise(
          Effect.gen(function* () {
            const locations = yield* LocationServiceMap.Service
            const context = yield* locations.contextEffect(app.ref).pipe(Scope.provide(scope))
            yield* Context.get(context, Plugin.Service).awaitActivation
            return Context.get(context, Permission.Service)
          }),
        )
        app.borrow = { scope, permission }
        return { ok: true, borrows: 1 }
      }
      case "release": {
        if (!app.borrow) return { ok: false, borrows: 0, detail: "nothing borrowed" }
        await app.runtime.runPromise(Scope.close(app.borrow.scope, Exit.void))
        app.borrow = undefined
        return { ok: true, borrows: 0 }
      }
      case "checkBorrowed": {
        if (!app.borrow) return { ok: false, detail: "nothing borrowed" }
        return check(app, app.borrow.permission)
      }
      case "checkCurrent":
        return withCurrent(app, checkExit).then(checkObs)
      case "askBorrowed": {
        if (!app.borrow) return { ok: false, status: "not-registered", detail: "nothing borrowed" }
        return ask(app, app.borrow.permission, action.id)
      }
      case "askCurrent":
        return withCurrent(app, (permission) => askEffect(app, permission, action.id)).then((registered) =>
          askObs(app, registered, action.id),
        )
      case "reply":
        return reply(app, action.reply)
      case "reload": {
        const fiber = app.active ? app.asks.get(app.active) : undefined
        const exit = await app.runtime.runPromise(
          Effect.exit(
            Effect.gen(function* () {
              yield* (yield* LocationServiceMap.Service).reload
            }),
          ),
        )
        if (Exit.isFailure(exit)) return { ok: false, detail: describe(exit) }
        if (!fiber) return { ok: true, ask: "none" }
        // A pending check must not have settled because of the reload. Give its waiter one
        // scheduling window to show it (the pre-fix close fails it synchronously); a check that
        // is still pending afterwards stayed pending, as it must.
        await app.runtime.runPromise(Effect.sleep("10 millis"))
        const settled = fiber.pollUnsafe()
        return { ok: true, ask: settled === undefined ? "pending" : outcomeOf(settled) }
      }
      case "invalidate": {
        const exit = await app.runtime.runPromise(
          Effect.exit(
            Effect.gen(function* () {
              yield* (yield* LocationServiceMap.Service).invalidate(app.ref)
            }),
          ),
        )
        return Exit.isSuccess(exit) ? { ok: true } : { ok: false, detail: describe(exit) }
      }
    }
  },

  async close(app) {
    // Interrupt pending asks first, then let go of the borrowed graph, so neither
    // outlives the trial while the runtime tears the rest down.
    await app.runtime.runPromise(Scope.close(app.scope, Exit.void))
    if (app.borrow) {
      await app.runtime.runPromise(Scope.close(app.borrow.scope, Exit.void))
      app.borrow = undefined
    }
    app.asks.clear()
    await app.runtime.dispose()
    await fs.rm(app.root, { recursive: true, force: true })
  },
})

/** An allowed read, and an ask-guarded probe, on the session the Location holds. */
const allowedInput = () => ({ sessionID: SESSION, action: "read", resources: ["README.md"] })
const askedInput = (id: string) => ({
  id: Permission.ID.make(id),
  sessionID: SESSION,
  action: "probe",
  resources: ["README.md"],
})

const checkEffect = (permission: Permission.Interface) => permission.assert(allowedInput())
const checkExit = (permission: Permission.Interface) => Effect.exit(checkEffect(permission))
const checkObs = (exit: Exit.Exit<unknown, unknown>): Obs =>
  Exit.isSuccess(exit) ? { ok: true } : { ok: false, detail: describe(exit) }

/**
 * Runs `use` on the current (rebuilt) Location's Permission, borrowing it for the call only.
 * Plugins are activated first, as they are before the rebuilt Location serves a request; without
 * that its agents have not taken the configured rules yet.
 */
const withCurrent = <A>(
  app: Trial,
  use: (permission: Permission.Interface) => Effect.Effect<A, unknown, LocationServiceMap.Service>,
) =>
  app.runtime.runPromise(
    Effect.gen(function* () {
      const locations = yield* LocationServiceMap.Service
      return yield* Effect.scoped(
        Effect.gen(function* () {
          const context = yield* locations.contextEffect(app.ref)
          yield* Context.get(context, Plugin.Service).awaitActivation
          return yield* use(Context.get(context, Permission.Service))
        }),
      )
    }),
  )

const check = (app: Trial, permission: Permission.Interface): Promise<Obs> =>
  app.runtime.runPromise(checkExit(permission)).then(checkObs)

/**
 * Starts the ask and waits until its request is pending. A check on a shut-down graph forwards to
 * the Location that replaced it, so a request there counts too. A check that settled without ever
 * registering stopped the wait.
 */
const askEffect = (app: Trial, permission: Permission.Interface, id: string) =>
  Effect.gen(function* () {
    const requestID = Permission.ID.make(id)
    const fiber = yield* permission.assert(askedInput(id)).pipe(Effect.forkIn(app.scope))
    app.asks.set(id, fiber)
    app.active = id
    const locations = yield* LocationServiceMap.Service
    for (let attempt = 0; attempt < 5000; attempt++) {
      if (yield* permission.get(requestID)) return true
      // A forwarding check registers on the Location that replaced the borrowed one, which may
      // not be cached yet the first time around: look it up again on every attempt.
      const current = Option.map(yield* locations.contextEffectOption(app.ref).pipe(Effect.scoped), (context) =>
        Context.get(context, Permission.Service),
      )
      if (Option.isSome(current) && current.value !== permission && (yield* current.value.get(requestID))) return true
      if (fiber.pollUnsafe() !== undefined) return false
      yield* Effect.sleep("1 millis")
    }
    return false
  })

const ask = (app: Trial, permission: Permission.Interface, id: string): Promise<Obs> =>
  app.runtime.runPromise(askEffect(app, permission, id)).then((registered) => askObs(app, registered, id))

const askObs = (app: Trial, registered: boolean, id: string): Obs =>
  registered
    ? { ok: true, id, status: "pending" }
    : { ok: false, id, status: "not-registered", detail: settledDetail(app, id) }

/** Why an ask that never showed up ended, for the failure message. */
const settledDetail = (app: Trial, id: string) => {
  const fiber = app.asks.get(id)
  const exit = fiber?.pollUnsafe()
  return exit === undefined ? "still pending" : describe(exit)
}

/**
 * The user's reply, on the current Location. A reload that moved a pending ask re-asks it there,
 * so wait for that registration while the check is still pending. A check that already settled
 * (the defect) is reported as it is instead of waiting.
 */
const reply = async (app: Trial, answer: Reply): Promise<Obs> => {
  const id = app.active
  const fiber = id ? app.asks.get(id) : undefined
  if (!id || !fiber) return { ok: false, replied: "no-ask", outcome: "pending" }
  const requestID = Permission.ID.make(id)
  const settled = await withCurrent(app, (permission) =>
    Effect.gen(function* () {
      for (let attempt = 0; attempt < 500; attempt++) {
        const done = yield* Effect.sync(() => fiber.pollUnsafe())
        const replied = yield* permission.reply({ requestID, reply: answer }).pipe(
          Effect.as("ok" as const),
          Effect.catchTag("Permission.NotFoundError", () => Effect.succeed("not-found" as const)),
        )
        if (done !== undefined) return { replied, exit: done }
        if (replied === "ok") {
          const exit = yield* Fiber.await(fiber).pipe(Effect.timeoutOption("5 seconds"))
          return { replied, exit: Option.getOrUndefined(exit) }
        }
        yield* Effect.sleep("5 millis")
      }
      return { replied: "not-found" as const, exit: undefined }
    }),
  )
  return {
    ok: settled.replied === "ok",
    replied: settled.replied,
    outcome: settled.exit === undefined ? "pending" : outcomeOf(settled.exit),
  }
}

const outcomeOf = (exit: Exit.Exit<void, unknown>): NonNullable<Obs["outcome"]> => {
  if (Exit.isSuccess(exit)) return "ok"
  const die = exit.cause.reasons.find(Cause.isDieReason)?.defect
  if (die instanceof Permission.DeclinedError) return "declined"
  return "failed"
}

/** A short, stable label for a failed or defective run. */
const describe = (exit: Exit.Exit<unknown, unknown>) => {
  if (Exit.isSuccess(exit)) return "ok"
  const die = exit.cause.reasons.find(Cause.isDieReason)?.defect
  if (die instanceof Error) return die.name
  const failure = exit.cause.reasons.find(Cause.isFailReason)?.error
  if (failure && typeof failure === "object" && "_tag" in failure) return String(failure._tag)
  return die === undefined ? "failed" : String(die)
}
