import type { HiveStatus } from "@opencode/client"
import type { Plugin } from "@opencode/plugin/tui"
import { useTerminalDimensions } from "@opentui/solid"
import { createSignal } from "solid-js"
import { DialogHive } from "../../../component/dialog-hive"
import { ClientContext } from "../../../context/client"
import { HiveContext } from "../../../context/hive"
import type { Story } from "./index"
import { StoryFooter } from "./footer"

const fixture = (input: { swarm: boolean; problem: boolean; long: boolean }): HiveStatus => ({
  state: { swarm: input.swarm ? "hivemind" : undefined, stack: "Anthropic", routeKind: { Anthropic: "acp" }, pins: {} },
  swarms: [
    { name: "hivemind", description: "Built-in research and build swarm", builtin: true },
    { name: "docs-crew", description: "Custom documentation swarm", builtin: false },
  ],
  stacks: [
    {
      name: "Anthropic",
      source: "auto",
      problems: [],
      tiers: {
        $: { name: "Claude Haiku", api: ["anthropic/claude-haiku"], acp: ["acp-claude/haiku"] },
        $$$: { name: "Claude Opus", api: ["anthropic/claude-opus"], acp: ["acp-claude/opus"] },
      },
    },
    {
      name: "my-stack",
      source: "custom",
      problems: ["provider openai is not connected"],
      tiers: { $$: { name: "GPT", api: ["openai/gpt"], acp: [] } },
    },
  ],
  harnesses: [],
  maxParallel: 3,
  agents: input.swarm
    ? [
        {
          id: "hive/hivemind/lead",
          name: "lead",
          tier: "$$$",
          role: "Lead",
          description: input.long
            ? "Plans the work, dispatches scouts and builders in parallel, reviews their reports against the spec, and decides when the task is done. Keeps the project memory index up to date."
            : "Plans and dispatches the work",
          orchestrator: true,
          default: true,
          route: "acp-claude/opus",
          pinned: true,
        },
        {
          id: "hive/hivemind/scout",
          name: "scout",
          tier: "$",
          role: "Scout",
          description: "Reads the codebase and reports back",
          orchestrator: false,
          default: false,
          route: input.problem ? undefined : "anthropic/claude-haiku",
          pinned: false,
          problem: input.problem ? "provider anthropic is not connected" : undefined,
        },
        {
          id: "hive/hivemind/builder",
          name: "builder",
          tier: "$$",
          role: "Builder",
          orchestrator: false,
          default: false,
          route: "acp-claude/sonnet",
          pinned: false,
        },
      ]
    : [],
})

function HiveStory(props: { context: Plugin.Context }) {
  const dimensions = useTerminalDimensions()
  const theme = props.context.theme
  const initial = { swarm: true, problem: false, long: false }
  const [options, setOptions] = createSignal(initial)
  const [message, setMessage] = createSignal("Nothing is sent anywhere: calls only change the fixture")
  const status = () => fixture(options())

  // Side effects stay local: the dialog talks to this fake instead of the server.
  const api = {
    experimental: {
      hive: {
        pin: async (input: { agent: string; route: string }) => {
          setMessage(`pin ${input.agent} -> ${input.route}`)
          return { data: {} }
        },
        swarm: async (input: { name?: string }) => {
          setOptions((current) => ({ ...current, swarm: input.name !== undefined }))
          return { data: {} }
        },
        stack: async (input: { name: string }) => {
          setMessage(`stack ${input.name}`)
          return { data: {} }
        },
        routeKind: async (input: { stack: string; kind: string }) => {
          setMessage(`route kind ${input.stack}: ${input.kind}`)
          return { data: {} }
        },
        remove: async (input: { name: string }) => {
          setMessage(`remove ${input.name}`)
          return { data: {} }
        },
        files: async () => ({
          data: {
            directory: "/fixture",
            parent: "/",
            entries: [
              { name: "docs", path: "/fixture/docs", type: "directory" as const },
              { name: "crew.json", path: "/fixture/crew.json", type: "file" as const },
            ],
          },
        }),
        swarmAdd: async (input: { path: string }) => ({ data: { name: input.path, exists: false } }),
        stackAdd: async (input: { path: string }) => ({ data: { name: input.path, exists: false } }),
      },
    },
  }
  const hive = {
    enabled: () => true,
    status,
    swarm: () => status().state.swarm,
    location: () => ({ directory: "/fixture" }),
    refresh: async () => {},
  }

  const open = () =>
    props.context.ui.dialog.show(() => (
      <ClientContext.Provider value={{ api } as never}>
        <HiveContext.Provider value={hive}>
          <DialogHive />
        </HiveContext.Provider>
      </ClientContext.Provider>
    ))
  open()

  props.context.keymap.layer(() => ({
    commands: [
      {
        bind: "escape",
        title: "Back to storybook",
        group: "Storybook",
        run: () => props.context.ui.router.navigate({ type: "plugin", name: "storybook" }),
      },
      { bind: "o", title: "Open Hive dialog", group: "Storybook", run: open },
      {
        bind: "w",
        title: "Toggle active swarm",
        group: "Storybook",
        run: () => setOptions((current) => ({ ...current, swarm: !current.swarm })),
      },
      {
        bind: "p",
        title: "Toggle route problem",
        group: "Storybook",
        run: () => setOptions((current) => ({ ...current, problem: !current.problem })),
      },
      {
        bind: "l",
        title: "Toggle long description",
        group: "Storybook",
        run: () => setOptions((current) => ({ ...current, long: !current.long })),
      },
      { bind: "r", title: "Reset", group: "Storybook", run: () => setOptions(initial) },
    ],
  }))

  return (
    <box width={dimensions().width} height={dimensions().height} backgroundColor={theme.background.base}>
      <box flexGrow={1} />
      <StoryFooter
        context={props.context}
        title="storybook / hive"
        details={[options().swarm ? "swarm active" : "no swarm", options().problem ? "route problem" : "routes ok"]}
        message={message()}
        controls={[
          { shortcut: "o", label: "open dialog" },
          { shortcut: "w", label: "swarm on/off" },
          { shortcut: "p", label: "route problem" },
          { shortcut: "l", label: "long description" },
          { shortcut: "r", label: "reset" },
          { shortcut: "esc", label: "back" },
        ]}
      />
    </box>
  )
}

export const hiveStory: Story = {
  id: "hive",
  title: "Hive dialog",
  render: (context) => <HiveStory context={context} />,
}
