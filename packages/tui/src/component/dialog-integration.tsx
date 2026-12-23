import { ScrollBoxRenderable, TextareaRenderable } from "@opentui/core"
import { useTerminalDimensions } from "../util/terminal-dimensions"
import {
  isIntegrationNotFoundError,
  type ConnectionCredentialInfo,
  type ConnectionInfo,
  type IntegrationCommandConnectOutput,
  type IntegrationExternalMethod,
  type IntegrationInfo,
  type IntegrationOauthConnectOutput,
  type IntegrationOAuthMethod,
  type FormAnswer,
  type FormField,
  type FormFields,
  type FormValue,
  type LocationRef,
} from "@opencode/client"
import { loginCommand } from "@opencode/core/plugin/provider/claude-agent/claude/login"
import { openUrl } from "@opencode/util/open"
import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js"
import { createStore } from "solid-js/store"
import { useNewDesigns } from "../config"
import { useClipboard } from "../context/clipboard"
import { useData } from "../context/data"
import { useClient } from "../context/client"
import { Keymap } from "../context/keymap"
import { useLocation } from "../context/location"
import { useTheme } from "../context/theme"
import {
  DIALOG_INSET,
  DIALOG_LIST_INSET,
  dialogWidth,
  DialogBleed,
  DialogFooter,
  DialogHeader,
  DialogLayout,
  useDialog,
} from "../ui/dialog"
import { DialogAlert } from "../ui/dialog-alert"
import { DialogPrompt } from "../ui/dialog-prompt"
import { DialogSelect } from "../ui/dialog-select"
import { Link } from "../ui/link"
import { useToast } from "../ui/toast"
import { errorMessage } from "../util/error"
import { Locale } from "../util/locale"
import {
  formInitialValues,
  formLabel,
  formRows,
  formSelected,
  formToggleMultiselect,
  formValidateValue,
  type FormAnswerField,
} from "../util/form"

const CLAUDE = "claude-agent"
const INTEGRATION_PRIORITY: Record<string, number> = {
  opencode: 0,
  "opencode-go": 1,
  "google-ai-plan": 2,
  openai: 3,
  anthropic: 4,
  [CLAUDE]: 5,
  "github-copilot": 6,
  google: 7,
}

// Claude Agent is its own integration and provider. Anthropic's row offers its sign-in and lists its account, since
// that is where people look for a Claude subscription.
const LISTED_UNDER: Record<string, string> = { [CLAUDE]: "anthropic" }

type ConnectMethod = Exclude<IntegrationInfo["methods"][number], { type: "env" }>
type ConnectChoice = { integration: IntegrationInfo; method: ConnectMethod }
type IntegrationAttempt = IntegrationOauthConnectOutput["data"]
type CommandAttempt = IntegrationCommandConnectOutput["data"]
type OnIntegrationConnected = (integrationID?: string) => void
const CANCELLED = Symbol("cancelled")
const CUSTOM = Symbol("custom")
const OPEN = Symbol("open")
const SUBMIT = Symbol("submit")
// Device-flow codes such as "R283-GOUEO"; when present they are copied instead of the URL.
const OAUTH_CODE = /[A-Z0-9]{4}-[A-Z0-9]{4,5}/

// OpenCode Go connects through OpenCode, so it's only listed for people who already saved a Go key.
export function integrationOptions(list: IntegrationInfo[]) {
  return list
    .filter((integration) => integration.id !== "opencode-go" || credentialConnections(integration).length > 0)
    .filter((integration) => !list.some((item) => item.id === LISTED_UNDER[integration.id]))
    .toSorted(
      (a, b) =>
        (INTEGRATION_PRIORITY[a.id] ?? 99) - (INTEGRATION_PRIORITY[b.id] ?? 99) ||
        a.name.localeCompare(b.name) ||
        a.id.localeCompare(b.id),
    )
}

/** The integration and the ones listed under it, whose sign-ins and accounts its row offers. */
export function integrationMembers(integration: IntegrationInfo, list: IntegrationInfo[]) {
  return [integration, ...list.filter((item) => LISTED_UNDER[item.id] === integration.id)]
}

export function connectChoices(members: IntegrationInfo[]): ConnectChoice[] {
  return members
    .flatMap((integration) => connectMethods(integration).map((method) => ({ integration, method })))
    .toSorted((a, b) => Number(a.method.type === "key") - Number(b.method.type === "key"))
}

export function connectMethods(integration: IntegrationInfo): ConnectMethod[] {
  return integration.methods
    .filter((method): method is ConnectMethod => method.type !== "env")
    .toSorted((a, b) => Number(a.type === "key") - Number(b.type === "key"))
}

export function credentialConnections(integration: IntegrationInfo) {
  return integration.connections.filter(
    (connection): connection is Extract<ConnectionInfo, { type: "credential" }> => connection.type === "credential",
  )
}

// A count keeps several long labels from squeezing the integration name off the row.
export function connectionSummary(integration: Pick<IntegrationInfo, "connections">) {
  const connections = integration.connections
  if (connections.length > 1) return `${connections.length} connections`
  const connection = connections[0]
  if (!connection) return ""
  return connection.type === "credential" ? connection.label : `$${connection.name}`
}

export function DialogIntegration(
  props: { onConnected?: OnIntegrationConnected; integrationID?: string; autoConnect?: boolean } = {},
) {
  const data = useData()
  const currentLocation = useLocation()
  const dialog = useDialog()
  const theme = useTheme().surface("dialog")
  const location = currentLocation.ref ?? data.location.default()
  // The MCP dialog signs its servers in through `integrationID`; the connect menu leaves them to it.
  const list = createMemo(() => data.location.integration.list(location) ?? [])
  const integrations = createMemo(() =>
    integrationOptions(list()).filter((integration) =>
      props.integrationID === undefined
        ? integration.metadata?.source !== "mcp"
        : integration.id === props.integrationID,
    ),
  )

  createEffect(() => {
    if (!props.autoConnect) return
    const integration = integrations()[0]
    if (!integration) return
    const members = integrationMembers(integration, list())
    const choices = connectChoices(members)
    if (members.some((member) => credentialConnections(member).length)) {
      manageConnections(members, choices, location, dialog, props.onConnected)
      return
    }
    selectMethod(integration, choices, location, dialog, props.onConnected)
  })

  const options = createMemo(() => {
    return integrations().map((integration) => {
      const members = integrationMembers(integration, list())
      const choices = connectChoices(members)
      const credentials = members.flatMap(credentialConnections)
      const connections = members.flatMap((member) => member.connections)
      let category = "Services"
      if (integration.id in INTEGRATION_PRIORITY) category = "Popular"
      // The integration's own status covers a sign-in nobody has made yet, which has no connection to carry one.
      const status = members
        .map((member) => member.connections[0]?.status ?? member.experimental?.status)
        .find((status) => status !== undefined)
      return {
        title: integration.name,
        value: integration.id,
        // Matches the ID too, so "google" finds the Google integration that shows as "Gemini API key", and what is
        // listed under the row, so "claude" finds Anthropic.
        searchText: [integration.id, ...members.slice(1).flatMap((member) => [member.id, member.name])].join(" "),
        description: choices.length === 0 ? "Environment only" : undefined,
        footer: status ? "Sign in required →" : connectionSummary({ connections }) || undefined,
        footerColor: status ? theme.text.feedback.warning.base : undefined,
        category,
        disabled: choices.length === 0 && credentials.length === 0,
        gutter:
          connections.length > 0 && !status ? () => <text fg={theme.text.feedback.success.base}>✓</text> : undefined,
        onSelect: () => {
          if (credentials.length) return manageConnections(members, choices, location, dialog, props.onConnected)
          return selectMethod(integration, choices, location, dialog, props.onConnected)
        },
      }
    })
  })

  return (
    <DialogSelect
      title="Connect an integration"
      options={options()}
      emptyView={
        <box paddingLeft={DIALOG_LIST_INSET} paddingRight={DIALOG_LIST_INSET}>
          <text fg={theme.text.muted}>No integrations available</text>
        </box>
      }
      noMatchView={
        <box paddingLeft={DIALOG_LIST_INSET} paddingRight={DIALOG_LIST_INSET}>
          <text fg={theme.text.muted}>No integrations found</text>
        </box>
      }
    />
  )
}

function manageConnections(
  members: IntegrationInfo[],
  choices: ConnectChoice[],
  location: LocationRef,
  dialog: ReturnType<typeof useDialog>,
  onConnected?: OnIntegrationConnected,
) {
  dialog.replace(() => {
    const data = useData()
    const client = useClient()
    const toast = useToast()
    const theme = useTheme().surface("dialog")
    const shortcuts = Keymap.useShortcuts()
    const newDesigns = useNewDesigns()
    const [deleting, setDeleting] = createSignal<string>()
    const integration = members[0]
    const current = createMemo(() => {
      const list = data.location.integration.list(location) ?? []
      return members.map((member) => list.find((item) => item.id === member.id) ?? member)
    })
    const credentials = createMemo(() =>
      current().flatMap((member) => credentialConnections(member).map((connection) => ({ member, connection }))),
    )
    // Each member has its own active account: an API key and a Claude Agent login are both in use.
    const active = createMemo(() =>
      current().flatMap((member) =>
        credentialConnections(member)
          .slice(0, 1)
          .map((connection) => connection.id),
      ),
    )
    // An identity has one sign-in: once it is signed in, another account would only sign in again, and its label
    // belongs to everything that uses the identity.
    const identity = (id: string | undefined) =>
      credentials().find((item) => item.connection.id === id)?.connection.experimental?.identity
    const adding = createMemo(
      () => choices.length > 0 && !credentials().some((item) => item.connection.experimental?.identity),
    )
    const [selected, setSelected] = createSignal(adding() ? "add" : credentials()[0]?.connection.id)

    return (
      <DialogSelect
        title={integration.name}
        focusCurrent={false}
        preserveSelection
        onMove={(option) => {
          setSelected(option.value)
          setDeleting(undefined)
        }}
        options={[
          ...(adding()
            ? [
                {
                  title: "Add account",
                  value: "add",
                  onSelect: () => selectMethod(integration, choices, location, dialog, onConnected),
                },
              ]
            : []),
          ...credentials()
            .toSorted(
              (a, b) =>
                a.connection.label.localeCompare(b.connection.label) || a.connection.id.localeCompare(b.connection.id),
            )
            .map(({ member, connection }) => {
              const confirming = deleting() === connection.id
              return {
                // A shared identity's sign-in belongs to every provider and MCP server that uses it.
                title: confirming
                  ? connection.experimental?.identity
                    ? `Press ${shortcuts.get("dialog.integration.delete")} again to sign out of ${connection.experimental.identity}`
                    : `Press ${shortcuts.get("dialog.integration.delete")} again to confirm`
                  : connection.label,
                value: connection.id,
                footer: connection.status ? "Sign in required →" : undefined,
                footerColor: connection.status ? theme.text.feedback.warning.base : undefined,
                category: "Connected accounts",
                current: active().includes(connection.id),
                bg: confirming ? theme.background.action.destructive.focused : undefined,
                fg: confirming ? theme.text.action.destructive.focused : undefined,
                onSelect: () => {
                  if (connection.status && member.id === CLAUDE) {
                    const method = member.methods.find((method) => method.type === "external")
                    if (method) return void beginExternal(member, method, location, dialog, onConnected, connection)
                  }
                  if (connection.status?.url) return void openUrl(connection.status.url).catch(toast.error)
                  if (connection.status)
                    return selectMethod(
                      integration,
                      choices.filter((choice) => choice.integration.id === member.id),
                      location,
                      dialog,
                      onConnected,
                    )
                  if (active().includes(connection.id)) return
                  void client.api.credential.activate({ credentialID: connection.id }).catch(toast.error)
                },
              }
            }),
        ]}
        actions={[
          {
            command: "dialog.integration.retry",
            title: "sign in",
            bind: "right",
            hidden: !credentials().some(
              ({ member, connection }) => member.id === CLAUDE && connection.id === selected() && connection.status,
            ),
            onTrigger: (option) => option.onSelect?.(dialog),
          },
          {
            command: "dialog.integration.rename",
            title: "rename",
            hidden: selected() === "add" || identity(selected()) !== undefined,
            disabled: (option) => !option || option.value === "add" || identity(option.value) !== undefined,
            onTrigger: (option) => {
              dialog.replace(() => (
                <DialogPrompt
                  title="Rename account"
                  placeholder="Account name"
                  value={credentials().find((item) => item.connection.id === option.value)?.connection.label}
                  onConfirm={(value) => {
                    const label = value.trim()
                    if (!label) return
                    void client.api.credential
                      .update({ credentialID: option.value, label })
                      .then(() => manageConnections(members, choices, location, dialog, onConnected))
                      .catch(toast.error)
                  }}
                />
              ))
            },
          },
          {
            command: "dialog.integration.delete",
            title: newDesigns() ? "remove account" : "delete",
            hidden: selected() === "add",
            disabled: (option) => !option || option.value === "add",
            onTrigger: (option) => {
              if (deleting() !== option.value) return setDeleting(option.value)
              const final = credentials().length === 1
              const signedOut = identity(option.value)
              void client.api.credential
                .remove({ credentialID: option.value })
                .then(() => {
                  setDeleting(undefined)
                  if (!final) return
                  toast.show({
                    variant: "success",
                    message: signedOut ? `Signed out of ${signedOut} everywhere` : `Disconnected ${integration.name}`,
                  })
                  dialog.clear()
                })
                .catch((error) => {
                  setDeleting(undefined)
                  toast.error(error)
                })
            },
          },
        ]}
      />
    )
  })
}

function selectMethod(
  integration: IntegrationInfo,
  choices: ConnectChoice[],
  location: LocationRef,
  dialog: ReturnType<typeof useDialog>,
  onConnected?: OnIntegrationConnected,
) {
  if (choices.length === 1) return openMethod(choices[0].integration, choices[0].method, location, dialog, onConnected)
  dialog.replace(() => {
    const newDesigns = useNewDesigns()
    return (
      <DialogSelect
        title={`Connect ${integration.name}`}
        renderFilter={!newDesigns()}
        options={choices.map((choice) => ({
          title: choice.method.type === "key" ? (choice.method.label ?? "API key") : choice.method.label,
          value: choice.method.type === "key" ? "key" : choice.method.id,
          onSelect: () => openMethod(choice.integration, choice.method, location, dialog, onConnected),
        }))}
      />
    )
  })
}

function openMethod(
  integration: IntegrationInfo,
  method: ConnectMethod,
  location: LocationRef,
  dialog: ReturnType<typeof useDialog>,
  onConnected?: OnIntegrationConnected,
) {
  if (method.type === "key") {
    void beginKey(integration, method, location, dialog, onConnected)
    return
  }
  if (method.type === "command") {
    dialog.replace(() => (
      <CommandStarting integration={integration} method={method} location={location} onConnected={onConnected} />
    ))
    return
  }
  if (method.type === "external") {
    void beginExternal(integration, method, location, dialog, onConnected)
    return
  }
  void beginOAuth(integration, method, location, dialog, onConnected)
}

async function beginExternal(
  integration: IntegrationInfo,
  method: IntegrationExternalMethod,
  location: LocationRef,
  dialog: ReturnType<typeof useDialog>,
  onConnected?: OnIntegrationConnected,
  account?: ConnectionCredentialInfo,
) {
  const answer = method.form ? await formAnswer(dialog, method.label, method.form) : undefined
  if (answer === null) return
  dialog.replace(() => (
    <ExternalStarting
      integration={integration}
      method={method}
      location={location}
      answer={answer}
      onConnected={onConnected}
      account={account}
    />
  ))
}

function ExternalStarting(props: {
  integration: IntegrationInfo
  method: IntegrationExternalMethod
  location: LocationRef
  answer?: FormAnswer
  onConnected?: OnIntegrationConnected
  account?: ConnectionCredentialInfo
}) {
  const data = useData()
  const dialog = useDialog()
  const client = useClient()
  const toast = useToast()
  let credentialID = props.account?.id
  let pending: Set<string> | undefined
  const confirm = (updated?: IntegrationInfo) => {
    // The POST returns no ID. Don't let a later account change resolve an ambiguous first read.
    const before = pending
    if (before && credentialID === undefined && updated) {
      const added = credentialConnections(updated).filter((item) => item.method === "external" && !before.has(item.id))
      if (added.length !== 1) return
      credentialID = added[0].id
    }
    const active = updated?.connections[0]
    if (active?.type !== "credential" || active.method !== "external" || active.id !== credentialID) {
      if (updated && !credentialConnections(updated).some((item) => item.id === credentialID)) return
      throw new Error("Could not confirm the Claude Code login.")
    }
    if (active.status) {
      pending = undefined
      throw new Error(active.status.message)
    }
    return active
  }
  const connect = async (signal?: AbortSignal) => {
    if (!pending) {
      let before: Set<string> | undefined
      if (signal && !credentialID) {
        const current = data.location.integration.list(props.location)?.find((item) => item.id === CLAUDE)
        if (!current) throw new Error("Could not confirm the Claude Code login.")
        before = new Set(credentialConnections(current).map((item) => item.id))
      }
      const answer = credentialID ? { ...props.answer, credentialID } : props.answer
      await client.api.integration.connect.external(
        {
          integrationID: props.integration.id,
          location: locationQuery(props.location),
          methodID: props.method.id,
          ...(answer ? { answer } : {}),
        },
        { signal },
      )
      pending = before
    }
    if (signal?.aborted) return
    await connected(
      props.integration,
      props.location,
      data,
      dialog,
      toast,
      props.onConnected,
      signal && { signal, confirm },
    )
  }
  if (props.integration.id === CLAUDE)
    return (
      <ClaudeSetup
        method={props.method}
        metadata={props.integration.metadata}
        problem={props.account?.status}
        connect={connect}
      />
    )

  onMount(() => {
    void connect().catch((cause) => {
      toast.show({ variant: "error", message: errorMessage(cause) })
      dialog.clear()
    })
  })
  return <OAuthView title={props.method.label} message="Connecting…" />
}

function ClaudeSetup(props: {
  method: IntegrationExternalMethod
  metadata?: IntegrationInfo["metadata"]
  problem?: ConnectionInfo["status"]
  connect: (signal: AbortSignal) => Promise<void>
}) {
  const theme = useTheme().surface("dialog")
  const dialog = useDialog()
  onMount(() => dialog.setFit(true))
  const clipboard = useClipboard()
  const toast = useToast()
  const controller = new AbortController()
  onCleanup(() => controller.abort())
  const dir = props.metadata?.configDir
  const command = loginCommand(typeof dir === "string" ? dir : undefined, props.metadata?.shell === "powershell")
  // Older servers save immediately, before checking Claude Code.
  const supported = props.method.form?.some(
    (field) => field.type === "string" && field.hidden && field.key === "credentialID",
  )
  const [message, setMessage] = createSignal(props.problem?.message)
  const [checking, setChecking] = createSignal(false)
  const check = () => {
    if (!supported || checking()) return
    setChecking(true)
    void props.connect(controller.signal).catch((cause) => {
      if (controller.signal.aborted) return
      setMessage(errorMessage(cause))
      setChecking(false)
    })
  }
  const copy = () => {
    clipboard
      .write(command)
      .then(() => toast.show({ message: "Copied to clipboard", variant: "info" }))
      .catch(toast.error)
  }

  Keymap.createLayer(() => ({
    mode: "modal",
    commands: [
      { bind: "return", title: "Check Claude Code", group: "Dialog", run: check },
      { bind: "right", title: "Check Claude Code", group: "Dialog", run: check },
      { bind: "c", title: "Copy login command", group: "Dialog", run: copy },
    ],
  }))
  return (
    <DialogLayout
      header={<DialogHeader title={props.method.label} />}
      footer={{
        actions: {
          secondary: [{ key: "c", title: "copy command", onTrigger: copy }],
          primary:
            supported && !checking()
              ? [{ key: "enter", title: message() ? "Check again" : "Connect", onTrigger: check }]
              : [],
        },
      }}
    >
      <box gap={1}>
        <text fg={theme.text.muted}>
          Claude Agent uses your Claude Code login. Sign in from a terminal on the machine running OpenCode.
        </text>
        <Link href={props.problem?.url ?? "https://code.claude.com/docs/en/setup"} fg={theme.markdown.link}>
          Install Claude Code
        </Link>
        <text fg={theme.text.base} onMouseUp={copy}>
          {command}
        </text>
        <Show when={checking() || message()}>
          <text fg={checking() ? theme.text.muted : theme.text.feedback.warning.base}>
            {checking() ? "Checking Claude Code…" : message()}
          </text>
        </Show>
        <Show when={!supported}>
          <text fg={theme.text.feedback.warning.base}>
            Update the OpenCode server to verify your Claude Code login.
          </text>
        </Show>
      </box>
    </DialogLayout>
  )
}

async function beginKey(
  integration: IntegrationInfo,
  method: Extract<ConnectMethod, { type: "key" }>,
  location: LocationRef,
  dialog: ReturnType<typeof useDialog>,
  onConnected?: OnIntegrationConnected,
) {
  const answer = method.form
    ? await formAnswer(dialog, method.label ?? `Connect ${integration.name}`, method.form)
    : undefined
  if (answer === null) return
  dialog.replace(() => (
    <KeyMethod
      integration={integration}
      method={method}
      location={location}
      answer={answer}
      onConnected={onConnected}
    />
  ))
}

function CommandStarting(props: {
  integration: IntegrationInfo
  method: Extract<ConnectMethod, { type: "command" }>
  location: LocationRef
  onConnected?: OnIntegrationConnected
}) {
  const dialog = useDialog()
  const client = useClient()
  const toast = useToast()
  let closed = false
  let handedOff = false

  onMount(() => {
    void client.api.integration.command
      .connect({
        integrationID: props.integration.id,
        methodID: props.method.id,
        location: locationQuery(props.location),
      })
      .then((result) => {
        if (closed) {
          void client.api.integration.command.cancel({
            integrationID: props.integration.id,
            attemptID: result.data.attemptID,
            location: locationQuery(props.location),
          })
          return
        }
        handedOff = true
        dialog.replace(() => (
          <CommandPending
            integration={props.integration}
            title={props.method.label}
            attempt={result.data}
            location={props.location}
            onConnected={props.onConnected}
          />
        ))
      })
      .catch((cause) => {
        if (closed) return
        toast.show({ variant: "error", message: errorMessage(cause) })
        dialog.clear()
      })
  })
  onCleanup(() => {
    if (!handedOff) closed = true
  })

  return <CommandView title={props.method.label} output="" message="Starting command…" />
}

function CommandPending(props: {
  integration: IntegrationInfo
  title: string
  attempt: CommandAttempt
  location: LocationRef
  onConnected?: OnIntegrationConnected
}) {
  const data = useData()
  const dialog = useDialog()
  const client = useClient()
  const toast = useToast()
  const [output, setOutput] = createSignal("")
  let timer: ReturnType<typeof setTimeout> | undefined
  let settled = false
  let disposed = false

  const poll = () => {
    void client.api.integration.command
      .status({
        integrationID: props.integration.id,
        attemptID: props.attempt.attemptID,
        location: locationQuery(props.location),
      })
      .then((result) => {
        if (disposed) return
        const status = result.data
        if (status.status === "pending") {
          setOutput(status.message ?? "")
          timer = setTimeout(poll, 500)
          return
        }
        settled = true
        if (status.status === "complete") {
          void connected(props.integration, props.location, data, dialog, toast, props.onConnected)
          return
        }
        toast.show({
          variant: "error",
          message: status.status === "failed" ? status.message : "Authentication expired",
        })
        dialog.clear()
      })
      .catch((cause) => {
        if (disposed) return
        if (isIntegrationNotFoundError(cause) && Date.now() < props.attempt.time.expires) {
          timer = setTimeout(poll, 500)
          return
        }
        toast.show({ variant: "error", message: errorMessage(cause) })
        dialog.clear()
      })
  }

  onMount(poll)
  onCleanup(() => {
    disposed = true
    if (timer) clearTimeout(timer)
    if (settled) return
    void client.api.integration.command.cancel({
      integrationID: props.integration.id,
      attemptID: props.attempt.attemptID,
      location: locationQuery(props.location),
    })
  })

  return <CommandView title={props.title} output={output()} message="Waiting for command to finish…" />
}

function CommandView(props: { title: string; output: string; message: string }) {
  const dialog = useDialog()
  const theme = useTheme().surface("dialog")
  const overlayTheme = useTheme()
  onMount(() => dialog.setSize("large"))
  return (
    <DialogLayout header={<DialogHeader title={props.title} closeLabel="esc close" />}>
      <box gap={1}>
        <DialogBleed>
          <box
            backgroundColor={overlayTheme.background.raised.high}
            paddingLeft={DIALOG_INSET}
            paddingRight={DIALOG_INSET}
            paddingTop={1}
            paddingBottom={1}
          >
            <text fg={overlayTheme.text.base}>{props.output.trim()}</text>
          </box>
        </DialogBleed>
        <text fg={theme.text.muted}>{props.message}</text>
      </box>
    </DialogLayout>
  )
}

function KeyMethod(props: {
  integration: IntegrationInfo
  method: Extract<ConnectMethod, { type: "key" }>
  location: LocationRef
  answer?: FormAnswer
  onConnected?: OnIntegrationConnected
}) {
  const data = useData()
  const dialog = useDialog()
  const client = useClient()
  const toast = useToast()
  const theme = useTheme().surface("dialog")
  const [error, setError] = createSignal<string>()

  return (
    <DialogPrompt
      title={props.method.label ?? `Connect ${props.integration.name}`}
      placeholder="API key"
      onConfirm={(key) => {
        if (!key) return
        void client.api.integration.connect
          .key({
            integrationID: props.integration.id,
            location: locationQuery(props.location),
            key,
            ...(props.answer ? { answer: props.answer } : {}),
          })
          .then(() => connected(props.integration, props.location, data, dialog, toast, props.onConnected))
          .catch((cause) => setError(errorMessage(cause)))
      }}
      description={() => (
        <Show when={error()}>{(value) => <text fg={theme.text.feedback.error.base}>{value()}</text>}</Show>
      )}
    />
  )
}

async function beginOAuth(
  integration: IntegrationInfo,
  method: IntegrationOAuthMethod,
  location: LocationRef,
  dialog: ReturnType<typeof useDialog>,
  onConnected?: OnIntegrationConnected,
) {
  const answer = method.form ? await formAnswer(dialog, method.label, method.form) : undefined
  if (answer === null) return
  dialog.replace(() => (
    <OAuthStarting
      integration={integration}
      method={method}
      location={location}
      answer={answer}
      onConnected={onConnected}
    />
  ))
}

function OAuthStarting(props: {
  integration: IntegrationInfo
  method: IntegrationOAuthMethod
  location: LocationRef
  answer?: FormAnswer
  onConnected?: OnIntegrationConnected
}) {
  const dialog = useDialog()
  const client = useClient()
  const toast = useToast()
  let closed = false
  let handedOff = false

  onMount(() => {
    void client.api.integration.oauth
      .connect({
        integrationID: props.integration.id,
        location: locationQuery(props.location),
        methodID: props.method.id,
        ...(props.answer ? { answer: props.answer } : {}),
      })
      .then((result) => {
        if (closed) {
          void client.api.integration.oauth.cancel({
            integrationID: props.integration.id,
            attemptID: result.data.attemptID,
            location: locationQuery(props.location),
          })
          return
        }
        handedOff = true
        if (result.data.mode === "code") {
          dialog.replace(() => (
            <OAuthCode
              integration={props.integration}
              title={props.method.label}
              attempt={result.data}
              location={props.location}
              onConnected={props.onConnected}
            />
          ))
          return
        }
        dialog.replace(() => (
          <OAuthAuto
            integration={props.integration}
            title={props.method.label}
            attempt={result.data}
            location={props.location}
            onConnected={props.onConnected}
          />
        ))
      })
      .catch((cause) => {
        if (closed) return
        toast.show({ variant: "error", message: errorMessage(cause) })
        dialog.clear()
      })
  })
  onCleanup(() => {
    if (!handedOff) closed = true
  })

  return <OAuthView title={props.method.label} message="Starting authorization…" />
}

// The authorize link gets at most two rows, broken where a URL would wrap, with the second truncated when the URL is
// longer. The copy, open and hyperlink actions keep the full URL.
function LinkRows(props: { url: string }) {
  const theme = useTheme().surface("dialog")
  const dimensions = useTerminalDimensions()
  const rows = createMemo(() => {
    const width = Math.min(dialogWidth("medium"), dimensions().width - 2) - DIALOG_INSET * 2
    if (Locale.takeWidth(props.url, width) === props.url) return [props.url]
    const head = props.url.slice(0, width)
    const cut = Math.max(head.lastIndexOf("/"), head.lastIndexOf("?"), head.lastIndexOf("&"))
    const at = cut > 0 && cut < width ? cut + 1 : width
    return [props.url.slice(0, at), Locale.truncateWidth(props.url.slice(at), width)]
  })
  return (
    <box>
      <For each={rows()}>
        {(row) => (
          <Link href={props.url} fg={theme.markdown.link} wrapMode="none">
            {row}
          </Link>
        )}
      </For>
    </box>
  )
}

function OAuthAuto(props: {
  integration: IntegrationInfo
  title: string
  attempt: IntegrationAttempt
  location: LocationRef
  onConnected?: OnIntegrationConnected
}) {
  const data = useData()
  const dialog = useDialog()
  const client = useClient()
  const toast = useToast()
  const clipboard = useClipboard()
  const newDesigns = useNewDesigns()
  const theme = useTheme().surface("dialog")
  let timer: ReturnType<typeof setTimeout> | undefined
  let settled = false
  let disposed = false

  const open = () => {
    openUrl(props.attempt.url).catch(() =>
      toast.show({
        message: "Could not open the browser. Copy the URL and continue manually.",
        variant: "error",
      }),
    )
  }

  const copy = () => {
    const value = props.attempt.instructions.match(OAUTH_CODE)?.[0] ?? props.attempt.url
    clipboard
      .write(value)
      .then(() => toast.show({ message: "Copied to clipboard", variant: "info" }))
      .catch(toast.error)
  }

  const [error, setError] = createSignal<string>()
  const paste = (value: string) => {
    if (!value.trim()) return open()
    setError(undefined)
    void client.api.integration.oauth
      .complete({
        integrationID: props.integration.id,
        attemptID: props.attempt.attemptID,
        location: locationQuery(props.location),
        code: value,
      })
      .catch((cause) => setError(errorMessage(cause)))
  }

  Keymap.createLayer(() => ({
    mode: "modal",
    // The paste prompt owns typing and Enter.
    enabled: !props.attempt.paste,
    commands: [
      { bind: newDesigns() ? "return" : "o", title: "Open authorization URL", group: "Dialog", run: open },
      { bind: "c", title: "Copy authorization details", group: "Dialog", run: copy },
    ],
  }))

  const poll = () => {
    void client.api.integration.oauth
      .status({
        integrationID: props.integration.id,
        attemptID: props.attempt.attemptID,
        location: locationQuery(props.location),
      })
      .then((result) => {
        if (disposed) return
        const status = result.data
        if (status.status === "pending") {
          timer = setTimeout(poll, 500)
          return
        }
        settled = true
        if (status.status === "complete") {
          void connected(props.integration, props.location, data, dialog, toast, props.onConnected)
          return
        }
        toast.show({ variant: "error", message: status.status === "failed" ? status.message : "Authorization expired" })
        dialog.clear()
      })
      .catch((cause) => {
        if (disposed) return
        // The attempt outlives its integration's registration, which is missing while plugins load or reload.
        if (isIntegrationNotFoundError(cause) && Date.now() < props.attempt.time.expires) {
          timer = setTimeout(poll, 500)
          return
        }
        // A failed status check doesn't end the attempt, so closing still cancels it.
        toast.show({ variant: "error", message: errorMessage(cause) })
        dialog.clear()
      })
  }

  onMount(() => {
    dialog.setFit(true)
    poll()
  })
  onCleanup(() => {
    disposed = true
    if (timer) clearTimeout(timer)
    if (settled) return
    void client.api.integration.oauth.cancel({
      integrationID: props.integration.id,
      attemptID: props.attempt.attemptID,
      location: locationQuery(props.location),
    })
  })

  return (
    <Show
      when={props.attempt.paste}
      fallback={
        <OAuthView
          title={props.title}
          url={props.attempt.url}
          instructions={props.attempt.instructions}
          notice={props.attempt.notice}
          message="Waiting for authorization…"
          onCopy={copy}
          onOpen={open}
        />
      }
    >
      <DialogPrompt
        title={props.title}
        placeholder="Redirect URL"
        onConfirm={paste}
        actions={[
          {
            title: "copy link",
            command: "dialog.integration.copy",
            commandTitle: "Copy authorization link",
            onTrigger: copy,
          },
        ]}
        description={() => (
          <box gap={1}>
            <text fg={theme.text.muted}>{props.attempt.instructions}</text>
            <Show when={props.attempt.notice}>{(notice) => <text fg={theme.text.muted}>{notice()}</text>}</Show>
            <LinkRows url={props.attempt.url} />
            <text fg={theme.text.muted}>
              Waiting for authorization… Press enter to open the link. If the browser can't reach this machine, paste
              the URL it was redirected to.
            </text>
            <Show when={error()}>{(value) => <text fg={theme.text.feedback.error.base}>{value()}</text>}</Show>
          </box>
        )}
      />
    </Show>
  )
}

function OAuthCode(props: {
  integration: IntegrationInfo
  title: string
  attempt: IntegrationAttempt
  location: LocationRef
  onConnected?: OnIntegrationConnected
}) {
  const data = useData()
  const dialog = useDialog()
  const client = useClient()
  const toast = useToast()
  const theme = useTheme().surface("dialog")
  const [error, setError] = createSignal<string>()
  let settled = false

  onMount(() => dialog.setFit(true))

  onCleanup(() => {
    if (settled) return
    void client.api.integration.oauth.cancel({
      integrationID: props.integration.id,
      attemptID: props.attempt.attemptID,
      location: locationQuery(props.location),
    })
  })

  return (
    <DialogPrompt
      title={props.title}
      placeholder="Authorization code"
      onConfirm={(code) => {
        if (!code) return
        void client.api.integration.oauth
          .complete({
            integrationID: props.integration.id,
            attemptID: props.attempt.attemptID,
            location: locationQuery(props.location),
            code,
          })
          .then(() => {
            settled = true
            return connected(props.integration, props.location, data, dialog, toast, props.onConnected)
          })
          .catch((cause) => setError(errorMessage(cause)))
      }}
      description={() => (
        <box gap={1}>
          <text fg={theme.text.muted}>{props.attempt.instructions}</text>
          <Show when={props.attempt.notice}>{(notice) => <text fg={theme.text.muted}>{notice()}</text>}</Show>
          <LinkRows url={props.attempt.url} />
          <Show when={error()}>{(value) => <text fg={theme.text.feedback.error.base}>{value()}</text>}</Show>
        </box>
      )}
    />
  )
}

function OAuthView(props: {
  title: string
  url?: string
  instructions?: string
  notice?: string
  message: string
  onCopy?: () => void
  onOpen?: () => void
}) {
  const theme = useTheme().surface("dialog")
  return (
    <DialogLayout
      header={<DialogHeader title={props.title} />}
      footer={{
        actions: {
          primary: [
            ...(props.onCopy
              ? [
                  {
                    title: props.instructions?.match(OAUTH_CODE) ? "copy code" : "copy link",
                    key: "c",
                    onTrigger: props.onCopy,
                  },
                ]
              : []),
            ...(props.onOpen ? [{ title: "open link", key: "enter", onTrigger: props.onOpen }] : []),
          ],
        },
      }}
      legacyFooter={
        <DialogFooter
          actions={{
            secondary: [
              ...(props.onOpen ? [{ title: "open", key: "o" }] : []),
              ...(props.onCopy ? [{ title: "copy", key: "c" }] : []),
            ],
          }}
        />
      }
    >
      <box gap={1}>
        <Show when={props.url}>
          {(url) => (
            <box gap={1}>
              <LinkRows url={url()} />
              <Show when={props.instructions}>
                {(instructions) => <text fg={theme.text.muted}>{instructions()}</text>}
              </Show>
              <Show when={props.notice}>{(notice) => <text fg={theme.text.muted}>{notice()}</text>}</Show>
            </box>
          )}
        </Show>
        <text fg={theme.text.muted}>{props.message}</text>
      </box>
    </DialogLayout>
  )
}

async function formAnswer(dialog: ReturnType<typeof useDialog>, title: string, fields: FormFields) {
  const answer: FormAnswer = {}
  for (const field of fields) {
    if (!active(field, answer)) continue
    const value = field.type !== "external" && field.hidden ? field.default : await fieldAnswer(dialog, title, field)
    if (value === CANCELLED) return null
    if (value !== undefined) answer[field.key] = value
  }
  return answer
}

function active(field: FormField, answer: FormAnswer) {
  if (field.type === "external" || !field.when) return true
  return field.when.every((when) => {
    const value = answer[when.key]
    if (value === undefined) return false
    const hit = Array.isArray(value) ? value.includes(String(when.value)) : value === when.value
    return when.op === "eq" ? hit : !hit
  })
}

function fieldAnswer(
  dialog: ReturnType<typeof useDialog>,
  title: string,
  field: FormField,
): Promise<FormValue | undefined | typeof CANCELLED> {
  if (field.type === "external") return externalAnswer(dialog, title, field)
  if (field.type === "multiselect") return multiselectAnswer(dialog, title, field)
  if (field.type === "boolean" || (field.type === "string" && field.options)) {
    return selectAnswer(dialog, title, field)
  }
  return textAnswer(dialog, title, field)
}

async function selectAnswer(
  dialog: ReturnType<typeof useDialog>,
  title: string,
  field: Extract<FormAnswerField, { type: "boolean" | "string" }>,
): Promise<FormValue | undefined | typeof CANCELLED> {
  if (field.type === "string" && field.custom)
    return new Promise((resolve) => {
      dialog.replace(
        () => <StringChoiceField field={field} onSubmit={resolve} />,
        () => resolve(CANCELLED),
      )
    })
  const options =
    field.type === "boolean"
      ? field.default === false
        ? [
            { title: "No", value: false as FormValue },
            { title: "Yes", value: true as FormValue },
          ]
        : [
            { title: "Yes", value: true as FormValue },
            { title: "No", value: false as FormValue },
          ]
      : (field.options ?? []).map((option) => ({
          title: option.label,
          value: option.value as FormValue,
          description: option.description,
        }))
  return new Promise<FormValue | undefined | typeof CANCELLED>((resolve) => {
    dialog.replace(
      () => (
        <DialogSelect<FormValue | undefined>
          title={formLabel(field) || title}
          options={[...options, ...(!field.required ? [{ title: "Skip", value: undefined }] : [])]}
          current={field.type === "string" ? field.default : undefined}
          onSelect={(option) => resolve(option.value)}
        />
      ),
      () => resolve(CANCELLED),
    )
  })
}

function StringChoiceField(props: {
  field: Extract<FormAnswerField, { type: "string" }>
  onSubmit: (value: string | undefined) => void
}) {
  const dialog = useDialog()
  const theme = useTheme().surface("dialog")
  const dimensions = useTerminalDimensions()
  const rows = formRows(props.field)
  const count = rows.length + (props.field.required ? 1 : 2)
  const [store, setStore] = createStore({
    selected: formSelected(props.field, props.field.default),
    editing: false,
    text: formInitialValues([props.field]).custom[props.field.key] ?? "",
    error: "",
  })
  const [textarea, setTextarea] = createSignal<TextareaRenderable>()
  let scroll: ScrollBoxRenderable | undefined
  createEffect(() => {
    const row = scroll?.getChildren()[store.selected]
    if (row) scroll?.scrollChildIntoView(row.id)
  })
  const fg = (index: number) => (store.selected === index ? theme.text.formfield.focused : theme.text.formfield.base)
  const submit = (value: string | undefined) => {
    const invalid = formValidateValue(props.field, value)
    if (invalid) return setStore("error", invalid)
    props.onSubmit(value)
  }
  const select = (index: number) => {
    setStore({ selected: index, error: "" })
    if (index === rows.length) return setStore("editing", true)
    submit(index < rows.length ? String(rows[index].value) : undefined)
  }
  const back = () => setStore({ editing: false, text: textarea()?.plainText ?? store.text, error: "" })
  Keymap.createLayer(() => ({
    mode: "modal",
    enabled: !store.editing,
    commands: [
      {
        id: "dialog.select.prev",
        title: "Previous answer",
        group: "Form",
        run: () => setStore("selected", (store.selected + count - 1) % count),
      },
      {
        id: "dialog.select.next",
        title: "Next answer",
        group: "Form",
        run: () => setStore("selected", (store.selected + 1) % count),
      },
      { id: "dialog.select.submit", title: "Select answer", group: "Form", run: () => select(store.selected) },
    ],
  }))
  Keymap.createLayer(() => ({
    mode: "modal",
    priority: 1,
    target: textarea,
    enabled: store.editing,
    commands: [
      {
        id: "dialog.prompt.submit",
        title: "Submit answer",
        group: "Form",
        run: () => submit(textarea()?.plainText.trim() || undefined),
      },
      { bind: "escape", title: "Back to answers", group: "Form", run: back },
    ],
  }))
  return (
    <DialogLayout
      header={<DialogHeader title={formLabel(props.field)} onClose={() => (store.editing ? back() : dialog.clear())} />}
      footer={{
        actions: {
          secondary: store.editing
            ? [
                { title: "submit", key: "enter", onTrigger: () => submit(textarea()?.plainText.trim() || undefined) },
                { title: "back", key: "esc", onTrigger: back },
              ]
            : [
                { title: "select", key: "↑/↓" },
                { title: "confirm", key: "enter", onTrigger: () => select(store.selected) },
                { title: "cancel", key: "esc", onTrigger: () => dialog.clear() },
              ],
        },
      }}
    >
      <box gap={1}>
        <Show when={props.field.description}>
          {(description) => <text fg={theme.text.muted}>{description()}</text>}
        </Show>
        <scrollbox
          gap={1}
          height={Math.min(
            count + rows.filter((row) => row.description).length,
            Math.max(3, Math.floor(dimensions().height / 2) - 6),
          )}
          scrollbarOptions={{ visible: false }}
          ref={(value: ScrollBoxRenderable) => {
            scroll = value
          }}
        >
          <For each={rows}>
            {(row, index) => (
              <box onMouseUp={() => select(index())}>
                <text fg={fg(index())}>
                  {index() + 1}. {row.label}
                </text>
                <Show when={row.description}>
                  {(description) => (
                    <box paddingLeft={3}>
                      <text fg={theme.text.muted}>{description()}</text>
                    </box>
                  )}
                </Show>
              </box>
            )}
          </For>
          <box flexDirection="row" gap={1} onMouseUp={() => select(rows.length)}>
            <text fg={fg(rows.length)}>{rows.length + 1}.</text>
            <Show
              when={store.editing}
              fallback={<text fg={fg(rows.length)}>{store.text || "Type your own answer"}</text>}
            >
              <textarea
                height={1}
                flexGrow={1}
                wrapMode="none"
                initialValue={store.text}
                placeholder={props.field.placeholder ?? "Type your own answer"}
                placeholderColor={theme.text.muted}
                textColor={theme.text.formfield.focused}
                focusedTextColor={theme.text.formfield.focused}
                cursorColor={theme.text.formfield.focused}
                ref={(value: TextareaRenderable) => {
                  setTextarea(value)
                  value.traits = { status: "ANSWER" }
                  queueMicrotask(() => {
                    if (value.isDestroyed) return
                    value.focus()
                    value.gotoLineEnd()
                  })
                }}
                onContentChange={() => {
                  const text = textarea()?.plainText ?? ""
                  setStore("text", text)
                  if (store.error && !formValidateValue(props.field, text.trim() || undefined)) setStore("error", "")
                }}
              />
            </Show>
          </box>
          <Show when={!props.field.required}>
            <text fg={fg(rows.length + 1)} onMouseUp={() => select(rows.length + 1)}>
              {rows.length + 2}. Skip
            </text>
          </Show>
        </scrollbox>
        <Show when={store.error}>{(error) => <text fg={theme.text.feedback.error.base}>{error()}</text>}</Show>
      </box>
    </DialogLayout>
  )
}

function textAnswer(
  dialog: ReturnType<typeof useDialog>,
  title: string,
  field: Extract<FormAnswerField, { type: "string" | "number" | "integer" }>,
  initial = field.default === undefined ? undefined : String(field.default),
): Promise<FormValue | undefined | typeof CANCELLED> {
  return new Promise<FormValue | undefined | typeof CANCELLED>((resolve) => {
    dialog.replace(
      () => {
        const theme = useTheme().surface("dialog")
        const [error, setError] = createSignal<string>()
        return (
          <DialogPrompt
            title={formLabel(field) || title}
            placeholder={field.type === "string" ? field.placeholder : undefined}
            value={initial}
            onConfirm={(input) => {
              const text = input.trim()
              const value = text === "" && !field.required ? undefined : field.type === "string" ? text : Number(text)
              const invalid = formValidateValue(field, value)
              if (invalid) {
                setError(invalid)
                return
              }
              resolve(value)
            }}
            description={() => (
              // An empty box would still take a row in the prompt's gap, so render nothing without content.
              <Show when={field.description || error()}>
                <box gap={1}>
                  <Show when={field.description}>
                    {(description) => <text fg={theme.text.muted}>{description()}</text>}
                  </Show>
                  <Show when={error()}>{(value) => <text fg={theme.text.feedback.error.base}>{value()}</text>}</Show>
                </box>
              </Show>
            )}
          />
        )
      },
      () => resolve(CANCELLED),
    )
  })
}

async function multiselectAnswer(
  dialog: ReturnType<typeof useDialog>,
  title: string,
  field: Extract<FormAnswerField, { type: "multiselect" }>,
): Promise<FormValue | typeof CANCELLED> {
  const selected = field.default ? [...field.default] : []
  while (true) {
    const invalid = formValidateValue(field, selected)
    const choice = await new Promise<string | typeof CUSTOM | typeof SUBMIT | typeof CANCELLED>((resolve) => {
      dialog.replace(
        () => (
          <DialogSelect<string | typeof CUSTOM | typeof SUBMIT>
            title={formLabel(field) || title}
            options={[
              ...field.options.map((option) => ({
                title: `[${selected.includes(option.value) ? "x" : " "}] ${option.label}`,
                value: option.value,
                description: option.description,
                disabled:
                  !selected.includes(option.value) && field.maxItems !== undefined && selected.length >= field.maxItems,
              })),
              ...(field.custom ? [{ title: "Type your own answer", value: CUSTOM as typeof CUSTOM }] : []),
              {
                title: "Continue",
                value: SUBMIT as typeof SUBMIT,
                description: invalid,
                disabled: invalid !== undefined,
              },
            ]}
            onSelect={(option) => resolve(option.value)}
          />
        ),
        () => resolve(CANCELLED),
      )
    })
    if (choice === CANCELLED) return CANCELLED
    if (choice === SUBMIT) return selected
    if (choice === CUSTOM) {
      const value = await customAnswer(dialog, title, field)
      if (value === CANCELLED) return CANCELLED
      if (value && !selected.includes(value)) selected.push(value)
      continue
    }
    selected.splice(0, selected.length, ...formToggleMultiselect(selected, choice))
  }
}

function customAnswer(
  dialog: ReturnType<typeof useDialog>,
  title: string,
  field: Extract<FormAnswerField, { type: "multiselect" }>,
): Promise<string | typeof CANCELLED> {
  return new Promise<string | typeof CANCELLED>((resolve) => {
    dialog.replace(
      () => (
        <DialogPrompt
          title={formLabel(field) || title}
          placeholder="Type your own answer"
          onConfirm={(value) => {
            if (value) resolve(value)
          }}
        />
      ),
      () => resolve(CANCELLED),
    )
  })
}

async function externalAnswer(
  dialog: ReturnType<typeof useDialog>,
  title: string,
  field: Extract<FormField, { type: "external" }>,
): Promise<true | typeof CANCELLED> {
  let opened = false
  while (true) {
    const choice = await new Promise<true | typeof OPEN | typeof CANCELLED>((resolve) => {
      dialog.replace(
        () => (
          <DialogSelect<true | typeof OPEN>
            title={formLabel(field) || title}
            options={[
              { title: opened ? "Open link again" : "Open link", value: OPEN as typeof OPEN, description: field.url },
              { title: "I finished", value: true as const, description: field.description, disabled: !opened },
            ]}
            onSelect={(option) => resolve(option.value)}
          />
        ),
        () => resolve(CANCELLED),
      )
    })
    if (choice === CANCELLED) return CANCELLED
    if (choice === true) return true
    const result = await new Promise<boolean | typeof CANCELLED>((resolve) => {
      dialog.replace(
        () => <OAuthView title={formLabel(field) || title} message="Opening link…" />,
        () => resolve(CANCELLED),
      )
      void openUrl(field.url).then(
        () => resolve(true),
        () => resolve(false),
      )
    })
    if (result === CANCELLED) return CANCELLED
    opened ||= result
  }
}

async function connected(
  integration: IntegrationInfo,
  location: LocationRef,
  data: ReturnType<typeof useData>,
  dialog: ReturnType<typeof useDialog>,
  toast: ReturnType<typeof useToast>,
  onConnected?: OnIntegrationConnected,
  claude?: { signal: AbortSignal; confirm: (updated?: IntegrationInfo) => ConnectionCredentialInfo | undefined },
) {
  data.location.integration.invalidate(location)
  data.location.model.invalidate(location)
  data.location.provider.invalidate(location)
  await Promise.all([
    data.location.integration.sync(location),
    data.location.model.sync(location),
    data.location.provider.sync(location),
  ])
  if (claude?.signal.aborted) return
  const updated = data.location.integration.list(location)?.find((item) => item.id === integration.id)
  // Says who signed in. A connection nothing named is labeled after the integration, which the message already says.
  const before = new Set(credentialConnections(integration).map((connection) => connection.id))
  const account = claude
    ? claude.confirm(updated)
    : updated && credentialConnections(updated).find((connection) => !before.has(connection.id))
  if (claude && !account) {
    dialog.replace(() => (
      <DialogAlert
        title={integration.name}
        message={"Could not confirm the Claude Code login.\nReopen /connect to try again."}
      />
    ))
    return
  }
  const who = account && !account.label.startsWith(integration.name) ? ` as ${account.label}` : ""
  toast.show({ variant: "success", message: `Connected ${integration.name}${who}` })
  if (onConnected) {
    // One integration can serve several providers, such as OpenCode's workspace models and OpenCode Go, so the
    // model picker that follows lists all of them rather than the first. A gateway such as LiteLLM has no provider
    // until it discovers its models, so the picker decides once they have had time to arrive.
    onConnected(integration.id)
    return
  }
  dialog.clear()
}

function locationQuery(location: LocationRef) {
  return { directory: location.directory }
}
