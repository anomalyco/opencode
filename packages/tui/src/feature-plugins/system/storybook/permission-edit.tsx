import type { Plugin } from "@opencode/plugin/tui"
import type { FormAnswer, PermissionReply, PermissionRequest } from "@opencode/client"
import { useTerminalDimensions } from "../../../util/terminal-dimensions"
import { createSignal, Show } from "solid-js"
import { PermissionCard } from "../../../routes/session/permission"
import { formInitialValues } from "../../../util/form"
import type { Story } from "./index"
import { StoryFooter } from "./footer"

type Scene = { title: string; request: PermissionRequest; input?: unknown }
type Reply = { decision: PermissionReply; message?: string; answer?: FormAnswer }

const command = "git push --force origin main"
const issue = {
  title: "Login button does nothing on Safari 17",
  priority: "high",
  notify: true,
  estimate: 5,
  labels: ["bug", "frontend"],
  reporter: { name: "Kit", team: "web" },
}

const scenes: Scene[] = [
  {
    title: "MCP tool",
    request: {
      id: "per_fixture_issue",
      sessionID: "ses_fixture",
      action: "tracker_create_issue",
      resources: ["*"],
      save: ["*"],
      metadata: { input: issue },
      experimental: {
        edit: {
          fields: [
            { key: "title", type: "string", title: "Title", required: true, minLength: 3, default: issue.title },
            {
              key: "priority",
              type: "string",
              title: "Priority",
              required: true,
              custom: false,
              options: ["low", "medium", "high"].map((value) => ({ value, label: value })),
              default: issue.priority,
            },
            {
              key: "notify",
              type: "boolean",
              title: "Notify",
              description: "Notify everyone watching the project",
              default: issue.notify,
            },
            { key: "estimate", type: "integer", title: "Estimate", minimum: 1, maximum: 13, default: issue.estimate },
            {
              key: "labels",
              type: "multiselect",
              title: "Labels",
              custom: false,
              options: ["bug", "frontend", "regression", "docs"].map((value) => ({ value, label: value })),
              default: issue.labels,
            },
          ],
        },
      },
    },
  },
  {
    title: "shell command",
    input: { command },
    request: {
      id: "per_fixture_shell",
      sessionID: "ses_fixture",
      action: "shell",
      resources: [command],
      save: ["git push *"],
      experimental: {
        edit: { fields: [{ key: "command", type: "string", title: "Command", required: true, default: command }] },
      },
    },
  },
  {
    title: "not editable",
    request: {
      id: "per_fixture_read",
      sessionID: "ses_fixture",
      action: "read",
      resources: ["packages/core/src/permission.ts"],
      save: ["packages/core/src/*"],
    },
  },
]

function PermissionEditStory(props: { context: Plugin.Context }) {
  const dimensions = useTerminalDimensions()
  const theme = props.context.theme
  // A new object each time, so choosing or resetting a scene mounts a fresh card.
  const [scene, setScene] = createSignal({ ...scenes[0]! })
  const [reply, setReply] = createSignal<Reply>()
  const [failing, setFailing] = createSignal(false)

  const show = (index: number) => {
    setScene({ ...scenes[index]! })
    setReply(undefined)
    setFailing(false)
  }
  const edited = () => {
    const answer = reply()?.answer
    if (!answer) return false
    const proposed = formInitialValues(scene().request.experimental?.edit?.fields ?? []).answers
    return JSON.stringify(proposed) !== JSON.stringify(answer)
  }
  const payload = (input: Reply) =>
    JSON.stringify({
      decision: input.decision,
      message: input.message,
      ...(input.answer ? { experimental: { answer: input.answer } } : {}),
    })

  props.context.keymap.layer(() => ({
    // Over the card's own escape, which would reject. The edit form has its own mode and keeps every key.
    priority: 1,
    commands: [
      {
        bind: "escape",
        title: "Back to storybook",
        group: "Storybook",
        run: () => props.context.ui.router.navigate({ type: "plugin", name: "storybook" }),
      },
      ...scenes.map((item, index) => ({
        bind: String(index + 1),
        title: `Show ${item.title}`,
        group: "Storybook",
        run: () => show(index),
      })),
      {
        bind: "f",
        title: "Fail the next edited submit",
        group: "Storybook",
        run: () => setFailing((value) => !value),
      },
      {
        bind: "x",
        title: "Reset scene",
        group: "Storybook",
        run: () => show(scenes.findIndex((item) => item.title === scene().title)),
      },
    ],
  }))

  return (
    <box width={dimensions().width} height={dimensions().height} backgroundColor={theme.background.base}>
      <box flexGrow={1} flexShrink={1} minHeight={0} paddingTop={1} paddingLeft={2} paddingRight={2} gap={1}>
        <Show when={reply()} fallback={<text fg={theme.text.muted}>Nothing submitted yet</text>}>
          {(value) => (
            <>
              <text fg={theme.text.base}>
                <span style={{ fg: theme.text.muted }}>Submitted</span> {payload(value())}
              </text>
              <Show when={edited()}>
                <text fg={theme.text.muted}>ran with edited arguments · 0 extra model steps</text>
              </Show>
            </>
          )}
        </Show>
      </box>
      <box flexShrink={0} paddingLeft={2} paddingRight={2} paddingBottom={1}>
        <Show when={scene()} keyed>
          {(current) => (
            <PermissionCard
              request={current.request}
              input={current.input}
              onReply={async (input) => {
                if (input.answer && failing()) {
                  setFailing(false)
                  throw new Error("Form field is too short: title")
                }
                setReply(input)
                setScene({ ...current })
              }}
            />
          )}
        </Show>
      </box>
      <StoryFooter
        context={props.context}
        title="storybook / permission edit"
        details={[scene().title]}
        message={failing() ? "The next edited submit fails once with a 400" : "Submissions stay in this story"}
        controls={[
          { shortcut: "1-3", label: "scene" },
          { shortcut: "f", label: failing() ? "cancel 400" : "fail next submit" },
          { shortcut: "x", label: "reset" },
          { shortcut: "esc", label: "back" },
        ]}
      />
    </box>
  )
}

export const permissionEditStory: Story = {
  id: "permission-edit",
  title: "Permission edit",
  render: (context) => <PermissionEditStory context={context} />,
}
