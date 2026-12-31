import { ScrollBoxRenderable, TextareaRenderable } from "@opentui/core"
import { useRenderer } from "@opentui/solid"
import { useTerminalDimensions } from "../util/terminal-dimensions"
import {
  isIntegrationNotFoundError,
  type ConnectionInfo,
  type IntegrationCommandConnectOutput,
  type IntegrationInfo,
  type IntegrationOauthConnectOutput,
  type IntegrationOAuthMethod,
  type FormAnswer,
  type FormField,
  type FormFields,
  type FormValue,
  type LocationRef,
} from "@opencode/client"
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
import { DialogPrompt } from "../ui/dialog-prompt"
import { DialogSelect } from "../ui/dialog-select"
import { Link } from "../ui/link"
import { useToast } from "../ui/toast"
import { Spinner } from "./spinner"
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

const INTEGRATION_PRIORITY: Record<string, number> = {
  opencode: 0,
  "opencode-go": 1,
  "google-ai-plan": 2,
  openai: 3,
  anthropic: 4,
  "claude-agent": 5,
  "github-copilot": 6,
  google: 7,
}

const CLAUDE_AGENT = "claude-agent"
const CLAUDE_LOGIN_COMMAND = "claude auth login"
// The server allows 30 seconds for `claude` to start and 30 more to read each model's context size.
const CLAUDE_CHECK_TIMEOUT_MS = 65_000

// Claude Agent is its own integration and provider. Anthropic's row offers its sign-in and lists its account, since
// that is where people look for a Claude subscription.
const LISTED_UNDER: Record<string, string> = { [CLAUDE_AGENT]: "anthropic" }
// Extra search terms for integrations people look up by a related product name, without changing the displayed label.
const SEARCH_TERMS: Record<string, string[]> = {
  opencode: ["console", "go", "zen", "plus", "account"],
  "google-ai-plan": ["antigravity", "agy", "gemini"],
}
const OPENCODE_CONSOLE_URL = "https://opencode.ai/console"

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
        searchText: [
          integration.id,
          ...members.slice(1).flatMap((member) => [member.id, member.name]),
          ...members.flatMap((member) => SEARCH_TERMS[member.id] ?? []),
        ].join(" "),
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
    // An MCP server reports a refused sign-in on itself, not on the account it used, which is the active one.
    const refused = (id: string) =>
      active().includes(id) &&
      (data.location.mcp.server.list(location) ?? []).some(
        (server) => server.integrationID === integration.id && server.status.status === "needs_auth",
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
              const signIn = connection.status !== undefined || refused(connection.id)
              return {
                // A shared identity's sign-in belongs to every provider and MCP server that uses it.
                title: confirming
                  ? connection.experimental?.identity
                    ? `Press ${shortcuts.get("dialog.integration.delete")} again to sign out of ${connection.experimental.identity}`
                    : `Press ${shortcuts.get("dialog.integration.delete")} again to confirm`
                  : connection.label,
                value: connection.id,
                footer: signIn ? "Sign in required →" : undefined,
                footerColor: signIn ? theme.text.feedback.warning.base : undefined,
                category: "Connected accounts",
                current: active().includes(connection.id),
                bg: confirming ? theme.background.action.destructive.focused : undefined,
                fg: confirming ? theme.text.action.destructive.focused : undefined,
                onSelect: () => {
                  if (connection.status?.url && member.id !== CLAUDE_AGENT)
                    return void openUrl(connection.status.url).catch(toast.error)
                  if (connection.status)
                    return selectMethod(
                      integration,
                      choices.filter((choice) => choice.integration.id === member.id),
                      location,
                      dialog,
                      onConnected,
                    )
                  if (refused(connection.id))
                    return selectMethod(
                      integration,
                      choices,
                      location,
                      dialog,
                      (integrationID) => {
                        // Signing in again replaces this account, which stays until the new sign-in is stored.
                        void client.api.credential.remove({ credentialID: connection.id }).catch(toast.error)
                        if (onConnected) return onConnected(integrationID)
                        dialog.clear()
                      },
                      // A shared identity names its account after whoever signs in.
                      connection.experimental?.identity ? undefined : connection.label,
                    )
                  if (active().includes(connection.id)) return
                  void client.api.credential.activate({ credentialID: connection.id }).catch(toast.error)
                },
              }
            }),
        ]}
        actions={[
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
  label?: string,
) {
  if (choices.length === 1)
    return openMethod(choices[0].integration, choices[0].method, location, dialog, onConnected, label)
  dialog.replace(() => {
    const newDesigns = useNewDesigns()
    return (
      <DialogSelect
        title={`Connect ${integration.name}`}
        renderFilter={!newDesigns()}
        options={choices.map((choice) => ({
          title: choice.method.type === "key" ? (choice.method.label ?? "API key") : choice.method.label,
          value: choice.method.type === "key" ? "key" : choice.method.id,
          footer: choice.integration.id === "opencode" && choice.method.type === "oauth" ? "Recommended" : undefined,
          onSelect: () => openMethod(choice.integration, choice.method, location, dialog, onConnected, label),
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
  label?: string,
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
    if (integration.id === CLAUDE_AGENT) {
      dialog.replace(() => (
        <ClaudeAgentSetup integration={integration} method={method} location={location} onConnected={onConnected} />
      ))
      return
    }
    void beginExternal(integration, method, location, dialog, onConnected)
    return
  }
  void beginOAuth(integration, method, location, dialog, onConnected, label)
}

async function beginExternal(
  integration: IntegrationInfo,
  method: Extract<ConnectMethod, { type: "external" }>,
  location: LocationRef,
  dialog: ReturnType<typeof useDialog>,
  onConnected?: OnIntegrationConnected,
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
    />
  ))
}

function ExternalStarting(props: {
  integration: IntegrationInfo
  method: Extract<ConnectMethod, { type: "external" }>
  location: LocationRef
  answer?: FormAnswer
  onConnected?: OnIntegrationConnected
}) {
  const data = useData()
  const dialog = useDialog()
  const client = useClient()
  const toast = useToast()

  onMount(() => {
    void client.api.integration.connect
      .external({
        integrationID: props.integration.id,
        location: locationQuery(props.location),
        methodID: props.method.id,
        ...(props.answer ? { answer: props.answer } : {}),
      })
      .then(() => connected(props.integration, props.location, data, dialog, toast, props.onConnected))
      .catch((cause) => {
        toast.show({ variant: "error", message: errorMessage(cause) })
        dialog.clear()
      })
  })
  return <OAuthView title={props.method.label} message="Connecting…" />
}

type ClaudePhase = "idle" | "starting" | "checking" | "confirming" | "timeout"

function ClaudeAgentSetup(props: {
  integration: IntegrationInfo
  method: Extract<ConnectMethod, { type: "external" }>
  location: LocationRef
  onConnected?: OnIntegrationConnected
}) {
  const data = useData()
  const dialog = useDialog()
  const client = useClient()
  const toast = useToast()
  const clipboard = useClipboard()
  const renderer = useRenderer()
  const theme = useTheme().surface("dialog")
  const [phase, setPhase] = createSignal<ClaudePhase>("idle")
  const [error, setError] = createSignal<string>()
  const [replaced, setReplaced] = createSignal<ReadonlySet<string>>(new Set())
  let attempt = 0
  let disposed = false

  const current = createMemo(
    () =>
      data.location.integration.list(props.location)?.find((item) => item.id === props.integration.id) ??
      props.integration,
  )
  const credentials = createMemo(() => credentialConnections(current()))
  // The server lists the active account first, and its status carries the latest check of `claude`.
  const active = createMemo(() => credentials()[0])
  const problem = createMemo(() => active()?.status)
  const hasModels = createMemo(() =>
    (data.location.model.list(props.location) ?? []).some(
      (model) => model.providerID === props.integration.id && model.status !== "deprecated",
    ),
  )
  const checking = () => phase() === "starting" || phase() === "checking" || phase() === "confirming"
  const again = () => credentials().length > 0 || phase() === "timeout" || error() !== undefined
  const submitTitle = () => (again() ? "check again" : "connect")
  const message = createMemo(() => {
    if (checking()) return undefined
    if (error()) return error()
    if (problem()) return problem()?.message
    if (phase() === "timeout")
      return "Couldn't confirm that Claude Code is ready. Make sure it's installed and signed in, then check again."
    return undefined
  })

  const copy = () => {
    clipboard
      .write(CLAUDE_LOGIN_COMMAND)
      .then(() => toast.show({ message: "Copied to clipboard", variant: "info" }))
      .catch(toast.error)
  }

  // Connecting again is what makes the server check `claude` again.
  const check = () => {
    if (checking()) return
    const id = ++attempt
    const previous = credentials()
    const label = previous[0]?.label
    setError(undefined)
    setReplaced(new Set(previous.map((connection) => connection.id)))
    setPhase("starting")
    void (async () => {
      await client.api.integration.connect.external({
        integrationID: props.integration.id,
        location: locationQuery(props.location),
        methodID: props.method.id,
        // Preserve the replaced credential's label instead of naming the new one "Claude Agent 2".
        ...(label !== undefined ? { label } : {}),
      })
      // Each connect stores a new active credential, so drop the ones it replaces after saving it.
      await Promise.all(
        previous.map((connection) =>
          client.api.credential.remove({ credentialID: connection.id }).catch(() => undefined),
        ),
      )
      await syncCatalog(props.location, data)
      if (disposed || attempt !== id) return
      setPhase("checking")
    })().catch((cause) => {
      if (disposed || attempt !== id) return
      setError(errorMessage(cause))
      setPhase("idle")
    })
  }

  // A check that outlives the timeout can still finish, so a late result replaces the timeout message.
  createEffect(() => {
    const state = phase()
    if (state !== "checking" && state !== "timeout" && state !== "confirming") return
    const account = active()
    if (!account || replaced().has(account.id)) return
    if (problem()) {
      setPhase("idle")
      return
    }
    if (state === "confirming" || !hasModels()) return
    const id = attempt
    setPhase("confirming")
    // Re-read the integration before treating models as a working login, since a status problem
    // arrives on a separate event from the model catalog.
    void syncCatalog(props.location, data)
      .then(() => {
        if (disposed || attempt !== id || phase() !== "confirming") return
        if (problem()) {
          setPhase("idle")
          return
        }
        if (!hasModels()) {
          setPhase("checking")
          return
        }
        setPhase("idle")
        notifyConnected(props.integration, props.location, data, dialog, toast, props.onConnected)
      })
      .catch((cause) => {
        if (disposed || attempt !== id || phase() !== "confirming") return
        setError(errorMessage(cause))
        setPhase("idle")
      })
  })

  createEffect(() => {
    if (phase() !== "checking") return
    const id = attempt
    const timer = renderer.clock.setTimeout(() => {
      if (disposed || attempt !== id || phase() !== "checking") return
      setPhase("timeout")
    }, CLAUDE_CHECK_TIMEOUT_MS)
    onCleanup(() => renderer.clock.clearTimeout(timer))
  })

  Keymap.createLayer(() => ({
    mode: "modal",
    commands: [
      {
        bind: "return",
        title: again() ? "Check Claude Code again" : "Connect Claude Agent",
        group: "Dialog",
        run: check,
      },
      { bind: "c", title: "Copy sign-in command", group: "Dialog", run: copy },
    ],
  }))

  onMount(() => dialog.setFit(true))
  onCleanup(() => {
    disposed = true
    attempt++
  })

  return (
    <DialogLayout
      header={<DialogHeader title={`Connect ${props.integration.name}`} />}
      footer={{
        actions: {
          primary: [
            { title: "copy command", key: "c", onTrigger: copy },
            { title: submitTitle(), key: "enter", disabled: checking(), onTrigger: check },
          ],
        },
      }}
      legacyFooter={
        <DialogFooter
          actions={{
            secondary: [
              { title: submitTitle(), key: "enter", disabled: checking(), onTrigger: check },
              { title: "copy", key: "c", onTrigger: copy },
            ],
          }}
        />
      }
    >
      <box gap={1}>
        <text fg={theme.text.muted} wrapMode="word">
          Use your Claude plan or another Claude Code login. Install Claude Code and sign in first.
        </text>
        <Show when={message()}>
          {(value) => (
            <text fg={theme.text.feedback.error.base} wrapMode="word">
              {value()}
            </text>
          )}
        </Show>
        <box>
          <text fg={theme.text.muted}>Sign-in command</text>
          <box
            backgroundColor={theme.background.raised.high}
            paddingLeft={2}
            paddingRight={2}
            paddingTop={1}
            paddingBottom={1}
            onMouseUp={copy}
          >
            <text fg={theme.text.base}>{CLAUDE_LOGIN_COMMAND}</text>
          </box>
        </box>
        <Show when={checking()}>
          <Spinner color={theme.text.muted}>Checking Claude Code…</Spinner>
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
        <Show when={props.integration.id === "opencode" || error()}>
          <box gap={1}>
            <Show when={props.integration.id === "opencode"}>
              <box flexDirection="row" flexWrap="wrap">
                <text fg={theme.text.muted}>Create a key at </text>
                <Link href={OPENCODE_CONSOLE_URL} fg={theme.markdown.link}>
                  {OPENCODE_CONSOLE_URL}
                </Link>
              </box>
            </Show>
            <Show when={error()}>{(value) => <text fg={theme.text.feedback.error.base}>{value()}</text>}</Show>
          </box>
        </Show>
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
  label?: string,
) {
  const answer = method.form ? await formAnswer(dialog, method.label, method.form) : undefined
  if (answer === null) return
  dialog.replace(() => (
    <OAuthStarting
      integration={integration}
      method={method}
      location={location}
      answer={answer}
      label={label}
      onConnected={onConnected}
    />
  ))
}

function OAuthStarting(props: {
  integration: IntegrationInfo
  method: IntegrationOAuthMethod
  location: LocationRef
  answer?: FormAnswer
  label?: string
  onConnected?: OnIntegrationConnected
}) {
  const dialog = useDialog()
  const client = useClient()
  const toast = useToast()
  let closed = false
  let handedOff = false

  onMount(() => {
    const answer =
      props.integration.id === "opencode" &&
      props.method.id === "device" &&
      props.method.form?.some((field) => field.key === "client_id")
        ? { ...props.answer, client_id: "opencode-tui" }
        : props.answer
    void client.api.integration.oauth
      .connect({
        integrationID: props.integration.id,
        location: locationQuery(props.location),
        methodID: props.method.id,
        ...(answer ? { answer } : {}),
        ...(props.label ? { label: props.label } : {}),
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
    openUrl(props.attempt.url).catch(() => {
      if (disposed) return
      toast.show({
        message: "Could not open the browser. Copy the URL and continue manually.",
        variant: "error",
      })
    })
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
    if (canAutoOpenBrowser()) open()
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

function canAutoOpenBrowser() {
  if (process.env.SSH_CONNECTION || process.env.SSH_TTY || process.env.SSH_CLIENT) return false
  if (
    process.platform === "linux" &&
    !process.env.DISPLAY &&
    !process.env.WAYLAND_DISPLAY &&
    !process.env.WSL_DISTRO_NAME
  )
    return false
  return true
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

function syncCatalog(location: LocationRef, data: ReturnType<typeof useData>) {
  data.location.integration.invalidate(location)
  data.location.model.invalidate(location)
  data.location.provider.invalidate(location)
  data.location.usage.invalidate(location)
  void data.location.usage.sync(location).catch(() => undefined)
  return Promise.all([
    data.location.integration.sync(location),
    data.location.model.sync(location),
    data.location.provider.sync(location),
  ])
}

function notifyConnected(
  integration: IntegrationInfo,
  location: LocationRef,
  data: ReturnType<typeof useData>,
  dialog: ReturnType<typeof useDialog>,
  toast: ReturnType<typeof useToast>,
  onConnected?: OnIntegrationConnected,
) {
  // Says who signed in. A connection nothing named is labeled after the integration, which the message already says.
  const before = new Set(credentialConnections(integration).map((connection) => connection.id))
  const updated = data.location.integration.list(location)?.find((item) => item.id === integration.id)
  const added = updated && credentialConnections(updated).find((connection) => !before.has(connection.id))
  const who = added && !added.label.startsWith(integration.name) ? ` as ${added.label}` : ""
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

async function connected(
  integration: IntegrationInfo,
  location: LocationRef,
  data: ReturnType<typeof useData>,
  dialog: ReturnType<typeof useDialog>,
  toast: ReturnType<typeof useToast>,
  onConnected?: OnIntegrationConnected,
) {
  await syncCatalog(location, data)
  notifyConnected(integration, location, data, dialog, toast, onConnected)
}

function locationQuery(location: LocationRef) {
  return { directory: location.directory }
}
