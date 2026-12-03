import type { LocationRef, SandboxNetwork, SandboxPolicy, SandboxStatus, SandboxUi } from "@opencode/client"
import { Plugin } from "@opencode/plugin/tui"
import type { ToastOptions } from "@opencode/plugin/tui/context"
import { createEffect, createMemo, createSignal, For, on, Show } from "solid-js"
import { createStore } from "solid-js/store"
import { Keymap } from "../../context/keymap"
import { useTheme } from "../../context/theme"
import { DialogFooter, DialogHeader, DialogLayout, type DialogFooterAction } from "../../ui/dialog"
import { errorMessage } from "../../util/error"

const USAGE = "Usage: /sandbox [status | policy | enable | disable]"

const CONTAINMENTS = {
  microvm: {
    name: "microVM",
    detail:
      "Shell commands run in a fresh MXC microVM that is destroyed when each command exits. Only the read/write mount is shared with the host.",
  },
  processcontainer: {
    name: "process container",
    detail:
      "Shell commands run on this host in a fresh MXC process container that is destroyed when each command exits. Of the host's directories, only the read/write mount is writable.",
  },
} satisfies Record<SandboxPolicy["containment"], { name: string; detail: string }>

export type Sandbox = ReturnType<typeof createSandbox>

/**
 * Sandbox state per location, as the server enforces it. A location loads on first use and reloads when its config
 * changes or the server reconnects.
 */
export function createSandbox(context: Plugin.Context) {
  const [statuses, setStatuses] = createStore<Record<string, SandboxStatus | undefined>>({})
  const locations = new Map<string, LocationRef>()
  const load = (location: LocationRef) => {
    locations.set(location.directory, location)
    return context.client.experimental.sandbox.get({ location: { directory: location.directory } }).then((response) => {
      setStatuses(location.directory, response.data)
      return response.data
    })
  }
  // A server without the sandbox endpoint leaves the location unloaded, so nothing shows.
  const refresh = (location: LocationRef) => void load(location).catch(() => undefined)
  const fail = (title: string) => (error: unknown) => {
    context.ui.toast.show({ title, message: errorMessage(error), variant: "error" })
    return undefined
  }
  const open = async (location: LocationRef) => {
    if (!(await load(location).catch(fail("Failed to load the sandbox status")))) return
    context.ui.dialog.show(() => <SandboxDialog context={context} sandbox={sandbox} location={location} />)
    context.ui.dialog.set({ size: "large" })
  }
  const report = async (location: LocationRef) => {
    const status = await load(location).catch(fail("Failed to load the sandbox status"))
    if (status) context.ui.toast.show(summary(status, context.ui.format.path))
  }
  const toggle = async (location: LocationRef, enabled: boolean) => {
    const status = await context.client.experimental.config
      .update({ experimental: { sandbox: { enabled } }, location: { directory: location.directory } })
      .then(() => load(location))
      .catch(fail(`Failed to ${enabled ? "enable" : "disable"} the sandbox`))
    if (!status) return
    if (status.enabled === enabled) return context.ui.toast.show(summary(status, context.ui.format.path))
    // The global config was written, but a higher-precedence config decides this location.
    context.ui.toast.show({
      title: enabled ? "Sandbox still disabled" : "Sandbox still enabled",
      message: `${status.source ? context.ui.format.path(status.source) : "A higher-precedence config"} overrides the global setting.`,
      variant: "warning",
    })
  }
  const dispose = [
    context.data.on("config.updated", (event) => {
      if (!event.location) return locations.forEach(refresh)
      const location = locations.get(event.location.directory)
      if (location) refresh(location)
    }),
    context.data.on("server.connected", () => locations.forEach(refresh)),
  ]
  const sandbox = {
    status: (location: LocationRef) => statuses[location.directory],
    refresh,
    open,
    toggle,
    /** The session's location, or the prompt's when no session is open. */
    location: (sessionID?: string): LocationRef =>
      (sessionID ? context.data.session.get(sessionID)?.location : undefined) ??
      context.location ??
      context.data.location.default(),
    run(input: string | undefined, sessionID: string | undefined) {
      const location = sandbox.location(sessionID)
      const command = (input ?? "").trim().toLowerCase().split(/\s+/)[0]
      if (command === "" || command === "config" || command === "policy") return open(location)
      if (command === "status") return report(location)
      if (command === "enable" || command === "on") return toggle(location, true)
      if (command === "disable" || command === "off") return toggle(location, false)
      context.ui.toast.show({ message: USAGE, variant: "warning" })
    },
    dispose: () => dispose.forEach((cleanup) => cleanup()),
  }
  return sandbox
}

export default Plugin.define({
  id: "opencode.sandbox",
  setup(context) {
    const sandbox = createSandbox(context)
    context.ui.slot({
      append: "prompt.footer.status",
      render: (props) => <SandboxIndicator context={context} sandbox={sandbox} sessionID={props.sessionID} />,
    })
    context.ui.slot({
      append: "app",
      render() {
        context.keymap.layer(() => ({
          mode: "global",
          commands: [
            {
              id: "sandbox.open",
              title: "Sandbox",
              description: "Show whether shell commands run in the MXC sandbox, its policy, and turn it on or off",
              group: "System",
              palette: true,
              slash: { name: "sandbox", arguments: true },
              run(input) {
                const route = context.ui.router.current()
                return sandbox.run(input, route.type === "session" ? route.sessionID : undefined)
              },
            },
          ],
        }))
        return null
      },
    })
    return sandbox.dispose
  },
})

/** Shows under the prompt while shell commands run in the sandbox, so it is never implicit. */
export function SandboxIndicator(props: { context: Plugin.Context; sandbox: Sandbox; sessionID?: string }) {
  const [hovered, setHovered] = createSignal(false)
  const location = createMemo(() => props.sandbox.location(props.sessionID), undefined, {
    equals: (previous, next) => previous.directory === next.directory,
  })
  createEffect(on(location, (current) => props.sandbox.refresh(current)))
  const enabled = () => {
    const status = props.sandbox.status(location())
    return status?.enabled ? status : undefined
  }

  return (
    <Show when={enabled()}>
      {(status) => (
        <box
          flexShrink={0}
          onMouseOver={() => setHovered(true)}
          onMouseOut={() => setHovered(false)}
          onMouseUp={() => void props.sandbox.open(location())}
        >
          <text fg={hovered() ? props.context.theme.text.base : props.context.theme.text.muted} wrapMode="none">
            <span
              style={{
                fg:
                  status().problems.length > 0
                    ? props.context.theme.text.feedback.warning.base
                    : props.context.theme.text.feedback.success.base,
              }}
            >
              ⊙{" "}
            </span>
            sandbox
          </text>
        </box>
      )}
    </Show>
  )
}

function SandboxDialog(props: { context: Plugin.Context; sandbox: Sandbox; location: LocationRef }) {
  const theme = useTheme().surface("dialog")
  const status = () => props.sandbox.status(props.location)
  const toggle = () => {
    const current = status()
    if (current) void props.sandbox.toggle(props.location, !current.enabled)
  }
  const actions = createMemo((): DialogFooterAction[] => {
    const current = status()
    if (!current) return []
    return [
      current.enabled
        ? { title: "disable", key: "d", onTrigger: toggle }
        : { title: "enable", key: "e", onTrigger: toggle },
    ]
  })

  Keymap.createLayer(() => ({
    mode: "modal",
    commands: [
      { bind: "e", title: "Enable sandbox", group: "Dialog", enabled: status()?.enabled === false, run: toggle },
      { bind: "d", title: "Disable sandbox", group: "Dialog", enabled: status()?.enabled === true, run: toggle },
    ],
  }))

  return (
    <Show when={status()}>
      {(current) => (
        <DialogLayout
          header={
            <DialogHeader title="Sandbox" gap={2}>
              <text
                fg={
                  !current().enabled
                    ? theme.text.muted
                    : current().problems.length > 0
                      ? theme.text.feedback.warning.base
                      : theme.text.feedback.success.base
                }
                flexGrow={1}
                wrapMode="none"
              >
                ⊙ {current().enabled ? "enabled" : "disabled"}
              </text>
            </DialogHeader>
          }
          footer={{ actions: { primary: actions() } }}
          legacyFooter={<DialogFooter actions={{ primary: actions() }} />}
        >
          <box gap={1}>
            <text fg={theme.text.base} wrapMode="word">
              {current().enabled && current().policy
                ? CONTAINMENTS[current().policy!.containment].detail
                : "Shell commands run on the host. Enable the sandbox to run them in a disposable MXC sandbox."}
            </text>
            <box>
              <For each={sandboxRows(current(), props.context.ui.format.path)}>
                {(row) => (
                  <box flexDirection="row" gap={2}>
                    <box width={11} flexShrink={0}>
                      <text fg={theme.text.muted}>{row.label}</text>
                    </box>
                    <box flexGrow={1} flexShrink={1} minWidth={0}>
                      <For each={row.values}>
                        {(value) => (
                          <text fg={theme.text.base} wrapMode="char">
                            {value}
                          </text>
                        )}
                      </For>
                    </box>
                  </box>
                )}
              </For>
            </box>
            <Show when={current().problems.length > 0}>
              <box>
                <For each={current().problems}>
                  {(problem) => (
                    <text fg={theme.text.feedback.warning.base} wrapMode="word">
                      ! {problem}
                    </text>
                  )}
                </For>
              </box>
            </Show>
          </box>
        </DialogLayout>
      )}
    </Show>
  )
}

/** The policy as label and value rows; host paths go through `format`. */
export function sandboxRows(status: SandboxStatus, format: (path: string) => string) {
  const source = status.source ? [{ label: "Source", values: [format(status.source)] }] : []
  const policy = status.policy
  if (!policy) return source
  const environment = [
    ...(policy.pass_env.length > 0 ? [`passes ${policy.pass_env.join(", ")}`] : []),
    ...(policy.environment.length > 0 ? [`sets ${policy.environment.join(", ")}`] : []),
  ]
  return [
    ...source,
    { label: "Containment", values: [policy.containment] },
    ...(policy.image ? [{ label: "Image", values: [policy.image] }] : []),
    // A process container runs a host shell; a microVM's shell is a guest path.
    { label: "Shell", values: [policy.containment === "processcontainer" ? format(policy.shell) : policy.shell] },
    {
      label: "Read/write",
      values: [
        `${format(policy.mount.host)}${policy.containment === "microvm" && policy.mount.guest ? ` → ${policy.mount.guest}` : ""}`,
      ],
    },
    { label: "Read-only", values: policy.readonly_paths.length > 0 ? policy.readonly_paths.map(format) : ["none"] },
    { label: "Denied", values: policy.denied_paths.length > 0 ? policy.denied_paths.map(format) : ["none"] },
    { label: "Env", values: environment.length > 0 ? [environment.join("; ")] : ["none"] },
    {
      label: "Egress",
      values: [
        `${policy.network.egress.default} by default`,
        ...policy.network.egress.allow.map((rule) => `allow ${networkRule(rule)}`),
        ...policy.network.egress.deny.map((rule) => `deny ${networkRule(rule)}`),
      ],
    },
    {
      label: "Ingress",
      values: [`${policy.network.ingress.default} by default, host loopback ${policy.network.ingress.host_loopback}`],
    },
    ...(policy.ui ? [{ label: "UI", values: [userInterface(policy.ui)] }] : []),
    { label: "Launcher", values: [policy.launcher ? format(policy.launcher) : "not found"] },
  ]
}

// MXC ignores the clipboard and input injection settings while all window access is denied.
function userInterface(ui: SandboxUi) {
  if (ui.disable) return "denied"
  return `windows allowed; clipboard ${ui.clipboard}; input injection ${ui.injection ? "allowed" : "denied"}`
}

function networkRule(rule: SandboxNetwork["egress"]["allow"][number]) {
  const peers =
    rule.to
      ?.map((peer) => (peer.except?.length ? `${peer.cidr} except ${peer.except.join(", ")}` : peer.cidr))
      .join(", ") ?? "any address"
  const ports = rule.ports
    ?.map(
      (port) =>
        `${port.protocol ?? "any"}${port.port === undefined ? "" : `/${port.port}${port.end_port === undefined ? "" : `-${port.end_port}`}`}`,
    )
    .join(", ")
  return ports ? `${peers} on ${ports}` : peers
}

function summary(status: SandboxStatus, format: (path: string) => string): ToastOptions {
  const source = status.source ? ` Set by ${format(status.source)}.` : ""
  if (!status.enabled)
    return { title: "Sandbox disabled", message: `Shell commands run on the host.${source}`, variant: "info" }
  if (status.problems.length > 0)
    return {
      title: "Sandbox enabled",
      message: `Shell commands fail before launch: ${status.problems[0]}`,
      variant: "warning",
    }
  return {
    title: "Sandbox enabled",
    message: `Shell commands run in a disposable MXC ${status.policy ? CONTAINMENTS[status.policy.containment].name : "sandbox"}.${source}`,
    variant: "success",
  }
}
