import { describe, expect, test } from "bun:test"
import { DateTime, Effect, Schema } from "effect"
import { TestClock } from "effect/testing"
import { SessionMessage } from "@opencode/schema/session-message"
import { SessionID } from "@opencode/schema/session-id"
import { HomeMemoryPlugin } from "@opencode/core/plugin/home-memory"
import { Permission } from "@opencode/core/permission"
import { SkillMiningPlugin } from "@opencode/core/plugin/skill-mining"
import { it } from "../lib/effect"

const decode = Schema.decodeUnknownSync(Schema.Array(SessionMessage.Info))

/** One session that prompts, then builds, tests and deploys through the shell tool. */
const deploySession = (n: number) =>
  decode([
    { id: `msg_u${n}`, type: "user", text: "deploy", time: { created: 1 } },
    {
      id: `msg_a${n}`,
      type: "assistant",
      agent: "build",
      model: { id: "m", providerID: "p" },
      time: { created: 1 },
      content: ["make build", "make test", "./scripts/deploy.sh --prod"].map((command, index) => ({
        type: "tool",
        id: `call_${n}_${index}`,
        name: "shell",
        time: { created: 1 },
        state: { status: "completed", input: { command }, content: [{ type: "text", text: "ok" }] },
      })),
    },
  ])

describe("SkillMiningPlugin.runMining", () => {
  it.effect("stores recurring workflows no skill covers, at most once a day", () =>
    Effect.gen(function* () {
      const store = new Map<string, unknown>()
      const ids = [1, 2, 3, 4].map((n) => SessionID.make(`ses_${n}`))
      const maintenance = SessionID.make("ses_maintenance")
      const read: string[] = []
      const deps = {
        directory: "/project",
        storage: {
          get: (key: string) => Effect.sync(() => store.get(key) as never),
          set: (key: string, value: unknown) => Effect.sync(() => void store.set(key, value)),
        },
        session: {
          list: () =>
            Effect.succeed({
              data: [
                ...ids.map((id) => ({ id, time: { created: DateTime.makeUnsafe(1), updated: DateTime.makeUnsafe(1) } })),
                {
                  id: maintenance,
                  metadata: { [HomeMemoryPlugin.MAINTENANCE_METADATA_KEY]: true },
                  time: { created: DateTime.makeUnsafe(1) },
                },
              ],
            }),
          context: ({ sessionID }: { readonly sessionID: SessionID }) =>
            Effect.sync(() => {
              read.push(sessionID)
              return deploySession(ids.indexOf(sessionID))
            }),
        },
        skill: { list: () => Effect.succeed({ data: [] as { content: string }[] }) },
      } as unknown as SkillMiningPlugin.MiningDeps

      const first = yield* SkillMiningPlugin.runMining(deps)
      const stored = store.get(SkillMiningPlugin.key("/project")) as SkillMiningPlugin.Result
      expect(stored).toEqual(first)
      expect(read).not.toContain(maintenance)
      expect(stored.sessions).toBe(4)
      expect(stored.candidates).toHaveLength(1)
      expect(stored.candidates[0]).toMatchObject({
        actions: ["$ make build", "$ make test", "$ deploy.sh"],
        sessions: 4,
      })

      // Within a day the stored result is returned without reading sessions, unless a refresh is forced.
      expect(yield* SkillMiningPlugin.runMining(deps)).toEqual(first)
      expect(read).toHaveLength(4)
      yield* SkillMiningPlugin.runMining({ ...deps, force: true })
      expect(read).toHaveLength(8)

      // A day later, a skill that describes the workflow removes the candidate and is measured instead. It appeared
      // after every session read, so all runs count as before it, too few to judge it with.
      yield* TestClock.adjust("25 hours")
      const covered = {
        ...deps,
        skill: {
          list: () =>
            Effect.succeed({
              data: [
                {
                  id: "deploy",
                  name: "deploy",
                  content: "Run `make build`, then `make test`, then `./scripts/deploy.sh --prod`.",
                },
              ],
            }),
        },
      } as unknown as SkillMiningPlugin.MiningDeps
      const later = yield* SkillMiningPlugin.runMining(covered)
      expect(later.candidates).toEqual([])
      expect(later.health).toEqual([
        expect.objectContaining({ skill: "deploy", verdict: "insufficient", notLoaded: 0 }),
      ])
      expect(later.health[0].without.runs).toBe(4)
      expect(read).toHaveLength(12)
      // The skill appeared after the first run, so it is dated; one present from the start would be marked -1.
      expect(store.get(SkillMiningPlugin.seenKey("/project"))).toEqual({ deploy: 25 * 60 * 60 * 1000 })
    }),
  )
})

const candidate: SkillMiningPlugin.Candidate = {
  actions: ["$ make build", "$ make test", "$ deploy.sh"],
  sessions: 5,
  troubleRate: 0.4,
  variants: [{ steps: ["$ make build", "read", "$ make test", "$ deploy.sh"], sessions: 3 }],
  examples: { "$ deploy.sh": ["scripts<path> --prod"] },
  samples: {
    "$ make build": ["cd app && make build"],
    "$ make test": ["make test"],
    "$ deploy.sh": ["make build && ./scripts/deploy.sh --prod"],
  },
  sessionIDs: ["ses_1", "ses_2"],
}

describe("SkillMiningPlugin.checkPermissions", () => {
  it.effect("asks the session's rules about each action's own command, without prompting", () =>
    Effect.gen(function* () {
      const requests: string[][] = []
      // Rules: deploying is denied, building runs unattended, anything else needs approval.
      const permission = {
        assertNotDenied: (input: { readonly resources: ReadonlyArray<string> }) =>
          Effect.suspend(() => {
            requests.push([...input.resources])
            if (!input.resources.some((resource) => resource.includes("deploy.sh"))) return Effect.void
            return Effect.fail(
              new Permission.BlockedError({ rules: [], permission: "shell", resources: [...input.resources] }),
            )
          }),
        allows: (input: { readonly resources: ReadonlyArray<string> }) =>
          Effect.succeed(input.resources.every((resource) => resource.startsWith("make build"))),
      } as unknown as Pick<Permission.Interface, "allows" | "assertNotDenied">

      const checked = yield* SkillMiningPlugin.checkPermissions(permission, candidate, {
        sessionID: SessionID.make("ses_check"),
        directory: "/project",
      })
      expect(checked.permissions).toEqual({ "$ make build": "allow", "$ make test": "ask", "$ deploy.sh": "deny" })
      // Only the action's own command is checked, not the `cd` or `make build` it was chained with.
      expect(requests).toContainEqual(["./scripts/deploy.sh --prod"])
      expect(requests).toContainEqual(["make build"])
    }),
  )
})

describe("SkillMiningPlugin.instructions", () => {
  const checked: SkillMiningPlugin.CheckedCandidate = {
    ...candidate,
    permissions: { "$ make build": "allow", "$ make test": "ask", "$ deploy.sh": "deny" },
  }

  test("hands the agent each workflow with its evidence and asks before writing", () => {
    const text = SkillMiningPlugin.instructions([checked], [], 20)
    expect(text).toContain("1. $ make build + $ make test + $ deploy.sh")
    expect(text).toContain("Seen in 5 of the last 20 sessions; 40% of runs had a failed or refused step.")
    expect(text).toContain("Most common order: $ make build → read → $ make test → $ deploy.sh")
    expect(text).toContain("$ deploy.sh: scripts<path> --prod")
    expect(text).toContain("Sessions: ses_1, ses_2")
    expect(text).toContain("do not write or change any file before the user picks")
    expect(text).toContain(".opencode/skills/<name>/SKILL.md")
  })

  test("flags denied and approval-gated actions and forbids denied ones in the skill", () => {
    const text = SkillMiningPlugin.instructions([checked], [], 20)
    expect(text).toContain("Permission for $ deploy.sh: DENIED by this project's rules")
    expect(text).toContain("Permission for $ make test: needs approval each time")
    expect(text).not.toContain("Permission for $ make build")
    expect(text).toContain("Never put a DENIED command in a skill")
  })

  test("reports measured skills and asks to fix unused and worse ones", () => {
    const summary = (runs: number, span: number, trouble: number) => ({ runs, span, discovery: 5, trouble })
    const text = SkillMiningPlugin.instructions(
      [],
      [
        { skill: "ios-check", workflow: ["$ xcb.sh"], verdict: "helps", loaded: summary(16, 10, 0.3), without: summary(18, 26, 0.6), notLoaded: 6 },
        { skill: "release", workflow: ["$ fastlane beta"], verdict: "unused", loaded: summary(1, 9, 0), without: summary(9, 12, 0), notLoaded: 7 },
        { skill: "backend-test", workflow: ["$ vitest"], verdict: "worse", loaded: summary(9, 23, 0.7), without: summary(12, 12, 0.2), notLoaded: 2 },
      ],
      40,
    )
    expect(text).not.toContain("New skill candidates")
    expect(text).toContain("- ios-check ($ xcb.sh): helps: with it a run takes 10 steps (median, 16 runs)")
    expect(text).toContain("- release ($ fastlane beta): UNUSED. Since it was added the agent ran this workflow 7 times")
    expect(text).toContain("offer to rewrite the description")
    expect(text).toContain("- backend-test ($ vitest): WORSE WITH THE SKILL")
  })
})
