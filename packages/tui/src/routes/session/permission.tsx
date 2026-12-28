import { createStore } from "solid-js/store"
import { createMemo, For, Match, onCleanup, Show, Switch } from "solid-js"
import { Portal, useRenderer, type JSX } from "@opentui/solid"
import { useTerminalDimensions } from "../../util/terminal-dimensions"
import type { TextareaRenderable } from "@opentui/core"
import { useTheme, useThemes } from "../../context/theme"
import type { FormAnswer, PermissionReply, PermissionRequest } from "@opencode/client"
import { SplitBorder } from "../../ui/border"
import { useData } from "../../context/data"
import { filetype } from "../../util/filetype"
import { permissionAlwaysLines, permissionOptionLabel, permissionPresentation } from "../../util/permission"
import { getScrollAcceleration } from "../../util/scroll"
import { useConfig, useCursorStyle } from "../../config"
import { Keymap } from "../../context/keymap"
import { useInteractivity } from "../../context/interactivity"
import { usePathFormatter } from "../../context/path-format"
import { SimulationSemantics } from "../../simulation/semantics"
import { PatchDiff } from "../../component/patch-diff"
import { useToast } from "../../ui/toast"
import { dropFormDraft, FormView } from "./form"

type PermissionStage = "permission" | "reject"

function EditBody(props: { file?: string; diff?: string; patch?: string }) {
  const theme = useTheme()
  const themes = useThemes()
  const syntax = themes.currentSyntax
  const config = useConfig().data
  const dimensions = useTerminalDimensions()

  const filepath = createMemo(() => props.file ?? "")
  const diff = createMemo(() => props.diff ?? "")

  const view = createMemo(() => {
    const diffView = config.diffs?.view
    if (diffView === "unified") return "unified"
    if (diffView === "split") return "split"
    return dimensions().width > 120 ? "split" : "unified"
  })

  const ft = createMemo(() => filetype(filepath()))
  const scrollAcceleration = createMemo(() => getScrollAcceleration(config))

  return (
    <box flexDirection="column" gap={1}>
      <Show when={diff()}>
        <scrollbox
          height="100%"
          scrollAcceleration={scrollAcceleration()}
          verticalScrollbarOptions={{
            trackOptions: {
              backgroundColor: theme.background.base,
              foregroundColor: theme.scrollbar.base,
            },
          }}
        >
          <PatchDiff
            diff={diff()}
            hunkFg={theme.diff.text.hunkHeader}
            view={view()}
            filetype={ft()}
            syntaxStyle={syntax()}
            showLineNumbers={true}
            width="100%"
            wrapMode="word"
            fg={theme.text.base}
            addedBg={theme.diff.background.added}
            removedBg={theme.diff.background.removed}
            contextBg={theme.diff.background.context}
            addedSignColor={theme.diff.highlight.added}
            removedSignColor={theme.diff.highlight.removed}
            lineNumberFg={theme.diff.lineNumber.text}
            lineNumberBg={theme.diff.background.context}
            addedLineNumberBg={theme.diff.lineNumber.background.added}
            removedLineNumberBg={theme.diff.lineNumber.background.removed}
          />
        </scrollbox>
      </Show>
      <Show when={!diff()}>
        <Show
          when={props.patch}
          fallback={
            <box paddingLeft={1}>
              <text fg={theme.text.muted}>No diff provided</text>
            </box>
          }
        >
          {(patch) => (
            <scrollbox
              height="100%"
              scrollAcceleration={scrollAcceleration()}
              verticalScrollbarOptions={{
                trackOptions: {
                  backgroundColor: theme.background.base,
                  foregroundColor: theme.scrollbar.base,
                },
              }}
            >
              <code
                filetype="diff"
                drawUnstyledText={false}
                streaming={true}
                syntaxStyle={syntax()}
                content={patch()}
                fg={theme.text.muted}
              />
            </scrollbox>
          )}
        </Show>
      </Show>
    </box>
  )
}

export function PermissionPrompt(props: { request: PermissionRequest; directory?: string }) {
  const data = useData()
  const toast = useToast()
  const session = createMemo(() => data.session.get(props.request.sessionID))

  const source = createMemo(() => {
    const tool = props.request.source
    if (!tool) return { input: undefined, metadata: undefined }
    const message = data.session.message.get(props.request.sessionID, tool.messageID)
    if (message?.type !== "assistant") return { input: undefined, metadata: undefined }
    const part = message.content.find((part) => part.type === "tool" && part.id === tool.id)
    if (part?.type === "tool" && part.state.status !== "streaming") {
      return { input: part.state.input, metadata: part.state.metadata }
    }
    return { input: undefined, metadata: undefined }
  })

  return (
    <PermissionCard
      request={props.request}
      input={source().input}
      toolMetadata={source().metadata}
      subagent={Boolean(session()?.parentID)}
      // A reply removes the request from data, so one still listed is only hidden and its edits are worth restoring.
      keepDraft={() =>
        data.session.permission.list(props.request.sessionID)?.some((item) => item.id === props.request.id) === true
      }
      onReply={(input) => {
        const reply = data.session.permission.reply({
          sessionID: props.request.sessionID,
          requestID: props.request.id,
          decision: input.decision,
          message: input.message,
          ...(input.answer ? { experimental: { answer: input.answer } } : {}),
        })
        // Only a card with fields shows a failure, and a refused answer is one to correct there. The rest go to a toast.
        return input.answer ? reply : reply.catch((error: unknown) => toast.error(error))
      }}
    />
  )
}

export function PermissionCard(props: {
  request: PermissionRequest
  input?: unknown
  toolMetadata?: unknown
  /** Whether the asking session is a subagent's, whose rejection takes a message. */
  subagent?: boolean
  /** Asked on unmount: whether to restore the edits when the same request mounts again. */
  keepDraft?: () => boolean
  /** A rejection is shown only for a reply with an answer. */
  onReply: (input: { decision: PermissionReply; message?: string; answer?: FormAnswer }) => Promise<void>
}) {
  const [store, setStore] = createStore({
    stage: "permission" as PermissionStage,
  })
  const pathFormatter = usePathFormatter()
  const theme = useTheme()
  const config = useConfig().data
  const dimensions = useTerminalDimensions()
  const scrollAcceleration = createMemo(() => getScrollAcceleration(config))

  const editableFields = createMemo(() => props.request.experimental?.edit?.fields ?? [])
  const current = createMemo(() =>
    permissionPresentation(
      {
        action: props.request.action,
        resources: props.request.resources,
        metadata: props.request.metadata,
        input: props.input,
        toolMetadata: props.toolMetadata,
        shown: editableFields().map((field) => field.key),
      },
      pathFormatter.format,
    ),
  )
  // The rejection takes the place of the fields, which keep their edits in case it is cancelled.
  onCleanup(() => {
    if (!props.keepDraft?.()) dropFormDraft(props.request.id)
  })
  const reject = () => {
    if (props.subagent) {
      setStore("stage", "reject")
      return
    }
    return props.onReply({ decision: "reject" })
  }

  const argumentLines = (args: { key: string; value: string }[]) => (
    <>
      <For each={args}>
        {(arg) => (
          <text fg={theme.text.base} flexShrink={0}>
            <span style={{ fg: theme.text.muted }}>{arg.key}:</span> {arg.value}
          </text>
        )}
      </For>
      <Show when={current().argsOmitted}>
        {(omitted) => (
          <text fg={theme.text.muted} flexShrink={0}>
            … {omitted()} more
          </text>
        )}
      </Show>
    </>
  )

  const presentationBody = () =>
    props.request.action === "edit" ? (
      <EditBody file={current().file} diff={current().diff} patch={current().patch} />
    ) : props.request.action === "external_directory" ? (
      <Show when={current().lines.length > 0}>
        <box paddingLeft={1} gap={1}>
          <text fg={theme.text.muted}>Patterns</text>
          <box>
            <For each={current().lines}>{(line) => <text fg={theme.text.base}>{line}</text>}</For>
          </box>
        </box>
      </Show>
    ) : (
      <Show
        when={current().args}
        fallback={
          <box paddingLeft={1}>
            <For each={current().lines}>
              {(line) => (
                <text
                  fg={
                    props.request.action === "shell" ||
                    props.request.action === "subagent" ||
                    props.request.action === "task"
                      ? theme.text.base
                      : theme.text.muted
                  }
                >
                  {line}
                </text>
              )}
            </For>
          </box>
        }
      >
        {(args) => (
          // Rows never shrink: without a scrollbox the layout would drop some of them without a trace.
          <scrollbox
            flexShrink={1}
            contentOptions={{ minHeight: 0, paddingLeft: 1 }}
            scrollAcceleration={scrollAcceleration()}
            verticalScrollbarOptions={{
              trackOptions: {
                backgroundColor: theme.background.raised.base,
                foregroundColor: theme.scrollbar.base,
              },
            }}
          >
            {argumentLines(args())}
          </scrollbox>
        )}
      </Show>
    )

  const header = () => (
    <box flexDirection="column" gap={0}>
      <box flexDirection="row" gap={1} flexShrink={0}>
        <text fg={theme.text.feedback.warning.base}>{"△"}</text>
        <text fg={theme.text.base}>Permission required</text>
      </box>
      <Show when={props.request.action !== "shell" && current().title}>
        <box flexDirection="row" gap={1} paddingLeft={2} flexShrink={0}>
          <text fg={theme.text.muted} flexShrink={0}>
            {current().icon}
          </text>
          <text fg={theme.text.base}>{current().title}</text>
        </box>
      </Show>
    </box>
  )

  return (
    <Switch>
      <Match when={store.stage === "reject"}>
        <RejectPrompt
          action={props.request.action}
          instance={props.request.id}
          onConfirm={(message) => void props.onReply({ decision: "reject", message: message || undefined })}
          onCancel={() => setStore("stage", "permission")}
        />
      </Match>
      <Match when={editableFields().length > 0}>
        <FormView
          mode="card"
          id={props.request.id}
          title={current().title || props.request.action}
          header={header()}
          fields={editableFields()}
          cancelLabel={permissionOptionLabel("reject")}
          context={
            <Show when={current().args}>
              {(args) => (
                <box paddingLeft={2} flexShrink={0}>
                  {argumentLines(args())}
                </box>
              )}
            </Show>
          }
          semantics={{
            id: "session.permission",
            label: permissionSemanticLabel(props.request.action, current().title),
          }}
          actions={[
            {
              id: "once",
              label: permissionOptionLabel("once"),
              run: (form) => {
                // Untouched arguments run as the tool sent them, also where the form would not accept them.
                if (!form.edited) return props.onReply({ decision: "once" })
                const answer = form.answer()
                if (answer) return props.onReply({ decision: "once", answer })
              },
            },
            ...(props.request.save?.length
              ? [
                  {
                    id: "always",
                    label: permissionOptionLabel("always"),
                    // The rule is saved for later calls, so it cannot also carry this call's edits.
                    untouched: true,
                    detail: permissionAlwaysLines(props.request),
                    run: () => props.onReply({ decision: "always" }),
                  },
                ]
              : []),
            { id: "reject", label: permissionOptionLabel("reject"), run: reject },
          ]}
          keepDraft={props.keepDraft}
          onSubmit={(answer) => props.onReply({ decision: "once", answer })}
          onCancel={reject}
        />
      </Match>
      <Match when={store.stage === "permission"}>
        <SessionQuestion
          title="Permission required"
          semanticLabel={permissionSemanticLabel(props.request.action, current().title)}
          instance={props.request.id}
          header={header()}
          body={(option) => (
            <Show when={option === "always"} fallback={presentationBody()}>
              <box paddingLeft={1} gap={1}>
                <For each={permissionAlwaysLines(props.request)}>
                  {(line, index) => <text fg={index() === 0 ? theme.text.muted : theme.text.base}>{line}</text>}
                </For>
              </box>
            </Show>
          )}
          options={
            props.request.save?.length
              ? {
                  once: permissionOptionLabel("once"),
                  always: permissionOptionLabel("always"),
                  reject: permissionOptionLabel("reject"),
                }
              : { once: permissionOptionLabel("once"), reject: permissionOptionLabel("reject") }
          }
          maxHeight={current().args ? dimensions().height - 10 : undefined}
          escapeKey="reject"
          fullscreen
          onSelect={(option) => {
            if (option === "reject") {
              void reject()
              return
            }
            void props.onReply({ decision: option === "always" ? option : "once" })
          }}
        />
      </Match>
    </Switch>
  )
}

export function permissionSemanticLabel(action: string, title?: string) {
  return `Permission required: ${title ?? action}`
}

function RejectPrompt(props: {
  action: string
  instance: string
  onConfirm: (message: string) => void
  onCancel: () => void
}) {
  let input: TextareaRenderable
  const enabled = useInteractivity()
  const theme = useTheme()
  const cursorStyle = useCursorStyle()
  const dimensions = useTerminalDimensions()
  const narrow = createMemo(() => dimensions().width < 80)
  Keymap.createLayer(() => ({
    mode: "base",
    commands: [
      {
        id: "app.exit",
        title: "Cancel permission rejection",
        group: "Permission",
        run(_input, event) {
          if (event?.ctrl && event.name === "c" && input.plainText) {
            input.setText("")
            return
          }
          props.onCancel()
        },
      },
      { bind: "escape", title: "Cancel permission rejection", group: "Permission", run: () => props.onCancel() },
      {
        bind: "return",
        title: "Confirm permission rejection",
        group: "Permission",
        run: () => props.onConfirm(input.plainText),
      },
    ],
  }))

  return (
    <box
      id="session.permission.reject"
      ref={SimulationSemantics.bind(() => ({
        instance: props.instance,
        role: "dialog",
        label: `Reject permission: ${props.action}`,
      }))}
      backgroundColor={theme.background.raised.base}
      border={["left"]}
      borderColor={theme.text.feedback.error.base}
      customBorderChars={SplitBorder.customBorderChars}
    >
      <box gap={1} paddingLeft={1} paddingRight={3} paddingTop={1} paddingBottom={1}>
        <box flexDirection="row" gap={1} paddingLeft={1}>
          <text fg={theme.text.feedback.error.base}>{"△"}</text>
          <text fg={theme.text.base}>Reject permission</text>
        </box>
        <box paddingLeft={1}>
          <text fg={theme.text.muted}>Tell OpenCode what to do differently</text>
        </box>
      </box>
      <box
        flexDirection={narrow() ? "column" : "row"}
        flexShrink={0}
        paddingTop={1}
        paddingLeft={2}
        paddingRight={3}
        paddingBottom={1}
        backgroundColor={theme.decrease(theme.background.raised.base)}
        justifyContent={narrow() ? "flex-start" : "space-between"}
        alignItems={narrow() ? "flex-start" : "center"}
        gap={1}
      >
        <textarea
          id="session.permission.reject.message"
          ref={(val: TextareaRenderable) => {
            input = val
            SimulationSemantics.bind(() => ({
              instance: props.instance,
              role: "textbox",
              label: "Rejection reason",
              focused: val.focused,
              disabled: false,
            }))(val)
            val.traits = { status: "REJECT" }
          }}
          focused={enabled()}
          textColor={theme.text.base}
          focusedTextColor={theme.text.base}
          cursorColor={theme.text.base}
          cursorStyle={cursorStyle()}
        />
        <box
          id="session.permission.reject.actions"
          ref={SimulationSemantics.bind(() => ({
            instance: props.instance,
            role: "group",
            label: "Rejection actions",
          }))}
          flexDirection="row"
          gap={2}
          flexShrink={0}
        >
          <box
            id="session.permission.reject.confirm"
            ref={SimulationSemantics.bind(() => ({
              instance: props.instance,
              role: "button",
              label: "Confirm rejection",
              disabled: false,
            }))}
            onMouseUp={() => props.onConfirm(input.plainText)}
          >
            <text fg={theme.text.base}>
              enter <span style={{ fg: theme.text.muted }}>confirm</span>
            </text>
          </box>
          <box
            id="session.permission.reject.cancel"
            ref={SimulationSemantics.bind(() => ({
              instance: props.instance,
              role: "button",
              label: "Cancel rejection",
              disabled: false,
            }))}
            onMouseUp={props.onCancel}
          >
            <text fg={theme.text.base}>
              esc <span style={{ fg: theme.text.muted }}>cancel</span>
            </text>
          </box>
        </box>
      </box>
    </box>
  )
}

export function SessionQuestion<const T extends Record<string, string>>(props: {
  title: string
  semanticLabel?: string
  instance: string
  id?: string
  group?: string
  choicesLabel?: string
  header?: JSX.Element
  body: JSX.Element | ((option: keyof T) => JSX.Element)
  options: T
  escapeKey?: keyof T
  fullscreen?: boolean
  /** Rows it may take before its body scrolls, at least the default of 15. */
  maxHeight?: number
  onSelect: (option: keyof T) => void
}) {
  const theme = useTheme()
  const dimensions = useTerminalDimensions()
  const keys = Object.keys(props.options) as (keyof T)[]
  const [store, setStore] = createStore({
    selected: keys[0],
    expanded: false,
  })
  const shortcuts = Keymap.useShortcuts()
  const id = () => props.id ?? "session.permission"
  const group = () => props.group ?? "Permission"
  const dismiss = () => {
    if (store.expanded) {
      setStore("expanded", false)
      return
    }
    if (props.escapeKey) props.onSelect(props.escapeKey)
  }

  Keymap.createLayer(() => ({
    mode: "base",
    commands: [
      ...(props.escapeKey
        ? [
            {
              id: "app.exit",
              title: "Reject permission",
              group: group(),
              bind: false as const,
              run: dismiss,
            },
          ]
        : []),
      ...(props.fullscreen
        ? [
            {
              id: "permission.prompt.fullscreen",
              title: "Toggle permission fullscreen",
              group: group(),
              bind: false as const,
              run: () => setStore("expanded", (value) => !value),
            },
          ]
        : []),
      ...(keys.length > 1
        ? [
            {
              bind: "left,h",
              title: "Previous option",
              group: group(),
              run: () => {
                const index = keys.indexOf(store.selected)
                setStore("selected", keys[(index - 1 + keys.length) % keys.length])
              },
            },
            {
              bind: "right,l",
              title: "Next option",
              group: group(),
              run: () => {
                const index = keys.indexOf(store.selected)
                setStore("selected", keys[(index + 1) % keys.length])
              },
            },
          ]
        : []),
      {
        bind: "return",
        title: "Select option",
        group: group(),
        run: () => props.onSelect(store.selected),
      },
      ...(props.escapeKey ? [{ bind: "escape", title: "Reject permission", group: group(), run: dismiss }] : []),
    ],
    bindings: [...(props.escapeKey ? ["app.exit"] : []), ...(props.fullscreen ? ["permission.prompt.fullscreen"] : [])],
  }))

  const hint = createMemo(() => (store.expanded ? "minimize" : "fullscreen"))
  useRenderer()

  const content = () => (
    <box
      id={id()}
      ref={SimulationSemantics.bind(() => ({
        instance: props.instance,
        role: "dialog",
        label: props.semanticLabel ?? props.title,
        expanded: store.expanded,
      }))}
      backgroundColor={theme.background.raised.base}
      border={["left"]}
      borderColor={theme.background.action.primary.focused}
      customBorderChars={SplitBorder.customBorderChars}
      {...(store.expanded
        ? { top: dimensions().height * -1 + 1, bottom: 1, left: 2, right: 2, position: "absolute" }
        : {
            top: 0,
            maxHeight: Math.max(15, props.maxHeight ?? 0),
            bottom: 0,
            left: 0,
            right: 0,
            position: "relative",
          })}
    >
      <box gap={1} paddingLeft={1} paddingRight={3} paddingTop={1} paddingBottom={1} flexGrow={1}>
        <Show
          when={props.header}
          fallback={
            <box flexDirection="row" gap={1} paddingLeft={1} flexShrink={0}>
              <text fg={theme.text.feedback.warning.base}>{"△"}</text>
              <text fg={theme.text.base}>{props.title}</text>
            </box>
          }
        >
          <box paddingLeft={1} flexShrink={0}>
            {props.header}
          </box>
        </Show>
        {typeof props.body === "function" ? props.body(store.selected) : props.body}
      </box>
      <box
        flexDirection="row"
        flexWrap="wrap"
        flexShrink={0}
        columnGap={1}
        paddingTop={1}
        paddingLeft={2}
        paddingRight={3}
        paddingBottom={1}
        backgroundColor={theme.decrease(theme.background.raised.base)}
        justifyContent="space-between"
      >
        <box
          id={`${id()}.actions`}
          ref={SimulationSemantics.bind(() => ({
            instance: props.instance,
            role: "listbox",
            label: props.choicesLabel ?? "Permission choices",
          }))}
          flexDirection="row"
          gap={1}
          flexShrink={0}
        >
          <For each={keys}>
            {(option) => (
              <box
                id={`${id()}.action.${String(option)}`}
                ref={SimulationSemantics.bind(() => ({
                  instance: props.instance,
                  role: "option",
                  label: props.options[option],
                  focused: option === store.selected,
                  selected: option === store.selected,
                  disabled: false,
                }))}
                paddingLeft={1}
                paddingRight={1}
                backgroundColor={
                  option === store.selected
                    ? theme.background.action.primary.focused
                    : theme.background.action.primary.base
                }
                onMouseMove={() => setStore("selected", option)}
                onMouseUp={() => {
                  setStore("selected", option)
                  props.onSelect(option)
                }}
              >
                <text
                  fg={option === store.selected ? theme.text.action.primary.focused : theme.text.action.primary.base}
                >
                  {props.options[option]}
                </text>
              </box>
            )}
          </For>
        </box>
        <box flexDirection="row" gap={2} flexShrink={0}>
          <Show when={props.fullscreen}>
            <text fg={theme.text.base}>
              {shortcuts.get("permission.prompt.fullscreen")} <span style={{ fg: theme.text.muted }}>{hint()}</span>
            </text>
          </Show>
          <Show when={keys.length > 1}>
            <text fg={theme.text.base}>
              {"⇆"} <span style={{ fg: theme.text.muted }}>select</span>
            </text>
          </Show>
          <text fg={theme.text.base}>
            enter <span style={{ fg: theme.text.muted }}>confirm</span>
          </text>
        </box>
      </box>
    </box>
  )

  return (
    <Show when={!store.expanded} fallback={<Portal>{content()}</Portal>}>
      {content()}
    </Show>
  )
}
