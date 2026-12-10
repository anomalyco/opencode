export * as UsageLimits from "./usage-limits.js"

import { Schema } from "effect"
import { Model } from "./model.js"
import { Money } from "./money.js"
import { Provider } from "./provider.js"
import { optional } from "./schema.js"

const Percent = Schema.Finite.check(Schema.isBetween({ minimum: 0, maximum: 100 }))
const Instant = Schema.Finite.annotate({ description: "Milliseconds since the Unix epoch" })

/** One window of the OpenCode Go allowance. */
export interface Meter extends Schema.Schema.Type<typeof Meter> {}
export const Meter = Schema.Struct({
  /** How much of the window's allowance is used. */
  percent: Percent,
  /** Go refuses requests until the window resets. */
  limited: Schema.Boolean,
  resetsAt: Instant,
}).annotate({ identifier: "UsageLimits.Meter" })

/** The OpenCode Go allowance of a workspace the member subscribes to Go in. */
export interface Go extends Schema.Schema.Type<typeof Go> {}
export const Go = Schema.Struct({
  rolling: Meter,
  weekly: Meter,
  monthly: Meter,
}).annotate({ identifier: "UsageLimits.Go" })

/** A model a budget covers, by the IDs OpenCode knows it by. */
export interface BudgetModel extends Schema.Schema.Type<typeof BudgetModel> {}
export const BudgetModel = Schema.Struct({
  providerID: Provider.ID,
  modelID: Model.ID,
  name: Schema.String,
  /** What a per-model budget's member has spent on this model this month. */
  spent: Money.USD.pipe(optional),
}).annotate({ identifier: "UsageLimits.BudgetModel" })

/** A monthly spend limit the OpenCode Console workspace sets on the member. */
export interface Budget extends Schema.Schema.Type<typeof Budget> {}
export const Budget = Schema.Struct({
  id: Schema.String,
  limit: Money.USD,
  /** The member's spend this month, or the pooled spend of a combined budget; per model, the most on one model. */
  spent: Money.USD,
  /** `each` limits every member separately; `combined` pools everyone's spend against one limit. */
  scope: Schema.Literals(["each", "combined"]),
  /** `set` counts spend across the budget's models; `model` limits each model separately. */
  per: Schema.Literals(["set", "model"]),
  /** `all` covers every model and billable service; `models` covers only `models`. */
  coverage: Schema.Literals(["all", "models"]),
  models: Schema.Array(BudgetModel),
  /** The vendors whose models the budget counts, by name; empty when it doesn't count by vendor. */
  vendors: Schema.Array(Schema.String),
  /** The input price per 1M tokens from which the budget counts a model, when it sets one. */
  inputPriceAtLeast: Money.USDPerMillionTokens.pipe(optional),
  /** The budget counts models picked one by one, rather than by vendor or price. */
  picked: Schema.Boolean,
  /** Everyone in the workspace pools spend against it, so reaching it pauses model use for all of them. */
  shared: Schema.Boolean,
  resetsAt: Instant,
}).annotate({ identifier: "UsageLimits.Budget" })

/** How much of a limit is used: a share of a window, dollars of a budget, or a count of requests or credits. */
export type Amount = Schema.Schema.Type<typeof Amount>
export const Amount = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("percent"), percent: Percent }),
  /** Without a limit, only what was spent. */
  Schema.Struct({ kind: Schema.Literal("money"), spent: Money.USD, limit: Money.USD.pipe(optional) }),
  Schema.Struct({ kind: Schema.Literal("count"), used: Schema.Finite, limit: Schema.Finite, unit: Schema.String }),
]).annotate({ identifier: "UsageLimits.Amount" })

/**
 * One limit a provider reports for the signed-in account: a 5-hour window, a key's monthly budget, a team's budget.
 * Every provider fills the same shape, so every client shows them the same way.
 */
export interface Limit extends Schema.Schema.Type<typeof Limit> {}
export const Limit = Schema.Struct({
  id: Schema.String,
  /** What it limits, in the provider's words: "5-hour", "Weekly", "Your key", "Team Platform". */
  name: Schema.String,
  /** `you` counts only the member's own use; `shared` pools others' use against it too. */
  scope: Schema.Literals(["you", "shared"]),
  /** Who else spends against a shared limit, in words: "everyone in Acme", "the Platform team". */
  sharedWith: Schema.String.pipe(optional),
  amount: Amount,
  /** The provider refuses requests until it resets. */
  limited: Schema.Boolean,
  /** Past a soft limit the provider set: still serving, but worth a warning. */
  warning: Schema.Boolean.pipe(optional),
  /** How long the window is, so clients can tell a 5-hour window from a weekly one without its name. */
  window: Schema.Finite.annotate({ description: "Milliseconds" }).pipe(optional),
  resetsAt: Instant.pipe(optional),
  /** Who set it, when not the account's provider itself: "Acme admins" for a Console policy, "LiteLLM" upstream. */
  setBy: Schema.String.pipe(optional),
  /** The account's providers it covers, when not all of them. */
  providers: Schema.Array(Provider.ID).pipe(optional),
  /** The models it covers, when not every model of its providers. */
  models: Schema.Array(Schema.Struct({ providerID: Provider.ID, modelID: Model.ID, name: Schema.String })).pipe(
    optional,
  ),
}).annotate({ identifier: "UsageLimits.Limit" })

/**
 * The usage one signed-in account reports. An account can serve several providers: a Console workspace serves Zen, Go
 * and the workspace's own connections (a LiteLLM gateway behind Console), and reports their limits together.
 */
export interface Account extends Schema.Schema.Type<typeof Account> {}
export const Account = Schema.Struct({
  id: Schema.String,
  /** The providers whose models it serves. */
  providers: Schema.Array(Provider.ID),
  /** The provider's or plan's name: "OpenCode Go", "LiteLLM", "ChatGPT Pro". */
  name: Schema.String,
  /** Who is signed in, as the provider's connection labels it: "maria@acme.dev · Platform". */
  label: Schema.String.pipe(optional),
  /** Prepaid credit left, for providers that bill from a balance. */
  balance: Money.USD.pipe(optional),
  /** Where the provider shows this account's usage in full. */
  url: Schema.String.pipe(optional),
  limits: Schema.Array(Limit),
  checkedAt: Instant,
}).annotate({ identifier: "UsageLimits.Account" })

/** The usage limits of the OpenCode Console workspace a location is signed in to. */
export interface Info extends Schema.Schema.Type<typeof Info> {}
export const Info = Schema.Struct({
  workspace: Schema.Struct({
    id: Schema.String,
    name: Schema.String.pipe(optional),
    /** The member's usage page in OpenCode Console. */
    usageURL: Schema.String,
  }),
  go: Go.pipe(optional),
  budgets: Schema.Array(Budget),
}).annotate({ identifier: "UsageLimits.Info" })
