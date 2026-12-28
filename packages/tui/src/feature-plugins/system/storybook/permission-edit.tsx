import type { Plugin } from "@opencode/plugin/tui"
import type { FormAnswer, FormInfo, PermissionReply, PermissionRequest } from "@opencode/client"
import { useRenderer } from "@opentui/solid"
import { useTerminalDimensions } from "../../../util/terminal-dimensions"
import { createSignal, Show } from "solid-js"
import { DialogBlock } from "../../../routes/session/dialog-execute"
import { FormView, proposalBlock } from "../../../routes/session/form"
import { PermissionCard } from "../../../routes/session/permission"
import { useDialog } from "../../../ui/dialog"
import type { Story } from "./index"
import { StoryFooter } from "./footer"

type Scene =
  | { title: string; kind: "permission"; request: PermissionRequest; input?: unknown }
  | { title: string; kind: "proposal"; form: FormInfo }
type Reply = { decision: PermissionReply; message?: string; answer?: FormAnswer }

const command = "git push --force origin main"
const issue = {
  project: "web",
  title: "Login button does nothing on Safari 17",
  priority: "high",
  notify: true,
  estimate: 5,
  labels: ["bug", "frontend"],
  reporter: { name: "Kit", team: "web" },
}

const scenes: Scene[] = [
  {
    title: "proposal",
    kind: "proposal",
    form: {
      id: "frm_fixture_pr",
      sessionID: "ses_fixture",
      title: "Create pull request",
      metadata: {
        kind: "propose",
        tool: { messageID: "msg_fixture", id: "call_fixture" },
        block: {
          line: 12,
          source: `async ({ data }) => {
  await tools.shell({ command: "git push --set-upstream origin HEAD" })
  const created = await tools.shell({ command: sh\`gh pr create --title \${data.title} --base \${data.base}\` })
  await tools.github.add_label({ url: created.output.trim(), labels: data.labels })
  await tools.shell({ command: data.after })
  return created.output
}`,
        },
        actions: [
          { tool: "shell", action: "shell", resources: ["gh pr create *"], effect: "granted" },
          { tool: "shell", action: "shell", resources: ["git push *"], effect: "denied", note: "by your config" },
          { tool: "github.add_label", action: "github_add_label", effect: "allowed" },
          { tool: "shell", action: "shell", effect: "asks", note: "dynamic command" },
        ],
        message: "Head: propose-dataview\nCommits: 4",
        plainFallback: true,
      },
      fields: [
        { key: "head", type: "string", title: "Head", readOnly: true, default: "propose-dataview" },
        { key: "commits", type: "integer", title: "Commits", readOnly: true, default: 4 },
        {
          key: "title",
          type: "string",
          title: "Title",
          required: true,
          default: "feat(core): let scripts propose values for approval",
        },
        {
          key: "base",
          type: "string",
          title: "Base",
          required: true,
          custom: true,
          options: ["dev", "main"].map((value) => ({ value, label: value })),
          default: "dev",
        },
        { key: "draft", type: "boolean", title: "Draft", default: true },
        {
          key: "labels",
          type: "multiselect",
          title: "Labels",
          custom: false,
          options: ["core", "tui", "experimental"].map((value) => ({ value, label: value })),
          default: ["core", "tui"],
        },
        {
          key: "body",
          type: "string",
          title: "Body",
          default:
            "Scripts can now stop and show what they are about to do.\n\n- one card for proposals and approvals\n- values are edited in place",
        },
      ],
    },
  },
  {
    title: "proposal table",
    kind: "proposal",
    form: {
      id: "frm_fixture_table",
      sessionID: "ses_fixture",
      title: "Close stale issues",
      metadata: {
        kind: "propose",
        tool: { messageID: "msg_fixture", id: "call_fixture" },
        block: {
          line: 8,
          source: `async ({ data }) => {
  for (const issue of data.issues) await tools.tracker.close_issue(issue)
}`,
        },
        actions: [
          {
            tool: "tracker.close_issue",
            action: "tracker_close_issue",
            effect: "asks",
            note: "needs approval per call by policy",
          },
        ],
        message: "No activity in the last 90 days.",
      },
      fields: [
        { key: "repository", type: "string", title: "Repository", readOnly: true, default: "example/tracker" },
        {
          key: "issues",
          type: "table",
          title: "Issues",
          required: true,
          removable: true,
          columns: [
            { key: "number", type: "integer", title: "Issue", readOnly: true },
            { key: "title", type: "string", title: "Title", readOnly: true },
            {
              key: "reason",
              type: "string",
              title: "Reason",
              required: true,
              options: ["stale", "duplicate", "completed"].map((value) => ({ value, label: value })),
            },
            { key: "comment", type: "string", title: "Comment", maxLength: 60 },
          ],
          rows: [
            {
              id: "41",
              cells: { number: 41, title: "Login button does nothing", reason: "stale", comment: "No reply" },
            },
            { id: "57", cells: { number: 57, title: "Crash when the config is empty", reason: "completed" } },
            {
              id: "102",
              cells: { number: 102, title: "Docs: typo in the setup guide", reason: "duplicate", comment: "See 98" },
            },
          ],
        },
      ],
    },
  },
  {
    title: "MCP tool",
    kind: "permission",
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
            { key: "project", type: "string", title: "Project", readOnly: true, default: issue.project },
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
    kind: "permission",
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
    kind: "permission",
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
  const renderer = useRenderer()
  const dialog = useDialog()
  const theme = props.context.theme
  // A new object each time, so choosing or resetting a scene mounts a fresh card.
  const [scene, setScene] = createSignal({ ...scenes[0]! })
  const [submitted, setSubmitted] = createSignal<string>()
  const [failing, setFailing] = createSignal(false)

  const show = (index: number) => {
    setScene({ ...scenes[index]! })
    setSubmitted(undefined)
    setFailing(false)
  }
  const submit = async (current: Scene, payload: unknown, answer?: FormAnswer) => {
    if (answer && failing()) {
      setFailing(false)
      throw new Error("Form field is too short: title")
    }
    setSubmitted(JSON.stringify(payload))
    setScene({ ...current })
  }

  // Cards own their input mode, so the story's keys bind in every mode, below the card's own and never while typing.
  const typing = () => renderer.currentFocusedEditor !== null || dialog.stack.length > 0
  props.context.keymap.layer(() => ({
    mode: "global",
    priority: -1,
    commands: [
      {
        bind: "q",
        title: "Back to storybook",
        group: "Storybook",
        enabled: () => !typing(),
        run: () => props.context.ui.router.navigate({ type: "plugin", name: "storybook" }),
      },
      ...scenes.map((item, index) => ({
        bind: String(index + 1),
        title: `Show ${item.title}`,
        group: "Storybook",
        enabled: () => !typing(),
        run: () => show(index),
      })),
      {
        bind: "f",
        title: "Fail the next answer",
        group: "Storybook",
        enabled: () => !typing(),
        run: () => setFailing((value) => !value),
      },
      {
        bind: "x",
        title: "Reset scene",
        group: "Storybook",
        enabled: () => !typing(),
        run: () => show(scenes.findIndex((item) => item.title === scene().title)),
      },
    ],
  }))

  return (
    <box width={dimensions().width} height={dimensions().height} backgroundColor={theme.background.base}>
      <box flexGrow={1} flexShrink={1} minHeight={0} paddingTop={1} paddingLeft={2} paddingRight={2} gap={1}>
        <Show when={submitted()} fallback={<text fg={theme.text.muted}>Nothing submitted yet</text>}>
          <text fg={theme.text.base}>
            <span style={{ fg: theme.text.muted }}>Submitted</span> {submitted()}
          </text>
        </Show>
      </box>
      <box flexShrink={0} paddingLeft={2} paddingRight={2} paddingBottom={1}>
        <Show when={scene()} keyed>
          {(current) =>
            current.kind === "permission" ? (
              <PermissionCard
                request={current.request}
                input={current.input}
                onReply={(input: Reply) =>
                  submit(
                    current,
                    {
                      decision: input.decision,
                      message: input.message,
                      ...(input.answer ? { experimental: { answer: input.answer } } : {}),
                    },
                    input.answer,
                  )
                }
              />
            ) : (
              <FormView
                mode="card"
                id={current.form.id}
                title={current.form.title}
                fields={current.form.fields}
                metadata={current.form.metadata}
                submitLabel="Approve"
                cancelLabel="Reject"
                onSubmit={(answer) => submit(current, { answer }, answer)}
                onSendBack={(message) => submit(current, { cancelled: true, message })}
                onInspectCode={() => {
                  const block = proposalBlock(current.form.metadata)
                  if (block) dialog.replace(() => <DialogBlock {...block} />)
                }}
                onCancel={() => submit(current, { cancelled: true })}
              />
            )
          }
        </Show>
      </box>
      <StoryFooter
        context={props.context}
        title="storybook / approval cards"
        details={[scene().title]}
        message={failing() ? "The next answer fails once with a 400" : "Submissions stay in this story"}
        controls={[
          { shortcut: `1-${scenes.length}`, label: "scene" },
          { shortcut: "f", label: failing() ? "cancel 400" : "fail next answer" },
          { shortcut: "x", label: "reset" },
          { shortcut: "q", label: "back" },
        ]}
      />
    </box>
  )
}

export const permissionEditStory: Story = {
  id: "permission-edit",
  title: "Approval cards",
  render: (context) => <PermissionEditStory context={context} />,
}
