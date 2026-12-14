export * as UsageAccounts from "./usage-accounts.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Context, Duration, Effect, Layer } from "effect"
import { Flag } from "./flag.js"
import { ProviderRefresh } from "./plugin/provider/refresh.js"
import { Provider } from "./provider.js"
import { State } from "./state.js"
import { UsageLimits } from "./usage-limits.js"

export type Account = UsageLimits.Account
export type Limit = UsageLimits.Limit

/** Reads what one provider reports for the account it is signed in with. A failure hides that provider's usage. */
export interface Reader {
  readonly id: string
  readonly read: () => Effect.Effect<readonly Account[], unknown>
}

export type Editor = {
  readonly add: (reader: Reader) => void
  readonly remove: (id: string) => void
}

export interface Interface extends State.Transformable<Editor> {
  /** Every signed-in account's usage and limits, from OpenCode Console and every provider that reports them. */
  readonly list: () => Effect.Effect<readonly Account[]>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/UsageAccounts") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const flags = yield* Flag.Service
    const limits = yield* UsageLimits.Service
    const providers = yield* Provider.Service
    const state = State.create<Map<string, Reader>, Editor>({
      initial: () => new Map(),
      editor: (readers) => ({
        add: (reader) => readers.set(reader.id, reader),
        remove: (id) => readers.delete(id),
      }),
    })

    const console = Effect.fnUntraced(function* () {
      const info = yield* limits.get()
      if (!info) return []
      const served = (yield* providers.all()).filter(
        (provider) => provider.integrationID === "opencode" && provider.id !== "opencode-go",
      )
      return fromConsole(
        info,
        served.map((provider) => provider.id),
      )
    })

    return Service.of({
      transform: state.transform,
      reload: state.reload,
      list: Effect.fn("UsageAccounts.list")(function* () {
        if (!(yield* flags.enabled("usage_accounts"))) return []
        const read = (effect: Effect.Effect<readonly Account[], unknown>) =>
          effect.pipe(
            Effect.timeout(Duration.seconds(15)),
            Effect.catchCause(() => Effect.succeed([] as readonly Account[])),
          )
        const results = yield* Effect.all(
          [read(console()), ...Array.from(state.get().values(), (reader) => read(reader.read()))],
          { concurrency: "unbounded" },
        )
        return results.flat()
      }),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Flag.node, UsageLimits.node, Provider.node],
})

// Opening the picker and then /usage should share one subscription check, including the Claude process.
export const subscription = Effect.fn("UsageAccounts.subscription")(function* (
  id: string,
  read: Effect.Effect<readonly Account[], unknown>,
) {
  const service = yield* Service
  const [cached, invalidate] = yield* Effect.cachedInvalidateWithTTL(read, "30 seconds")
  yield* ProviderRefresh.onSwitch(id, invalidate)
  yield* service.transform((editor) => editor.add({ id, read: () => cached }))
})

const hour = 3_600_000

/** OpenCode Go's allowance and the Console workspace's budgets, as two accounts. */
export function fromConsole(info: UsageLimits.Info, served: readonly Provider.ID[]): Account[] {
  const workspace = info.workspace.name
  const label = workspace ? { label: workspace } : {}
  const allowance = info.go
  const go: Account[] = allowance
    ? [
        {
          id: "opencode-go",
          providers: [Provider.ID.make("opencode-go")],
          name: "OpenCode Go",
          ...label,
          url: info.workspace.usageURL,
          checkedAt: Date.now(),
          limits: (
            [
              ["rolling", "5-hour", 5 * hour],
              ["weekly", "Weekly", 7 * 24 * hour],
              ["monthly", "Monthly", 30 * 24 * hour],
            ] as const
          ).map(([id, name, window]) => ({
            id,
            name,
            scope: "you" as const,
            amount: { kind: "percent" as const, percent: allowance[id].percent },
            limited: allowance[id].limited,
            window,
            resetsAt: allowance[id].resetsAt,
          })),
        },
      ]
    : []
  if (info.budgets.length === 0) return go
  return [
    ...go,
    {
      id: "opencode",
      providers: [...served],
      name: "OpenCode Console",
      ...label,
      url: info.workspace.usageURL,
      checkedAt: Date.now(),
      limits: info.budgets.map((budget) => ({
        id: budget.id,
        name: budgetName(budget),
        scope: budget.scope === "each" ? ("you" as const) : ("shared" as const),
        ...(budget.scope === "combined"
          ? { sharedWith: budget.shared ? `everyone in ${workspace ?? "the workspace"}` : "your group" }
          : {}),
        setBy: workspace ? `${workspace} admins` : "workspace admins",
        amount: { kind: "money" as const, spent: budget.spent, limit: budget.limit },
        limited: budget.spent >= budget.limit,
        resetsAt: budget.resetsAt,
        ...(budget.coverage === "models"
          ? {
              models: budget.models.map((model) => ({
                providerID: model.providerID,
                modelID: model.modelID,
                name: model.name,
              })),
            }
          : {}),
      })),
    },
  ]
}

function budgetName(budget: UsageLimits.Info["budgets"][number]) {
  const each = budget.per === "model" ? "Each " : ""
  if (budget.coverage === "all") return budget.per === "model" ? "Each model" : "All spend"
  if (budget.vendors.length > 0) return `${each}${budget.vendors.join(", ")} model${each ? "" : "s"}`
  if (budget.inputPriceAtLeast !== undefined)
    return `${each ? "Each model" : "Models"} from $${budget.inputPriceAtLeast} per 1M input`
  return budget.models.map((model) => model.name).join(", ") || "Models"
}
