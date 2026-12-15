import { describe, expect } from "bun:test"
import { Effect } from "effect"
import type { Job } from "@opencode/core/job"
import { SessionBackground } from "@opencode/core/session/background"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { it } from "./lib/effect"

const root = SessionSchema.ID.make("ses_root")
const child = SessionSchema.ID.make("ses_child")
const grandchild = SessionSchema.ID.make("ses_grandchild")
const other = SessionSchema.ID.make("ses_other")

const sessions = new Map<
  SessionSchema.ID,
  { readonly parentID?: SessionSchema.ID; readonly agent?: string; readonly title?: string }
>([
  [root, { agent: "build", title: "Root" }],
  [child, { parentID: root, agent: "explore", title: "Child work" }],
  [grandchild, { parentID: child }],
  [other, { agent: "build", title: "Unrelated" }],
])

const store: SessionBackground.Lookup = {
  get: (sessionID) => Effect.succeed(sessions.get(sessionID)),
}

const noJobs = { runningBackground: Effect.succeed([]) }

describe("SessionBackground.outstanding", () => {
  it.effect("includes active descendants with their agent and title", () =>
    Effect.gen(function* () {
      const items = yield* SessionBackground.outstanding(noJobs, store, root, new Set([root, child, grandchild, other]))

      expect(items).toEqual([
        { kind: "subagent", sessionID: root, childSessionID: child, agent: "explore", description: "Child work" },
        { kind: "subagent", sessionID: child, childSessionID: grandchild, agent: "subagent", description: "Subagent" },
      ])
    }),
  )

  it.effect("does not duplicate running background children or include itself and unrelated sessions", () =>
    Effect.gen(function* () {
      const items = yield* SessionBackground.outstanding(
        {
          runningBackground: Effect.succeed([
            {
              kind: "subagent" as const,
              parentSessionID: root,
              childSessionID: child,
              agent: "explore",
              description: "Already running",
            },
          ]),
        },
        store,
        root,
        new Set([root, child, other]),
      )

      expect(items).toEqual([
        {
          kind: "subagent",
          sessionID: root,
          childSessionID: child,
          agent: "explore",
          description: "Already running",
        },
      ])
      expect(yield* SessionBackground.outstanding(noJobs, store, root, new Set([root, other]))).toEqual([])
    }),
  )

  it.effect("skips persistent shells in outstanding", () =>
    Effect.gen(function* () {
      const persistent = {
        kind: "shell" as const,
        sessionID: child,
        shellID: "sh_persistent",
        command: "serve",
        persistent: true,
      }
      expect(
        yield* SessionBackground.outstanding({ runningBackground: Effect.succeed([persistent]) }, store, root),
      ).toEqual([])
      const mixed = yield* SessionBackground.outstanding(
        {
          runningBackground: Effect.succeed([
            persistent,
            { kind: "shell" as const, sessionID: child, shellID: "sh_owned", command: "bun test" },
          ]),
        },
        store,
        root,
      )
      expect(mixed).toEqual([{ kind: "shell", sessionID: child, shellID: "sh_owned", command: "bun test" }])
    }),
  )

  it.effect("skips cancelled descendants when job state is available", () =>
    Effect.gen(function* () {
      const jobs = {
        runningBackground: Effect.succeed([]),
        get: (sessionID: string) =>
          Effect.succeed(
            sessionID === child ? info(child, "cancelled") : info(grandchild, "running", SessionMessage.ID.create()),
          ),
      }

      expect(yield* SessionBackground.outstanding(jobs, store, root, new Set([child, grandchild]))).toEqual([
        { kind: "subagent", sessionID: child, childSessionID: grandchild, agent: "subagent", description: "Subagent" },
      ])
    }),
  )
})

const info = (id: SessionSchema.ID, status: Job.Status, notificationID?: SessionMessage.ID): Job.Info => ({
  id,
  type: "subagent",
  status,
  started_at: 0,
  ...(notificationID ? { notificationID } : {}),
})

describe("SessionBackground.blocking", () => {
  const shell = (sessionID: SessionSchema.ID, shellID: string, persistent = false): Job.Recovery => ({
    kind: "shell",
    sessionID,
    shellID,
    command: "bun test",
    ...(persistent ? { persistent: true } : {}),
  })
  const image = (sessionID: SessionSchema.ID, path: string): Job.Recovery => ({
    kind: "image",
    sessionID,
    path,
    model: "test/painter",
  })
  const jobsFor = (
    unacknowledgedBackground: ReadonlyArray<Job.Recovery>,
    statuses: ReadonlyArray<[SessionSchema.ID, Job.Status]> = [],
  ) => ({
    unacknowledgedBackground: Effect.succeed(unacknowledgedBackground),
    get: (id: string) =>
      Effect.succeed(
        statuses.find(([sessionID]) => sessionID === id)
          ? info(SessionSchema.ID.make(id), statuses.find(([sessionID]) => sessionID === id)![1])
          : undefined,
      ),
  })

  it.effect("orders unacknowledged jobs, pending inbox prompts, then active descendants and skips persistent shells", () =>
    Effect.gen(function* () {
      const items = yield* SessionBackground.blocking(
        jobsFor([shell(child, "sh_persistent", true), shell(grandchild, "sh_owned"), image(grandchild, "/tmp/out.png")]),
        store,
        root,
        new Set([grandchild, other]),
        () => Effect.succeed([{ sessionID: grandchild, type: "synthetic" as const, delivery: "steer" as const }]),
      )

      expect(items.map((item) => item.kind)).toEqual(["job", "job", "inbox", "active"])
      expect(items[0]).toEqual({ kind: "job", recovery: shell(grandchild, "sh_owned") })
      expect(items[1]).toEqual({ kind: "job", recovery: image(grandchild, "/tmp/out.png") })
      expect(items[2]).toEqual({
        kind: "inbox",
        sessionID: grandchild,
        itemType: "synthetic",
        delivery: "steer",
      })
      expect(items[3]).toEqual({ kind: "active", sessionID: grandchild })
    }),
  )

  it.effect("sees a settled-but-unacknowledged job (settle-to-inbox gap) and ignores persistent-only work", () =>
    Effect.gen(function* () {
      // A terminal job whose notification has not been consumed still blocks.
      const items = yield* SessionBackground.blocking(jobsFor([shell(grandchild, "sh_settled")]), store, root)
      expect(items).toEqual([{ kind: "job", recovery: shell(grandchild, "sh_settled") }])

      // Persistent shells at any nesting level never block.
      expect(
        yield* SessionBackground.blocking(
          jobsFor([shell(child, "sh_p", true), shell(grandchild, "sh_p2", true)]),
          store,
          root,
        ),
      ).toEqual([])
    }),
  )

  it.effect("does not block on unrelated work or the session itself and skips stopping/cancelled descendants", () =>
    Effect.gen(function* () {
      const unrelated = yield* SessionBackground.blocking(
        jobsFor([shell(other, "sh_other"), image(other, "/tmp/other.png")]),
        store,
        root,
        new Set([other]),
      )
      expect(unrelated).toEqual([])

      const items = yield* SessionBackground.blocking(
        jobsFor([shell(child, "sh_cancelled")]),
        store,
        root,
        new Set([root, child]),
      )
      // The unacknowledged job is still reported even if its tracked entry is cancelled (job order wins).
      expect(items[0]).toEqual({ kind: "job", recovery: shell(child, "sh_cancelled") })
      expect(items[1]).toEqual({ kind: "active", sessionID: child })

      const cancelled = yield* SessionBackground.blocking(
        jobsFor([], [[child, "cancelled"]]),
        store,
        root,
        new Set([child]),
      )
      expect(cancelled).toEqual([])
    }),
  )
})
