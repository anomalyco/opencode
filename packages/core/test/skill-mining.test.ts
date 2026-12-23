import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { SessionMessage } from "@opencode/schema/session-message"
import { SkillMining } from "@opencode/core/skill/mining"

const tokens = (command: string) =>
  SkillMining.shellSteps(command, { error: false, denied: false }).map((step) => step.token)

const step = (token: string, outcome: Partial<SkillMining.Step> = {}): SkillMining.Step => ({
  token,
  example: token,
  error: false,
  denied: false,
  ...outcome,
})

const trace = (session: string, ...steps: string[]): SkillMining.Trace => ({ session, steps: steps.map((t) => step(t)) })

describe("SkillMining.shellSteps", () => {
  test("drops navigation and plumbing and keeps the action", () => {
    expect(tokens("cd /repo && export PATH=/opt/bin:$PATH; npm run build 2>&1 | tail -20")).toEqual(["$ npm run build"])
  })

  test("keeps the subcommand that names the action", () => {
    expect(tokens("git -C /repo commit -m 'fix: thing' && git push origin dev")).toEqual(["$ git commit", "$ git push"])
    expect(tokens("xcodebuild -scheme App -destination 'id=1' test")).toEqual(["$ xcodebuild test"])
    expect(tokens('xcrun simctl delete "$UDID"')).toEqual(["$ xcrun simctl delete"])
    expect(tokens("python3 manage.py migrate --noinput")).toEqual(["$ python manage.py migrate"])
    expect(tokens("docker info 2>&1 | head")).toEqual(["$ docker info"])
  })

  test("unwraps wrappers and environment assignments", () => {
    expect(tokens("CI=1 npx vitest run")).toEqual(["$ vitest"])
    expect(tokens("timeout 60 bun test")).toEqual(["$ bun test"])
  })

  test("ignores heredoc bodies", () => {
    expect(tokens("cat > f.txt <<'EOF'\ngit push --force\nEOF\nmake build")).toEqual(["$ make build"])
  })

  test("blames a failing call on its last command", () => {
    const steps = SkillMining.shellSteps("npm run typecheck && npm test", { error: true, denied: false })
    expect(steps.map((s) => s.error)).toEqual([false, true])
  })

  test("abstracts paths and numbers in the evidence", () => {
    const [only] = SkillMining.shellSteps("tools/xcb.sh test -derivedDataPath /tmp/dd-12", { error: false, denied: false })
    expect(only.example).toBe("tools<path> test -derivedDataPath <path>")
  })
})

describe("SkillMining.mine", () => {
  test("groups the variants of one workflow and counts their sessions together", () => {
    const patterns = SkillMining.mine(
      [
        trace("a", "edit", "$ npm run typecheck", "$ vitest", "$ git commit"),
        trace("b", "edit", "$ npm run typecheck", "$ vitest", "$ git commit"),
        trace("c", "$ npm run typecheck", "read", "$ vitest", "$ git commit"),
        trace("d", "$ npm run typecheck", "read", "$ vitest", "$ git commit"),
        trace("e", "read", "edit", "read"),
      ],
      { minSessions: 3 },
    )
    expect(patterns).toHaveLength(1)
    expect(patterns[0].actions).toEqual(["$ npm run typecheck", "$ vitest", "$ git commit"])
    expect(patterns[0].sessions).toBe(4)
    expect(patterns[0].variants.length).toBeGreaterThan(1)
  })

  test("ignores sequences of file tools and inspection commands", () => {
    const churn = ["read", "edit", "$ git status", "$ git diff", "read"]
    const patterns = SkillMining.mine(
      ["a", "b", "c", "d"].map((id) => trace(id, ...churn)),
      { minSessions: 3 },
    )
    expect(patterns).toEqual([])
  })

  test("needs the workflow in enough sessions", () => {
    const steps = ["$ make build", "$ make test", "$ make deploy"]
    expect(SkillMining.mine([trace("a", ...steps), trace("b", ...steps)], { minSessions: 3 })).toEqual([])
  })

  test("keeps the whole command lines each action ran in", () => {
    const run = (session: string): SkillMining.Trace => ({
      session,
      steps: SkillMining.shellSteps("cd app && make build && make test && ./deploy.sh --prod", {
        error: false,
        denied: false,
      }),
    })
    const [pattern] = SkillMining.mine(["a", "b", "c"].map(run), { minSessions: 3 })
    expect(pattern.samples["$ deploy.sh"]).toEqual(["cd app && make build && make test && ./deploy.sh --prod"])
  })

  test("counts failed and refused runs as trouble", () => {
    const run = (session: string, denied: boolean): SkillMining.Trace => ({
      session,
      steps: [step("$ make build"), step("$ make test"), step("$ make deploy", { denied })],
    })
    const [pattern] = SkillMining.mine([run("a", true), run("b", false), run("c", false), run("d", true)], {
      minSessions: 3,
    })
    expect(pattern.troubleRate).toBe(0.5)
  })
})

describe("SkillMining.uncovered", () => {
  const pattern = SkillMining.mine(
    ["a", "b", "c"].map((id) => trace(id, "$ xcb.sh", "$ xcrun simctl shutdown", "$ xcrun simctl delete")),
    { minSessions: 3 },
  )

  test("drops a workflow an existing skill describes", () => {
    const skill = [
      "1. Build with `tools/xcb.sh build -scheme App`.",
      "2. Clean up:",
      "```sh",
      "xcrun simctl shutdown $UDID; xcrun simctl delete $UDID",
      "```",
    ].join("\n")
    expect(pattern).toHaveLength(1)
    expect(SkillMining.uncovered(pattern, [{ content: skill }])).toEqual([])
  })

  test("does not count commands a skill forbids", () => {
    const skill = "Never run `tools/xcb.sh` or `xcrun simctl shutdown` or `xcrun simctl delete` here."
    expect(SkillMining.uncovered(pattern, [{ content: skill }])).toHaveLength(1)
  })
})

describe("SkillMining.fromMessages", () => {
  const decode = Schema.decodeUnknownSync(Schema.Array(SessionMessage.Info))
  const time = { created: 1_700_000_000_000 }

  test("reads prompts, tool calls, user shell commands and skill loads", () => {
    const messages = decode([
      { id: "msg_1", type: "user", text: "ship it", time },
      { id: "msg_2", type: "skill", skill: "deploy", name: "deploy", text: "...", time },
      {
        id: "msg_3",
        type: "assistant",
        agent: "build",
        model: { id: "m", providerID: "p" },
        time,
        content: [
          {
            type: "tool",
            id: "call_1",
            name: "shell",
            time,
            state: {
              status: "completed",
              input: { command: "cd /repo && npm run build" },
              content: [{ type: "text", text: "ok" }],
            },
          },
          {
            type: "tool",
            id: "call_2",
            name: "shell",
            time,
            state: {
              status: "error",
              input: { command: "rm -rf dist && npm publish" },
              error: { type: "permission", message: "Permission to run this command was denied" },
            },
          },
          {
            type: "tool",
            id: "call_3",
            name: "read",
            time,
            state: { status: "completed", input: { path: "a.ts" }, content: [{ type: "text", text: "x" }] },
          },
        ],
      },
      { id: "msg_4", type: "shell", shellID: "sh_1", command: "make test", status: "exited", exit: 2, time },
    ])
    expect(SkillMining.fromMessages(messages)).toEqual([
      { token: SkillMining.PROMPT, example: "", error: false, denied: false },
      { token: "skill", example: "skill deploy", error: false, denied: false, skill: "deploy" },
      {
        token: "$ npm run build",
        example: "npm run build",
        error: false,
        denied: false,
        command: "cd /repo && npm run build",
      },
      {
        token: "$ npm publish",
        example: "npm publish",
        error: false,
        denied: true,
        command: "rm -rf dist && npm publish",
      },
      { token: "read", example: "read", error: false, denied: false },
      { token: "$ make test", example: "make test", error: true, denied: false, command: "make test" },
    ])
  })
})

describe("SkillMining.verify", () => {
  const skill = { name: "ship", content: "Run `make build`, then `make test`, then `./deploy.sh`." }
  const workflow = ["$ make build", "$ make test", "$ deploy.sh"]
  /** A session that runs the workflow with `detours` extra steps inside it, optionally loading the skill first. */
  const run = (session: string, options: { start: number; detours: number; load?: boolean; denied?: boolean }) => ({
    session,
    start: options.start,
    steps: [
      step(SkillMining.PROMPT),
      ...(options.load ? [step("skill", { skill: "ship" })] : []),
      step("$ make build"),
      ...Array.from({ length: options.detours }, () => step("read")),
      step("$ make test"),
      step("$ deploy.sh", { denied: options.denied ?? false }),
    ],
  })
  const patterns = (traces: SkillMining.Trace[]) => SkillMining.mine(traces, { minSessions: 3 })

  test("helps when runs with the skill are clearly shorter", () => {
    const traces = [
      ...["a", "b", "c"].map((id) => run(id, { start: 1, detours: 10 })),
      ...["d", "e", "f"].map((id) => run(id, { start: 100, detours: 1, load: true })),
    ]
    const [verification] = SkillMining.verify(traces, patterns(traces), [{ ...skill, since: 50 }])
    expect(verification.workflow).toEqual(workflow)
    expect(verification.verdict).toBe("helps")
    expect(verification.loaded).toEqual({ runs: 3, span: 4, discovery: 0, trouble: 0 })
    expect(verification.without).toEqual({ runs: 3, span: 13, discovery: 0, trouble: 0 })
    expect(verification.groups.before).toHaveLength(3)
  })

  test("worse when runs with the skill hit refusals the others did not", () => {
    const traces = [
      ...["a", "b", "c"].map((id) => run(id, { start: 1, detours: 2 })),
      ...["d", "e", "f"].map((id) => run(id, { start: 100, detours: 2, load: true, denied: true })),
    ]
    expect(SkillMining.verify(traces, patterns(traces), [{ ...skill, since: 50 }])[0].verdict).toBe("worse")
  })

  test("unused when the agent mostly runs the workflow without loading the skill once it exists", () => {
    const traces = [
      ...["a", "b", "c", "d"].map((id) => run(id, { start: 100, detours: 2 })),
      run("e", { start: 100, detours: 2, load: true }),
    ]
    const [verification] = SkillMining.verify(traces, patterns(traces), [{ ...skill, since: 50 }])
    expect(verification.verdict).toBe("unused")
    expect(verification.notLoaded).toBe(4)
  })

  test("without a known date, runs before the skill's first load count as before it existed", () => {
    const traces = [
      ...["a", "b", "c"].map((id) => run(id, { start: 1, detours: 2 })),
      run("d", { start: 100, detours: 2, load: true }),
    ]
    const [verification] = SkillMining.verify(traces, patterns(traces), [skill])
    expect(verification.groups.before).toHaveLength(3)
    expect(verification.notLoaded).toBe(0)
    expect(verification.verdict).toBe("insufficient")
  })

  test("ignores skills that describe no recurring workflow", () => {
    const traces = ["a", "b", "c"].map((id) => run(id, { start: 1, detours: 0 }))
    expect(SkillMining.verify(traces, patterns(traces), [{ name: "other", content: "Run `cargo test`." }])).toEqual([])
  })
})

describe("SkillMining.fromMessages with Code Mode", () => {
  const decode = Schema.decodeUnknownSync(Schema.Array(SessionMessage.Info))
  const time = { created: 1_700_000_000_000 }

  test("reads the tool calls an execute program made, in order", () => {
    const messages = decode([
      {
        id: "msg_1",
        type: "assistant",
        agent: "build",
        model: { id: "m", providerID: "p" },
        time,
        content: [
          {
            type: "tool",
            id: "call_1",
            name: "execute",
            time,
            state: {
              status: "completed",
              input: { code: "await tools.shell({command: `cd ../api && npm run typecheck`})" },
              content: [{ type: "text", text: "ok" }],
              metadata: {
                toolCalls: [
                  { tool: "read", status: "completed", input: { path: "a.ts" } },
                  { tool: "shell", status: "completed", input: { command: "cd ../api && npm run typecheck", timeout: 1 } },
                  { tool: "shell", status: "error", input: { command: "npx vitest run" } },
                ],
                truncated: false,
              },
            },
          },
          {
            type: "tool",
            id: "call_2",
            name: "execute",
            time,
            state: { status: "completed", input: { code: "1" }, content: [{ type: "text", text: "1" }] },
          },
        ],
      },
    ])
    expect(SkillMining.fromMessages(messages).map((s) => [s.token, s.error])).toEqual([
      ["read", false],
      ["$ npm run typecheck", false],
      ["$ vitest", true],
    ])
  })
})
