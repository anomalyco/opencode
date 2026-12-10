import type { Plugin } from "@opencode/plugin/tui"
import type { UsageLimitsAccount, UsageLimitsLimit } from "@opencode/client"
import { RGBA } from "@opentui/core"
import { createMemo, createSignal } from "solid-js"
import { useTerminalDimensions } from "../../../util/terminal-dimensions"
import { useDialog } from "../../../ui/dialog"
import { PromptMetadataRow } from "../../../component/prompt/metadata"
import { DialogUsageAccounts, promptLimitLabel, providerLimits } from "../../../component/usage-accounts"
import type { Story } from "./index"
import { StoryFooter } from "./footer"

const hour = 3_600_000
const at = (hours: number) => Date.now() + hours * hour
const limit = (
  input: Partial<UsageLimitsLimit> & Pick<UsageLimitsLimit, "id" | "name" | "amount">,
): UsageLimitsLimit => ({
  scope: "you",
  limited: false,
  ...input,
})
const money = (spent: number, cap: number) => ({ kind: "money" as const, spent, limit: cap })
const percent = (value: number) => ({ kind: "percent" as const, percent: value })

const litellm = (team: number, cap = 500): UsageLimitsAccount => ({
  id: "litellm",
  providers: ["litellm"],
  name: "LiteLLM",
  label: "maria@acme.dev · Platform",
  checkedAt: Date.now(),
  limits: [
    limit({ id: "key", name: "This key", amount: money(12.4, 50), resetsAt: at(9 * 24) }),
    limit({ id: "user", name: "You", amount: money(88.1, 200), resetsAt: at(19 * 24) }),
    limit({
      id: "team",
      name: "Team Platform",
      scope: "shared",
      sharedWith: "the Platform team",
      amount: money(team, cap),
      warning: team >= cap * 0.85 && team < cap,
      limited: team >= cap,
      resetsAt: at(19 * 24),
    }),
  ],
})

const viaConsole = (gateway: number): UsageLimitsAccount => ({
  id: "console",
  providers: ["opencode", "acme-litellm"],
  name: "OpenCode Console",
  label: "Acme",
  checkedAt: Date.now(),
  limits: [
    limit({ id: "all", name: "All spend", setBy: "Acme admins", amount: money(96.3, 150), resetsAt: at(21 * 24) }),
    limit({
      id: "gateway",
      name: "LiteLLM gateway key",
      setBy: "LiteLLM",
      scope: "shared",
      sharedWith: "everyone in Acme",
      amount: money(gateway, 2_000),
      limited: gateway >= 2_000,
      providers: ["acme-litellm"],
      resetsAt: at(19 * 24),
    }),
  ],
})

const chatgpt = (rolling: number): UsageLimitsAccount => ({
  id: "chatgpt",
  providers: ["openai"],
  name: "ChatGPT Pro",
  label: "maria@acme.dev",
  checkedAt: Date.now(),
  limits: [
    limit({
      id: "5h",
      name: "5-hour",
      amount: percent(rolling),
      limited: rolling >= 100,
      window: 5 * hour,
      resetsAt: at(1.5),
    }),
    limit({ id: "week", name: "Weekly", amount: percent(31), window: 168 * hour, resetsAt: at(80) }),
  ],
})

const scenarios = [
  {
    title: "LiteLLM, plenty left",
    model: "claude-opus-5",
    provider: "LiteLLM",
    providerID: "litellm",
    accounts: () => [litellm(212), chatgpt(40)],
  },
  {
    title: "LiteLLM, team past soft budget",
    model: "claude-opus-5",
    provider: "LiteLLM",
    providerID: "litellm",
    accounts: () => [litellm(461), chatgpt(40)],
  },
  {
    title: "LiteLLM, team budget reached",
    model: "claude-opus-5",
    provider: "LiteLLM",
    providerID: "litellm",
    accounts: () => [litellm(500.2), chatgpt(40)],
  },
  {
    title: "LiteLLM through Console (Acme)",
    model: "Claude Opus 5",
    provider: "Acme / LiteLLM",
    providerID: "acme-litellm",
    accounts: () => [viaConsole(1_412), litellm(212)],
  },
  {
    title: "Console gateway key reached",
    model: "Claude Opus 5",
    provider: "Acme / LiteLLM",
    providerID: "acme-litellm",
    accounts: () => [viaConsole(2_000), litellm(212)],
  },
  {
    title: "ChatGPT 5-hour window at 86%",
    model: "GPT-5.5 Codex",
    provider: "OpenAI",
    providerID: "openai",
    accounts: () => [chatgpt(86), litellm(212)],
  },
]

function UsageStory(props: { context: Plugin.Context }) {
  const dimensions = useTerminalDimensions()
  const dialog = useDialog()
  const theme = props.context.theme
  const [index, setIndex] = createSignal(0)
  const scenario = createMemo(() => scenarios[index()])
  const label = createMemo(() => promptLimitLabel(providerLimits(scenario().accounts(), scenario().providerID)))
  const open = () =>
    dialog.replace(() => <DialogUsageAccounts accounts={scenario().accounts()} providerID={scenario().providerID} />)

  props.context.keymap.layer(() => ({
    commands: [
      {
        bind: "escape",
        title: "Back to storybook",
        group: "Storybook",
        run: () => props.context.ui.router.navigate({ type: "plugin", name: "storybook" }),
      },
      {
        bind: "right,l",
        title: "Next scenario",
        group: "Storybook",
        run: () => setIndex((value) => (value + 1) % scenarios.length),
      },
      {
        bind: "left,h",
        title: "Previous scenario",
        group: "Storybook",
        run: () => setIndex((value) => (value + scenarios.length - 1) % scenarios.length),
      },
      { bind: "u", title: "Open /usage", group: "Storybook", run: open },
    ],
  }))

  return (
    <box width={dimensions().width} height={dimensions().height} backgroundColor={theme.background.base}>
      <box
        flexGrow={1}
        flexDirection="column"
        justifyContent="flex-end"
        paddingLeft={2}
        paddingRight={2}
        paddingBottom={1}
      >
        <box
          border={["left"]}
          borderColor={theme.border.base}
          paddingLeft={2}
          paddingTop={1}
          paddingBottom={1}
          backgroundColor={theme.background.raised.base}
        >
          <text fg={theme.text.muted}>Ask anything…</text>
          <box flexDirection="row" paddingTop={1}>
            <PromptMetadataRow
              mode="normal"
              agent="Build"
              auto={false}
              model={scenario().model}
              provider={scenario().provider}
              limit={label()}
              muted={false}
              highlight={theme.border.base as RGBA}
              agentAlpha={1}
              modelAlpha={1}
              variantAlpha={1}
            />
          </box>
        </box>
      </box>
      <StoryFooter
        context={props.context}
        title="storybook / usage limits (POC)"
        details={[`${index() + 1}/${scenarios.length}`, scenario().title]}
        message="The prompt shows the tightest limit of the model's provider once it runs low; /usage lists every account"
        controls={[
          { shortcut: "←→", label: "scenario" },
          { shortcut: "u", label: "/usage" },
          { shortcut: "esc", label: "back" },
        ]}
      />
    </box>
  )
}

export const usageStory: Story = {
  id: "usage",
  title: "Usage limits (POC)",
  render: (context) => <UsageStory context={context} />,
}
