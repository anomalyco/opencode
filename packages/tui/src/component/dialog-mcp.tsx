import { createEffect, createMemo, createSignal, Show } from "solid-js"
import { useData } from "../context/data"
import { useClient } from "../context/client"
import { pipe, sortBy } from "remeda"
import { DialogSelect } from "../ui/dialog-select"
import { useDialog } from "../ui/dialog"
import { useTheme } from "../context/theme"
import { TextAttributes } from "@opentui/core"
import type { McpServer } from "@opencode/client"
import { useToast } from "../ui/toast"
import { DialogErrorDetails } from "./dialog-error-details"
import { credentialConnections, DialogIntegration } from "./dialog-integration"
import { useLocation } from "../context/location"
import { Keymap } from "../context/keymap"

function statusError(status: McpServer["status"]) {
  if (status.status === "failed" || status.status === "needs_auth") return status.error
  return undefined
}

function Status(props: { status: McpServer["status"]; loading: boolean }) {
  if (props.loading || props.status.status === "pending") {
    return <>Connecting …</>
  }
  if (props.status.status === "connected") {
    return <span style={{ attributes: TextAttributes.BOLD }}>Connected ✓</span>
  }
  if (props.status.status === "failed") {
    return <>Failed !</>
  }
  if (props.status.status === "needs_auth") {
    return <>Sign in required →</>
  }
  return <>Disabled ○</>
}

export function DialogMcp(props: { initialServer?: string; details?: boolean } = {}) {
  const data = useData()
  const dialog = useDialog()
  const client = useClient()
  const location = useLocation()
  const toast = useToast()
  const theme = useTheme().surface("dialog")
  const current = () => location.ref ?? data.location.default()
  const servers = createMemo(() =>
    pipe(
      data.location.mcp.server.list(current()) ?? [],
      sortBy((server) => server.name),
    ),
  )
  const initial = props.initialServer ? servers().find((server) => server.name === props.initialServer) : undefined
  const [focused, setFocused] = createSignal<string | undefined>(props.initialServer)
  const [detail, setDetail] = createSignal<McpServer | undefined>(
    props.details && initial?.status.status === "failed" ? initial : undefined,
  )
  const [loading, setLoading] = createSignal<ReadonlySet<string>>(new Set())
  const [confirmingSignOut, setConfirmingSignOut] = createSignal<string>()
  const shortcuts = Keymap.useShortcuts()

  const statusColor = (status: McpServer["status"]) => {
    if (status.status === "connected") return theme.text.feedback.success.base
    if (status.status === "failed") return theme.text.feedback.error.base
    if (status.status === "needs_auth") return theme.text.feedback.warning.base
    return theme.text.muted
  }

  createEffect(() => {
    if (focused()) return
    const first = servers()[0]
    if (first) setFocused(first.name)
  })

  const options = createMemo(() => {
    const loadingMcp = loading()
    return servers().map((server) => {
      const pending = loadingMcp.has(server.name) || server.status.status === "pending"
      const confirming = confirmingSignOut() === server.name
      return {
        value: server.name,
        title: confirming ? `Press ${shortcuts.get("dialog.mcp.signOut")} again to sign out of ${server.name}` : server.name,
        footer: confirming ? undefined : <Status status={server.status} loading={pending} />,
        footerColor: pending ? theme.text.muted : statusColor(server.status),
        bg: confirming ? theme.background.action.destructive.focused : undefined,
        fg: confirming ? theme.text.action.destructive.focused : undefined,
      }
    })
  })

  const focusedServer = createMemo(() => servers().find((server) => server.name === focused()))

  const toggleTitle = createMemo(() => {
    const status = focusedServer()?.status.status
    if (status === "connected") return "disconnect"
    if (status === "failed") return "retry"
    if (status === "needs_auth") return "sign in"
    return "connect"
  })

  const focusedError = createMemo(() => {
    const server = focusedServer()
    // Enter starts sign-in for auth-gated integrations instead of showing the auth reason
    if (server?.status.status === "needs_auth" && server.integrationID) return undefined
    return server ? statusError(server.status) : undefined
  })

  const focusedIntegration = createMemo(() => {
    const id = focusedServer()?.integrationID
    if (!id) return undefined
    return (data.location.integration.list(current()) ?? []).find((integration) => integration.id === id)
  })

  const oauth = (server: McpServer) =>
    (data.location.integration.list(current()) ?? [])
      .find((integration) => integration.id === server.integrationID)
      ?.methods.some((method) => method.type === "oauth") ?? false

  // A failed server offers this from its error view, where enter leads.
  const canReauthenticate = createMemo(() => {
    const server = focusedServer()
    if (!server || server.status.status === "needs_auth" || server.status.status === "failed") return false
    return oauth(server)
  })

  const storedCredentials = createMemo(() => {
    const integration = focusedIntegration()
    return integration ? credentialConnections(integration) : []
  })

  const authenticate = (server: McpServer, reauthenticate = false) => {
    const integration = (data.location.integration.list(current()) ?? []).find((item) => item.id === server.integrationID)
    if (!integration) return
    const target = current()
    const previous = reauthenticate ? credentialConnections(integration) : []
    dialog.replace(() => (
      <DialogIntegration
        integrationID={integration.id}
        autoConnect
        reauthenticate={reauthenticate}
        onConnected={() => {
          void Promise.all(previous.map((connection) => client.api.credential.remove({ credentialID: connection.id })))
            .then(() => Promise.all([data.location.integration.sync(target), data.location.mcp.server.sync(target)]))
            .catch(toast.error)
            .finally(() => dialog.replace(() => <DialogMcp initialServer={server.name} />))
        }}
      />
    ))
  }

  const select = (name: string | undefined) => {
    const server = servers().find((entry) => entry.name === name)
    if (!server) return
    if (server.status.status === "needs_auth" && server.integrationID) {
      authenticate(server)
      return
    }
    if (!statusError(server.status)) return
    setDetail(server)
  }

  const signOut = (name: string) => {
    if (loading().has(name)) return
    if (confirmingSignOut() !== name) {
      setConfirmingSignOut(name)
      return
    }
    const server = servers().find((entry) => entry.name === name)
    const integration = (data.location.integration.list(current()) ?? []).find((item) => item.id === server?.integrationID)
    if (!server || !integration) return
    const target = current()
    setLoading((prev) => new Set(prev).add(name))
    setConfirmingSignOut(undefined)
    void Promise.all(credentialConnections(integration).map((connection) => client.api.credential.remove({ credentialID: connection.id })))
      .then(async () => {
        toast.show({ variant: "success", message: `Signed out of ${server.name}` })
        await Promise.all([data.location.integration.sync(target), data.location.mcp.server.sync(target)])
      })
      .catch(toast.error)
      .finally(() =>
        setLoading((prev) => {
          const next = new Set(prev)
          next.delete(name)
          return next
        }),
      )
  }

  // Auth-gated servers enter the integration flow; other inactive states retry the connection.
  // The mcp.status.changed event refreshes the list, so no manual sync is needed.
  const toggle = (name: string) => {
    if (loading().has(name)) return
    const server = servers().find((entry) => entry.name === name)
    if (!server || server.status.status === "pending") return
    if (server.status.status === "needs_auth" && server.integrationID) {
      select(name)
      return
    }
    setLoading((prev) => new Set(prev).add(name))
    const target = current()
    const input = { server: name, location: { directory: target.directory } }
    const call = server.status.status === "connected" ? client.api.experimental.mcp.disconnect(input) : client.api.experimental.mcp.connect(input)
    void call.catch(toast.error).finally(() =>
      setLoading((prev) => {
        const next = new Set(prev)
        next.delete(name)
        return next
      }),
    )
  }

  return (
    <box>
      <Show
        when={detail()}
        fallback={
          <DialogSelect
            title="MCP servers"
            searchInTitle
            titlePlaceholder="Search MCP servers"
            options={options()}
            preserveSelection
            focusTarget={props.initialServer}
            onMove={(option) => {
              setFocused(option.value as string)
              setConfirmingSignOut(undefined)
            }}
            onSelect={(option) => select(option.value as string)}
            actions={[
              {
                title: toggleTitle(),
                command: "dialog.mcp.toggle",
                onTrigger: (option) => {
                  setFocused(option.value as string)
                  toggle(option.value as string)
                },
              },
              {
                title: "sign in",
                command: "dialog.mcp.reauthenticate",
                hidden: !canReauthenticate(),
                disabled: (option) => !!option && loading().has(option.value),
                onTrigger: (option) => {
                  const server = servers().find((entry) => entry.name === option.value)
                  if (!server) return
                  setFocused(server.name)
                  authenticate(server, true)
                },
              },
              {
                title: "sign out",
                command: "dialog.mcp.signOut",
                hidden: storedCredentials().length === 0,
                disabled: (option) => !!option && loading().has(option.value),
                onTrigger: (option) => {
                  setFocused(option.value as string)
                  signOut(option.value as string)
                },
              },
            ]}
            footerHints={focusedError() ? [{ title: "view error", label: "enter", group: "primary" }] : []}
          />
        }
      >
        {(server) => (
          <DialogErrorDetails
            title={`MCP server: ${server().name}`}
            error={statusError(server().status) ?? "Unknown MCP connection error"}
            context={`Status: ${server().status.status}\nConfiguration: mcp.servers.${server().name}${
              server().integrationID ? `\nIntegration: ${server().integrationID}` : ""
            }`}
            action={oauth(server()) ? { title: "sign in", key: "s", run: () => authenticate(server(), true) } : undefined}
            onBack={() => {
              setDetail(undefined)
              dialog.setSize("medium")
            }}
          />
        )}
      </Show>
    </box>
  )
}
