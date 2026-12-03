import type { HiveAgentView, HiveStack } from "@opencode/client"
import { TextAttributes } from "@opentui/core"
import { createMemo, For } from "solid-js"
import { useClient } from "../context/client"
import { useData } from "../context/data"
import { useHive } from "../context/hive"
import { useLocation } from "../context/location"
import { useTheme } from "../context/theme"
import { useDialog } from "../ui/dialog"
import { DialogSelect, type DialogSelectOption } from "../ui/dialog-select"
import { useToast } from "../ui/toast"
import { DialogHiveFiles } from "./dialog-hive-files"

export const hiveAcpPrefix = "acp-"
export const hiveIsAcp = (route: string) => route.startsWith(hiveAcpPrefix)

/** Marker characters appended to a route in lists. */
export const hiveMarkers = (input: { route?: string; pinned?: boolean; problem?: string }) =>
  [input.pinned ? "📌" : undefined, input.route && hiveIsAcp(input.route) ? "⇄" : undefined, input.problem ? "⚠" : undefined]
    .filter((marker) => marker !== undefined)
    .join(" ")

export function agentTitle(agent: HiveAgentView) {
  const markers = hiveMarkers({ route: agent.route, pinned: agent.pinned, problem: agent.problem })
  return `${agent.name}  ${agent.tier}  ${agent.route ?? "no route"}${markers ? "  " + markers : ""}`
}

export function stackRouteKind(status: { state: { routeKind: Record<string, "api" | "acp"> } }, stack: string) {
  return status.state.routeKind[stack] ?? "acp"
}

/** Confirmation as a two-row list so Escape pops back to the dialog below, as everywhere else in Hive. */
export function DialogHiveConfirm(props: { title: string; confirm: string; onConfirm: () => void }) {
  const dialog = useDialog()
  return (
    <DialogSelect
      title={props.title}
      renderFilter={false}
      options={[
        { title: props.confirm, value: true },
        { title: "Cancel", value: false },
      ]}
      onSelect={(option) => {
        dialog.pop()
        if (option.value) props.onConfirm()
      }}
    />
  )
}

/** Every route of every stack (API and ACP, deduplicated), then the connected models. */
export function DialogHiveRoutes(props: { title: string; current?: string; onSelect: (route: string) => void }) {
  const hive = useHive()
  const data = useData()
  const location = useLocation()
  const options = createMemo(() => {
    const seen = new Set<string>()
    const add = (route: string, description: string | undefined, category: string) => {
      if (seen.has(route)) return []
      seen.add(route)
      return [
        {
          title: hiveIsAcp(route) ? `${route} ⇄` : route,
          value: route,
          description,
          category,
        },
      ]
    }
    const stacks = (hive.status()?.stacks ?? []).flatMap((stack) =>
      Object.values(stack.tiers).flatMap((model) =>
        model ? [...model.api, ...model.acp].flatMap((route) => add(route, model.name, "Stack routes")) : [],
      ),
    )
    const connected = (data.location.model.list(location.ref) ?? []).flatMap((model) =>
      add(`${model.providerID}/${model.id}`, model.name, "Connected models"),
    )
    return [...stacks, ...connected]
  })
  return (
    <DialogSelect
      title={props.title}
      placeholder="Search routes"
      options={options()}
      current={props.current}
      onSelect={(option) => props.onSelect(option.value)}
    />
  )
}

function DialogHiveSwarms() {
  const hive = useHive()
  const client = useClient()
  const dialog = useDialog()
  const toast = useToast()
  return (
    <DialogSelect
      title="Swarm"
      renderFilter={false}
      current={hive.status()?.state.swarm ?? ""}
      options={[
        { title: "None (plain opencode)", value: "", description: "Hive off" },
        ...(hive.status()?.swarms ?? []).map((swarm) => ({
          title: swarm.builtin ? `${swarm.name} (built-in)` : swarm.name,
          value: swarm.name,
          description: swarm.description,
        })),
      ]}
      onSelect={(option) =>
        void client.api.experimental.hive
          .swarm({ location: hive.location(), name: option.value || undefined })
          .then(() => dialog.pop())
          .catch(toast.error)
      }
    />
  )
}

function DialogHiveStacks() {
  const hive = useHive()
  const client = useClient()
  const dialog = useDialog()
  const toast = useToast()
  const theme = useTheme().surface("dialog")
  const kind = (stack: HiveStack) => {
    const status = hive.status()
    return status ? stackRouteKind(status, stack.name) : "acp"
  }
  return (
    <DialogSelect
      title="Stack"
      renderFilter={false}
      current={hive.status()?.state.stack}
      options={(hive.status()?.stacks ?? []).map((stack) => {
        const broken = stack.problems.length > 0
        return {
          title: `${broken ? "⚠ " : ""}${stack.name}${stack.source === "custom" ? " (custom)" : ""}`,
          value: stack.name,
          description: broken ? stack.problems.join("; ") : stack.description,
          footer: kind(stack).toUpperCase(),
          // Disabled options would be hidden from the list, so a broken stack stays visible and is muted instead.
          fg: broken ? theme.text.muted : undefined,
        }
      })}
      actions={[
        {
          command: "dialog.hive.stack.kind",
          title: (option) => {
            const stack = hive.status()?.stacks.find((item) => item.name === option?.value)
            return stack && kind(stack) === "acp" ? "use API" : "use ACP"
          },
          bind: "r",
          onTrigger: (option) => {
            const stack = hive.status()?.stacks.find((item) => item.name === option.value)
            if (!stack) return
            void client.api.experimental.hive
              .routeKind({
                location: hive.location(),
                stack: stack.name,
                kind: kind(stack) === "acp" ? "api" : "acp",
              })
              .catch(toast.error)
          },
        },
      ]}
      onSelect={(option) => {
        const stack = hive.status()?.stacks.find((item) => item.name === option.value)
        if (stack && stack.problems.length > 0)
          return toast.show({ variant: "warning", title: stack.name, message: stack.problems.join("\n") })
        void client.api.experimental.hive
          .stack({ location: hive.location(), name: option.value })
          .then(() => dialog.pop())
          .catch(toast.error)
      }}
    />
  )
}

function DialogHiveRemove() {
  const hive = useHive()
  const client = useClient()
  const dialog = useDialog()
  const toast = useToast()
  const options = (): DialogSelectOption<{ kind: "swarm" | "stack"; name: string }>[] => [
    ...(hive.status()?.swarms ?? [])
      .filter((swarm) => !swarm.builtin)
      .map((swarm) => ({ title: swarm.name, value: { kind: "swarm" as const, name: swarm.name }, category: "Swarms" })),
    ...(hive.status()?.stacks ?? [])
      .filter((stack) => stack.source === "custom")
      .map((stack) => ({ title: stack.name, value: { kind: "stack" as const, name: stack.name }, category: "Stacks" })),
  ]
  return (
    <DialogSelect
      title="Remove a custom swarm or stack"
      renderFilter={false}
      options={options()}
      emptyView={<text>Only custom swarms and stacks can be removed.</text>}
      onSelect={(option) =>
        dialog.push(() => (
          <DialogHiveConfirm
            title={`Remove ${option.value.kind} ${option.value.name}?`}
            confirm="Remove"
            onConfirm={() =>
              void client.api.experimental.hive
                .remove({ location: hive.location(), ...option.value })
                .then(() => dialog.pop())
                .catch(toast.error)
            }
          />
        ))
      }
    />
  )
}

export function DialogHive() {
  const hive = useHive()
  const client = useClient()
  const dialog = useDialog()
  const toast = useToast()
  const theme = useTheme().surface("dialog")
  const status = () => hive.status()
  const agents = () => status()?.agents ?? []
  const feedback = useTheme().text.feedback

  const title = () => {
    const current = status()
    const stack = current?.state.stack
    const kind = current && stack ? ` (${stackRouteKind(current, stack).toUpperCase()})` : ""
    return `Hive  swarm: ${current?.state.swarm ?? "None"} ▾  stack: ${stack ?? "none"} ▾${kind}`
  }

  // Harnesses that are installed but cannot be used yet, so an ACP route to them would fail.
  const harnessProblems = () =>
    (status()?.harnesses ?? []).flatMap((harness) => {
      const message =
        harness.found && harness.signedIn === false
          ? `Not signed in: run \`${harness.command} --login\` once`
          : harness.problem
      return message ? [`⚠ ${harness.id}: ${message}`] : []
    })

  const options = createMemo(() =>
    agents().map((agent) => ({
      title: agentTitle(agent),
      value: agent.id,
      details: [agent.description ?? agent.role, ...(agent.problem ? [`⚠ ${agent.problem}`] : [])],
      category: agent.orchestrator
        ? "Orchestrators (shift+tab)"
        : `Subagents${status()?.maxParallel ? ` (max ${status()?.maxParallel} parallel)` : ""}`,
    })),
  )

  const pin = (agent: HiveAgentView) =>
    dialog.push(() => (
      <DialogHiveRoutes
        title={`Route for ${agent.name}`}
        current={agent.route}
        onSelect={(route) =>
          void client.api.experimental.hive
            .pin({ location: hive.location(), agent: agent.name, route })
            .then(() => dialog.pop())
            .catch(toast.error)
        }
      />
    ))

  return (
    <DialogSelect
      title={title()}
      titleView={
        <box flexDirection="column">
          <text attributes={TextAttributes.BOLD} fg={theme.text.base}>
            {title()}
          </text>
          <For each={harnessProblems()}>{(line) => <text fg={feedback.warning.base}>{line}</text>}</For>
        </box>
      }
      renderFilter={false}
      wrapDetails
      options={options()}
      emptyView={<text fg={theme.text.muted}>No swarm is active. Press s to select one.</text>}
      onSelect={(option) => {
        const agent = agents().find((item) => item.id === option.value)
        if (agent) pin(agent)
      }}
      actions={[
        {
          command: "dialog.hive.swarm",
          title: "swarm",
          bind: "s",
          selection: "none",
          onTrigger: () => dialog.push(() => <DialogHiveSwarms />),
        },
        {
          command: "dialog.hive.stack",
          title: "stack",
          bind: "t",
          selection: "none",
          onTrigger: () => dialog.push(() => <DialogHiveStacks />),
        },
        {
          command: "dialog.hive.profile.add",
          title: "add profile",
          bind: "a",
          selection: "none",
          onTrigger: () => dialog.push(() => <DialogHiveFiles kind="swarm" />),
        },
        {
          command: "dialog.hive.stack.add",
          title: "add stack",
          bind: "k",
          selection: "none",
          onTrigger: () => dialog.push(() => <DialogHiveFiles kind="stack" />),
        },
        {
          command: "dialog.hive.remove",
          title: "remove",
          bind: "x",
          selection: "none",
          onTrigger: () => dialog.push(() => <DialogHiveRemove />),
        },
      ]}
    />
  )
}
