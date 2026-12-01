import { SegmentedControl, SegmentedControlItem } from "@opencode/ui/segmented-control"
import { For, createEffect, createMemo, type JSX } from "solid-js"
import { createStore } from "solid-js/store"
import type { JsonValue, SessionMessageAssistant } from "@opencode/client/promise"
import type { SessionDocument } from "../../document"
import { CURRENT_SESSION_ID, STORY_MODEL, STORY_TIME } from "../../storybook/current-session-fixtures"
import { storyTool } from "../../storybook/current-session-scenarios"
import { CurrentSessionProviders } from "../../storybook/current-session-story"
import { timelinePresets } from "../../timeline/detail"
import { NextSessionTimeline } from "./session-timeline"

/**
 * Curated Code Mode scenarios for the New timeline:
 * - built-in tools (shell, read, edit, write, fetch, search)
 * - MCP / namespaced tools (figma, agent-canvas, anomaly_slack, browser, artifacts, opencode)
 * - polling loop (consecutive identical calls collapsing to ×N)
 * - fan-out loop (> 10 distinct calls) & 0-call pure-JS scripts staying Script rows + agent()/llm()
 */
export default {
  title: "Code Mode/Flattened scenarios",
  id: "codemode-flattened-scenarios",
  parameters: { layout: "fullscreen" },
}

const presetLabels = {
  everything: "Everything",
  detailed: "Detailed",
  compact: "Compact",
  quiet: "Quiet",
  "text-only": "Messages only",
} as const

const segments = { width: "auto" }

const segment = { flex: "none" }

type CallSpec = { tool: string; status: "running" | "completed" | "error"; input?: Record<string, JsonValue> }

type ExecMetadata = { toolCalls: CallSpec[]; toolCallsOmitted?: number; error?: true; files?: JsonValue[] }

function execPart(
  id: string,
  code: string,
  toolCalls: CallSpec[],
  options: {
    output?: string
    toolCallsOmitted?: number
    error?: boolean
    files?: JsonValue[]
    status?: "running" | "completed" | "error"
  } = {},
) {
  const metadata: ExecMetadata = { toolCalls }

  if (options.toolCallsOmitted) metadata.toolCallsOmitted = options.toolCallsOmitted

  if (options.error) metadata.error = true

  if (options.files) metadata.files = options.files

  return storyTool(
    id,
    "execute",
    options.status ?? "completed",
    { code },
    {
      output: options.output ?? "undefined",
      metadata,
    },
  )
}

function makeDoc(userText: string, content: SessionMessageAssistant["content"]): SessionDocument {
  return {
    sessionID: CURRENT_SESSION_ID,
    messages: [
      {
        id: "msg_user_1",
        type: "user",
        text: userText,
        time: { created: STORY_TIME - 1_000 },
      },
      {
        id: "msg_assistant_1",
        type: "assistant",
        agent: "build",
        model: STORY_MODEL,
        content,
        time: { created: STORY_TIME, completed: STORY_TIME + 5_000 },
      },
      {
        id: "msg_idle_1",
        type: "idle",
        outcome: "completed",
        time: { created: STORY_TIME + 5_100 },
      },
    ],
    status: { type: "idle" },
    diffs: [],
  }
}

const builtinsDoc = makeDoc("Inspect the API client, fetch the OpenAPI spec, and update the timeout config.", [
  execPart(
    "exec_builtins_1",
    `const hits = search({ namespace: "opencode" })
const [cfg, spec] = await Promise.all([
  tools.read({ path: "/repo/src/client/config.ts" }),
  fetch("https://api.example.com/openapi.json"),
])
return { hits: hits.items.length, ok: spec.ok }`,
    [
      { tool: "search", status: "completed", input: { namespace: "opencode" } },
      { tool: "read", status: "completed", input: { path: "/repo/src/client/config.ts" } },
      { tool: "fetch", status: "completed", input: { method: "GET", url: "https://api.example.com/openapi.json" } },
    ],
    { output: '{"hits":12,"ok":true}' },
  ),
  execPart(
    "exec_builtins_2",
    `await tools.edit({ path: "/repo/src/client/config.ts", oldString: "timeout: 5000", newString: "timeout: 15000" })
await tools.write({ path: "/repo/src/client/retry.ts", content: "export const maxRetries = 3\\n" })
const test = await tools.shell({ command: "bun test src/client/config.test.ts" })
return test.output`,
    [
      {
        tool: "edit",
        status: "completed",
        input: { path: "/repo/src/client/config.ts", oldString: "timeout: 5000", newString: "timeout: 15000" },
      },
      { tool: "write", status: "completed", input: { path: "/repo/src/client/retry.ts" } },
      { tool: "shell", status: "completed", input: { command: "bun test src/client/config.test.ts" } },
    ],
    {
      output: "3 pass, 0 fail",
      files: [
        {
          file: "src/client/config.ts",
          status: "modified",
          additions: 1,
          deletions: 1,
          patch:
            "Index: src/client/config.ts\n===================================================================\n--- src/client/config.ts\n+++ src/client/config.ts\n@@ -1,3 +1,3 @@\n export const config = {\n-  timeout: 5000,\n+  timeout: 15000,\n }\n",
        },
        {
          file: "src/client/retry.ts",
          status: "added",
          additions: 1,
          deletions: 0,
          patch:
            "Index: src/client/retry.ts\n===================================================================\n--- src/client/retry.ts\n+++ src/client/retry.ts\n@@ -0,0 +1,1 @@\n+export const maxRetries = 3\n",
        },
      ],
    },
  ),
  { type: "text", text: "Updated the timeout to 15 seconds, added retry config, and verified tests pass." },
])

const mcpDoc = makeDoc("Pull the Figma frame, check Slack feedback, and post comparison screenshots to agent-canvas.", [
  execPart(
    "exec_mcp_figma",
    `const frame = await tools.figma.get_frame({ fileKey: "abc", nodeId: "12:34" })
const styles = await tools.figma.get_styles({ fileKey: "abc" })
return { frame: frame.name, styles: styles.length }`,
    [
      { tool: "figma.get_frame", status: "completed", input: { fileKey: "abc", nodeId: "12:34" } },
      { tool: "figma.get_styles", status: "completed", input: { fileKey: "abc" } },
    ],
    { output: '{"frame":"Timeline Row","styles":14}' },
  ),
  execPart(
    "exec_mcp_multi",
    `const msgs = await tools.anomaly_slack.slack_search_public({ query: "timeline codemode" })
const evalRes = await tools.browser.evaluate({ tabID: "tab_1", expression: "document.title" })
await tools["agent-canvas"].add_images({ fileId: "f1", sectionId: "s1", images: [] })
await tools.artifacts.read({ artifact: "timeline-spec" })
return { msgs: msgs.length, title: evalRes }`,
    [
      { tool: "anomaly_slack.slack_search_public", status: "completed", input: { query: "timeline codemode" } },
      { tool: "browser.evaluate", status: "completed", input: { tabID: "tab_1", expression: "document.title" } },
      {
        tool: "agent-canvas.add_images",
        status: "completed",
        input: {
          fileId: "f1",
          sectionId: "s1",
          images: [{ id: "img-1", path: "/tmp/timeline-before.png", title: "Before" }],
        },
      },
      { tool: "artifacts.read", status: "completed", input: { artifact: "timeline-spec" } },
    ],
    { output: '{"msgs":4,"title":"Lab"}' },
  ),
  { type: "text", text: "Fetched the Figma frame, checked Slack context, and uploaded the comparison images." },
])

const pollingDoc = makeDoc("Wait for the dev server to become healthy, then verify the Figma node status.", [
  execPart(
    "exec_poll_shell",
    `for (let i = 0; i < 100; i++) {
  const res = await tools.shell({ command: "curl -sf http://127.0.0.1:6006/health" })
  if (res.exitCode === 0) return "ready"
}`,
    Array.from({ length: 100 }, () => ({
      tool: "shell",
      status: "completed" as const,
      input: { command: "curl -sf http://127.0.0.1:6006/health" },
    })),
    { output: '"ready"' },
  ),
  execPart(
    "exec_poll_mcp",
    `for (let i = 0; i < 5; i++) {
  await tools.figma.get_frame({ fileKey: "abc", nodeId: "12:34" })
}
return "synced"`,
    Array.from({ length: 5 }, () => ({
      tool: "figma.get_frame",
      status: "completed" as const,
      input: { fileKey: "abc", nodeId: "12:34" },
    })),
    { output: '"synced"' },
  ),
  { type: "text", text: "The dev server is healthy and the Figma frame is synced." },
])

const fanoutDoc = makeDoc("Audit all 24 components in parallel, run a quick JS check, and summarize findings.", [
  execPart(
    "exec_pure_js",
    `const status = ["pending", "ready"][1]
return { status, checkedAt: 1795618643 }`,
    [],
    { output: '{"status":"ready","checkedAt":1795618643}' },
  ),
  execPart(
    "exec_agents_small",
    `const [scout, summary] = await Promise.all([
  agent("Find all timeline row consumers", { agent: "explore", label: "Locate timeline row consumers" }),
  llm("Classify the diff risk", { label: "Classify diff risk", model: "gemini-flash" }),
])
return { scout, summary }`,
    [
      {
        tool: "agent",
        status: "completed",
        input: { agent: "explore", label: "Locate timeline row consumers", prompt: "Find all timeline row consumers" },
      },
      {
        tool: "llm",
        status: "completed",
        input: { label: "Classify diff risk", model: "gemini-flash", prompt: "Classify the diff risk" },
      },
    ],
    { output: '{"scout":"3 files","summary":"low"}' },
  ),
  execPart(
    "exec_fanout_many",
    `const files = await Array.fromAsync(new Bun.Glob("src/components/*.tsx").scan())
const results = await Promise.all(files.map(async (file) => {
  const text = await tools.read({ path: file })
  const check = await llm("Audit a11y", { label: file })
  return { file, check }
}))
await tools.write({ path: "/repo/audit-report.md", content: "# Audit\n" })
return { total: results.length }`,
    [
      ...Array.from({ length: 18 }, (_, i) => ({
        tool: "read",
        status: "completed" as const,
        input: { path: `/repo/src/components/comp-${i + 1}.tsx` },
      })),
      ...Array.from({ length: 18 }, (_, i) => ({
        tool: "llm",
        status: "completed" as const,
        input: { label: `Audit comp-${i + 1}.tsx`, prompt: "Audit a11y" },
      })),
      { tool: "write", status: "completed", input: { path: "/repo/audit-report.md" } },
    ],
    {
      output: '{"total":18}',
      files: [
        {
          file: "audit-report.md",
          status: "added",
          additions: 24,
          deletions: 0,
          patch:
            "Index: audit-report.md\n===================================================================\n--- audit-report.md\n+++ audit-report.md\n@@ -0,0 +1,3 @@\n+# Audit Report\n+\n+All 18 components checked.\n",
        },
      ],
    },
  ),
  { type: "text", text: "Completed the 18-component fan-out audit and wrote audit-report.md." },
])

const cappedDoc = makeDoc("Poll a fixture repeatedly.", [
  execPart(
    "exec_capped",
    "for (...) await tools.shell({ command: 'echo healthy' })",
    Array.from({ length: 128 }, () => ({
      tool: "shell",
      status: "completed",
      input: { command: "echo healthy" },
    })),
    { toolCallsOmitted: 132 },
  ),
])

export const flattenedScenarios = [
  {
    name: "builtins",
    description: "Small built-in scripts: search, read, fetch, edit, write, shell.",
    doc: builtinsDoc,
  },
  {
    name: "mcp-tools",
    description: "Namespaced MCP tools: figma, anomaly_slack, browser, agent-canvas, artifacts.",
    doc: mcpDoc,
  },
  {
    name: "polling-loop",
    description: "Consecutive identical calls (100x shell, 5x figma) collapsing to ×N badges.",
    doc: pollingDoc,
  },
  {
    name: "capped-trace",
    description: "Repeating calls with a bounded trace and an exact overall count.",
    doc: cappedDoc,
  },
  {
    name: "fanout-and-pure-js",
    description: "0-call pure JS, agent()/llm() calls, and > 10 distinct fan-out loop staying Script.",
    doc: fanoutDoc,
  },
] as const

export type FlattenedScenario = (typeof flattenedScenarios)[number]["name"]

const scenarioNames = flattenedScenarios.map((s) => s.name)

export const Scenarios = {
  render: () => {
    const query = new URLSearchParams(location.search)

    const [state, setState] = createStore({
      scenario: scenarioNames.find((name) => name === query.get("scenario")) ?? scenarioNames[0],
      preset: timelinePresets.find((item) => item.id === query.get("preset"))?.id ?? timelinePresets[2].id,
      flat: query.get("flag") !== "off",
      flatten: query.get("flatten") !== "off",
    })

    const current = createMemo(() => flattenedScenarios.find((s) => s.name === state.scenario) ?? flattenedScenarios[0])
    const detail = createMemo(() => timelinePresets.find((preset) => preset.id === state.preset)!.value)

    createEffect(() => {
      const address = new URLSearchParams(location.search)
      address.set("scenario", state.scenario)
      address.set("preset", state.preset)

      if (state.flat) address.delete("flag")
      else address.set("flag", "off")

      if (state.flatten) address.delete("flatten")
      else address.set("flatten", "off")

      history.replaceState(history.state, "", `?${address}`)
    })

    return (
      <div class="flex h-screen min-h-0 bg-v2-background-bg-base text-v2-text-text-base">
        <nav
          aria-label="Scenario"
          class="flex w-64 shrink-0 flex-col gap-0.5 overflow-y-auto border-r border-v2-border-border-base p-2"
        >
          <div class="px-2 pt-1 pb-2">
            <div class="text-14-medium">Flattened Code Mode</div>
            <div class="text-12-regular text-v2-text-text-muted">New timeline scenarios</div>
          </div>
          <For each={flattenedScenarios}>
            {(scenario) => (
              <button
                type="button"
                aria-current={state.scenario === scenario.name ? "true" : undefined}
                class="flex flex-col gap-0.5 rounded-md px-2 py-1.5 text-left hover:bg-v2-overlay-simple-overlay-hover"
                classList={{ "bg-v2-background-bg-layer-02": state.scenario === scenario.name }}
                onClick={() => setState("scenario", scenario.name)}
              >
                <span class="font-mono text-13-regular">{scenario.name}</span>
                <span class="text-12-regular text-v2-text-text-muted">{scenario.description}</span>
              </button>
            )}
          </For>
        </nav>
        <div class="flex min-w-0 flex-1 flex-col">
          <div class="flex flex-wrap items-center gap-x-5 gap-y-2 border-b border-v2-border-border-base px-4 py-2 text-13-regular">
            <Labeled label="Detail">
              <SegmentedControl
                aria-label="Detail"
                style={segments}
                value={state.preset}
                onChange={(value) => {
                  const preset = timelinePresets.find((item) => item.id === value)

                  if (preset) setState("preset", preset.id)
                }}
              >
                <For each={timelinePresets}>
                  {(preset) => (
                    <SegmentedControlItem value={preset.id} style={segment}>
                      {presetLabels[preset.id]}
                    </SegmentedControlItem>
                  )}
                </For>
              </SegmentedControl>
            </Labeled>
            <Labeled label="full_codemode">
              <SegmentedControl
                aria-label="full_codemode"
                style={segments}
                value={state.flat ? "on" : "off"}
                onChange={(value) => value && setState("flat", value === "on")}
              >
                <SegmentedControlItem value="on" style={segment}>
                  On
                </SegmentedControlItem>
                <SegmentedControlItem value="off" style={segment}>
                  Off
                </SegmentedControlItem>
              </SegmentedControl>
            </Labeled>
            <Labeled label="flattenCodeMode">
              <SegmentedControl
                aria-label="flattenCodeMode"
                style={segments}
                value={state.flatten ? "on" : "off"}
                onChange={(value) => value && setState("flatten", value === "on")}
              >
                <SegmentedControlItem value="on" style={segment}>
                  On
                </SegmentedControlItem>
                <SegmentedControlItem value="off" style={segment}>
                  Off
                </SegmentedControlItem>
              </SegmentedControl>
            </Labeled>
          </div>
          <div class="min-h-0 flex-1 overflow-y-auto" data-scrollable>
            <div class="w-full py-6 md:mx-auto md:max-w-session">
              <CurrentSessionProviders document={current().doc} directory="/repo" flags={{ full_codemode: state.flat }}>
                <NextSessionTimeline
                  document={current().doc}
                  timelineDetail={detail()}
                  flattenCodeMode={state.flatten}
                />
              </CurrentSessionProviders>
            </div>
          </div>
        </div>
      </div>
    )
  },
}

function Labeled(props: { label: string; children: JSX.Element }) {
  return (
    <div class="flex items-center gap-2">
      <span class="text-v2-text-text-muted">{props.label}</span>
      {props.children}
    </div>
  )
}
