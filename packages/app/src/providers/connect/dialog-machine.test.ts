import { expect, test } from "bun:test"
import {
  createProviderDialogState,
  providerBackTarget,
  selectProviderDialogView,
  transitionProviderDialog,
  type ProviderAccounts,
  type ProviderCatalogSnapshot,
  type ProviderDialogEffect,
  type ProviderDialogEvent,
  type ProviderDialogState,
} from "./dialog-machine"
import type { ProviderAuthorization, ProviderConnectEvent, ProviderConnectMethod } from "./machine"

const key: ProviderConnectMethod = { type: "key", label: "API key" }

const oauth: ProviderConnectMethod = { id: "device", type: "oauth", label: "Sign in" }

const external: ProviderConnectMethod = { id: "claude-login", type: "external", label: "Claude Agent" }

// OpenCode's first screen for [oauth, key]: the account sign-in, with the API key as the way out.
const CONSOLE_START = { kind: "console-start", signIn: 0, apiKey: 1 } as const

const none: ProviderAccounts = { count: 0, activeID: undefined, problem: false }

const accounts = (count: number, problem = false): ProviderAccounts => ({
  count,
  activeID: count > 0 ? "cred_1" : undefined,
  problem,
})

const authorization = (attemptID: string): ProviderAuthorization => ({
  attemptID,
  url: `https://auth.example.test/device?user_code=${attemptID}`,
  instructions: "",
  mode: "auto",
  time: { created: 0, expires: 1 },
})

type Run = { state: ProviderDialogState; effects: ProviderDialogEffect[] }

function replay(
  events: ProviderDialogEvent[],
  from: ProviderDialogState = createProviderDialogState({ standalone: false }),
) {
  return events.reduce<Run>(
    (result, event) => {
      const next = transitionProviderDialog(result.state, event)

      return { state: next.state, effects: [...next.effects] }
    },
    { state: from, effects: [] },
  )
}

const selected = (provider: string, fromPicker: boolean, list = none): ProviderDialogEvent => ({
  type: "provider.selected",
  provider,
  fromPicker,
  accounts: list,
})

// Clicks the nearest linked breadcrumb, the way the header goes back one step.
const goBack = (state: ProviderDialogState): ProviderDialogEvent => ({
  type: "navigate",
  target: providerBackTarget(state) ?? "picker",
})

function provider(state: ProviderDialogState) {
  if (state.status !== "provider") throw new Error(`expected a provider step, got ${state.status}`)

  return state
}

// Builds a sign-in result the way the driver does: tagged with the session and provider of the effect that asked.
function result(state: ProviderDialogState, event: ProviderConnectEvent, catalog?: ProviderCatalogSnapshot) {
  const current = provider(state)

  return {
    type: "connect.result",
    session: current.session,
    provider: current.provider,
    event,
    catalog,
  } satisfies ProviderDialogEvent
}

const loaded = (state: ProviderDialogState, methods: ProviderConnectMethod[]) =>
  result(state, { type: "integration.loaded", attempt: 0, catalog: { methods }, manual: false })

type SignInEffect = Extract<ProviderDialogEffect, { type: "connect.effect" }>["effect"]

function connectEffect<K extends SignInEffect["type"]>(effects: readonly ProviderDialogEffect[], type: K) {
  const found = effects
    .flatMap((effect): SignInEffect[] => (effect.type === "connect.effect" ? [effect.effect] : []))
    .find((effect): effect is Extract<SignInEffect, { type: K }> => effect.type === type)

  if (!found) throw new Error(`expected a ${type} effect`)

  return found
}

const types = (effects: readonly ProviderDialogEffect[]) =>
  effects.map((effect) => (effect.type === "connect.effect" ? `connect.${effect.effect.type}` : effect.type))

// Picks `provider` with a lone OAuth method and waits on its browser sign-in.
function waitingOAuth(name: string, methods = [oauth]) {
  const picked = replay([selected(name, true)])
  const started = replay([loaded(picked.state, methods)], picked.state)
  const start = connectEffect(started.effects, "start")

  return replay(
    [result(started.state, { type: "oauth.started", attempt: start.attempt, authorization: authorization("att_1") })],
    started.state,
  )
}

// Signs in to the Console with OAuth until the catalogs refresh; returns the refresh attempt.
function refreshingConsole() {
  const opened = replay([selected("opencode", false)])
  const choosing = replay([loaded(opened.state, [oauth, key])], opened.state)
  const started = replay([{ type: "connect.input", event: { type: "method.selected", index: 0 } }], choosing.state)
  const start = connectEffect(started.effects, "start")

  const waiting = replay(
    [result(started.state, { type: "oauth.started", attempt: start.attempt, authorization: authorization("att_1") })],
    started.state,
  )

  const poll = connectEffect(waiting.effects, "poll")

  const refreshing = replay(
    [result(waiting.state, { type: "polled", attempt: poll.attempt, outcome: { status: "complete" } })],
    waiting.state,
  )

  return { ...refreshing, attempt: connectEffect(refreshing.effects, "refresh").attempt }
}

function consoleWithoutModels() {
  const refreshing = refreshingConsole()

  return replay(
    [result(refreshing.state, { type: "refresh.succeeded", attempt: refreshing.attempt }, { hasModels: false })],
    refreshing.state,
  )
}

const pick = (index: number): ProviderDialogEvent => ({
  type: "connect.input",
  event: { type: "method.selected", index },
})

test("Back from a pending OAuth sign-in to the provider list allows backdrop dismiss again and cancels the attempt", () => {
  const waiting = waitingOAuth("github-copilot")
  expect(selectProviderDialogView(waiting.state).preventBackdropDismiss).toBe(true)

  const back = replay([goBack(waiting.state)], waiting.state)

  expect(back.state.status).toBe("picker")
  expect(selectProviderDialogView(back.state).preventBackdropDismiss).toBe(false)
  expect(connectEffect(back.effects, "cancel")).toEqual({ type: "cancel", target: "oauth", attemptID: "att_1" })
  expect(back.effects).toContainEqual({ type: "controller.sync", provider: undefined })
})

test("Back from a Console connection without models returns to the sign-in methods", () => {
  const empty = consoleWithoutModels()
  expect(selectProviderDialogView(empty.state).body).toEqual({ kind: "no-models", refreshing: false })
  expect(types(empty.effects)).toEqual(["connected.notify", "models.reveal", "toast.connected"])

  const methods = replay([goBack(empty.state)], empty.state)
  expect(selectProviderDialogView(methods.state).body).toEqual(CONSOLE_START)
  expect(selectProviderDialogView(methods.state).crumbs).toEqual([
    { kind: "root", target: "picker" },
    { kind: "provider", target: undefined },
  ])

  expect(replay([goBack(methods.state)], methods.state).state.status).toBe("picker")
})

test("Back from a failed Console refresh returns to the sign-in methods", () => {
  const empty = consoleWithoutModels()
  const refreshing = replay([{ type: "connect.input", event: { type: "refresh" } }], empty.state)
  expect(selectProviderDialogView(refreshing.state).body).toEqual({ kind: "no-models", refreshing: true })
  const attempt = connectEffect(refreshing.effects, "refresh").attempt

  const failed = replay(
    [result(refreshing.state, { type: "refresh.failed", attempt, error: "Could not refresh" })],
    refreshing.state,
  )

  expect(selectProviderDialogView(failed.state).body).toEqual({ kind: "failed" })
  expect(selectProviderDialogView(failed.state).crumbs).toEqual([
    { kind: "root", target: "picker" },
    { kind: "provider", target: "methods" },
  ])

  expect(selectProviderDialogView(replay([goBack(failed.state)], failed.state).state).body).toEqual(CONSOLE_START)
})

test("OpenCode starts on the account sign-in, and its API key step leads back to it", () => {
  const opened = replay([selected("opencode", false)])
  const start = replay([loaded(opened.state, [oauth, key])], opened.state)
  expect(selectProviderDialogView(start.state).body).toEqual(CONSOLE_START)

  const entering = replay([{ type: "connect.input", event: { type: "method.selected", index: 1 } }], start.state)
  expect(selectProviderDialogView(entering.state).body).toEqual({ kind: "console-key", signIn: 0 })

  const signIn = replay([{ type: "connect.input", event: { type: "method.selected", index: 0 } }], entering.state)
  expect(connectEffect(signIn.effects, "start").method).toEqual(oauth)
  expect(selectProviderDialogView(signIn.state).body).toEqual({ kind: "busy" })
})

test("Back from an external sign-in started from Add account returns to the methods, then the accounts", () => {
  const picked = replay([selected("anthropic", true, accounts(1))])
  const listed = replay([loaded(picked.state, [key, external])], picked.state)
  const methods = replay([{ type: "account.add" }], listed.state)
  expect(selectProviderDialogView(methods.state).body.kind).toBe("methods")

  const started = replay([pick(1)], methods.state)
  const start = connectEffect(started.effects, "start")
  expect(start.method).toEqual(external)
  expect(selectProviderDialogView(started.state).body).toEqual({ kind: "busy" })
  expect(selectProviderDialogView(started.state).crumbs).toEqual([
    { kind: "root", target: "picker" },
    { kind: "provider", target: "methods" },
  ])

  const again = replay([goBack(started.state)], started.state)
  expect(selectProviderDialogView(again.state).body.kind).toBe("methods")

  const back = replay([goBack(again.state)], again.state)
  expect(selectProviderDialogView(back.state).frame).toBe("accounts")

  // The server still saves the connection, so its late result only reloads the catalogs.
  const late = replay([result(back.state, { type: "external.saved", attempt: start.attempt })], back.state)
  expect(late.state).toBe(back.state)
  expect(types(late.effects)).toEqual(["connect.sync"])
})

test("an external sign-in the server rejects keeps its method and error, and can run again", () => {
  const picked = replay([selected("anthropic", false)])
  const methods = replay([loaded(picked.state, [key, external])], picked.state)
  const started = replay([pick(1)], methods.state)
  const start = connectEffect(started.effects, "start")

  const failed = replay(
    [result(started.state, { type: "start.failed", attempt: start.attempt, error: "Claude Code is not installed." })],
    started.state,
  )

  const view = selectProviderDialogView(failed.state)
  expect(view.body).toEqual({ kind: "failed" })
  expect(view.connect).toMatchObject({ method: external, error: "Claude Code is not installed." })
  expect(types(failed.effects)).not.toContain("connected.notify")

  const again = replay([{ type: "connect.input", event: { type: "retry" } }], failed.state)
  expect(connectEffect(again.effects, "start").method).toEqual(external)
  expect(selectProviderDialogView(again.state).body).toEqual({ kind: "busy" })
})

test("a second Remove click sends one request, and a late final removal after Back does not close the dialog", () => {
  const picked = replay([selected("openai", true, accounts(2))])
  const listed = replay([loaded(picked.state, [key])], picked.state)

  const removing = replay(
    [
      { type: "account.remove.prompted", accountID: "cred_2" },
      { type: "account.remove.confirmed", accountID: "cred_2" },
    ],
    listed.state,
  )

  const remove = removing.effects.find((effect) => effect.type === "account.remove")

  if (remove?.type !== "account.remove") throw new Error("expected an account.remove effect")
  expect(selectProviderDialogView(removing.state).body).toMatchObject({ kind: "accounts", busy: true, canAdd: false })

  const second = replay([{ type: "account.remove.confirmed", accountID: "cred_2" }], removing.state)
  expect(second.state).toBe(removing.state)
  expect(second.effects).toEqual([])

  const back = replay([goBack(removing.state)], removing.state)

  const late = replay(
    [
      { type: "accounts.synced", accounts: none },
      { type: "account.remove.settled", session: remove.session, attempt: remove.attempt },
    ],
    back.state,
  )

  expect(late.state).toBe(back.state)
  expect(late.effects).toEqual([])
})

test("removing the last account closes the dialog once the removal settles", () => {
  const picked = replay([selected("openai", true, accounts(1))])

  const removing = replay(
    [
      loaded(picked.state, [key]),
      { type: "account.remove.prompted", accountID: "cred_1" },
      { type: "account.remove.confirmed", accountID: "cred_1" },
    ],
    picked.state,
  )

  const remove = removing.effects.find((effect) => effect.type === "account.remove")

  if (remove?.type !== "account.remove") throw new Error("expected an account.remove effect")
  expect(remove.final).toBe(true)

  // The refresh inside the removal lists no accounts before the removal settles; the list stays until then.
  const synced = replay([{ type: "accounts.synced", accounts: none }], removing.state)
  expect(selectProviderDialogView(synced.state).frame).toBe("accounts")

  const settled = replay(
    [{ type: "account.remove.settled", session: remove.session, attempt: remove.attempt }],
    synced.state,
  )

  expect(settled.effects).toEqual([{ type: "dialog.close" }])
  expect(replay([goBack(settled.state)], settled.state).state).toBe(settled.state)
})

test("a switch that settles after another switch started is ignored", () => {
  const picked = replay([selected("openai", true, accounts(3))])

  const first = replay(
    [loaded(picked.state, [key]), { type: "account.activate.requested", accountID: "cred_2" }],
    picked.state,
  )

  const activate = first.effects.find((effect) => effect.type === "account.activate")

  if (activate?.type !== "account.activate") throw new Error("expected an account.activate effect")
  expect(selectProviderDialogView(first.state).body).toMatchObject({ activeID: "cred_2", busy: true })

  const stale = replay(
    [{ type: "account.activate.settled", session: activate.session, attempt: activate.attempt + 1 }],
    first.state,
  )

  expect(stale.state).toBe(first.state)

  const done = replay(
    [{ type: "account.activate.settled", session: activate.session, attempt: activate.attempt }],
    first.state,
  )

  expect(selectProviderDialogView(done.state).body).toMatchObject({ busy: false, activeID: "cred_1" })
})

test("a credential saved after the dialog moved to another provider only reloads the catalogs", () => {
  const picked = replay([selected("openrouter", true)])

  const submitting = replay(
    [loaded(picked.state, [key]), { type: "connect.input", event: { type: "entry.submitted", value: "sk-late" } }],
    picked.state,
  )

  const submit = connectEffect(submitting.effects, "submit")
  const session = provider(submitting.state).session

  const other = replay([goBack(submitting.state), selected("anthropic", true)], submitting.state)

  const late = replay(
    [
      {
        type: "connect.result",
        session,
        provider: "openrouter",
        event: { type: "submit.succeeded", attempt: submit.attempt },
      },
    ],
    other.state,
  )

  expect(late.state).toBe(other.state)
  expect(late.effects).toEqual([{ type: "connect.effect", session, provider: "openrouter", effect: { type: "sync" } }])

  const opened = replay(
    [
      {
        type: "connect.result",
        session,
        provider: "openrouter",
        event: { type: "oauth.started", attempt: 1, authorization: authorization("att_late") },
      },
    ],
    other.state,
  )

  expect(opened.effects).toEqual([
    {
      type: "connect.effect",
      session,
      provider: "openrouter",
      effect: { type: "cancel", target: "oauth", attemptID: "att_late" },
    },
  ])
})

test("Refresh on a Console connection without models continues to the models once they load", () => {
  const empty = consoleWithoutModels()

  const refreshing = replay([{ type: "connect.input", event: { type: "refresh" } }], empty.state)
  const attempt = connectEffect(refreshing.effects, "refresh").attempt

  const models = replay(
    [result(refreshing.state, { type: "refresh.succeeded", attempt }, { hasModels: true })],
    refreshing.state,
  )

  const view = selectProviderDialogView(models.state)
  expect(view.frame).toBe("models")
  expect(view.preventBackdropDismiss).toBe(false)
  expect(types(models.effects)).toEqual(["connected.notify", "models.reveal", "toast.connected"])
})

test("a connection without models closes the dialog", () => {
  const picked = replay([selected("openrouter", true)])

  const submitting = replay(
    [loaded(picked.state, [key]), { type: "connect.input", event: { type: "entry.submitted", value: "sk-1" } }],
    picked.state,
  )

  const refreshing = replay(
    [
      result(submitting.state, {
        type: "submit.succeeded",
        attempt: connectEffect(submitting.effects, "submit").attempt,
      }),
    ],
    submitting.state,
  )

  const done = replay(
    [
      result(
        refreshing.state,
        { type: "refresh.succeeded", attempt: connectEffect(refreshing.effects, "refresh").attempt },
        { hasModels: false },
      ),
    ],
    refreshing.state,
  )

  expect(types(done.effects)).toEqual(["connected.notify", "models.reveal", "toast.connected", "dialog.close"])
  // The key form stays while the dialog animates out, and takes no more input.
  expect(selectProviderDialogView(done.state).body).toEqual({ kind: "key" })
  expect(replay([goBack(done.state)], done.state).state).toBe(done.state)
})

test("a sign-in with a preset model selects it and closes instead of opening the models step", () => {
  const picked = replay([selected("google-ai-plan", true)])

  const submitting = replay(
    [loaded(picked.state, [key]), { type: "connect.input", event: { type: "entry.submitted", value: "sk-1" } }],
    picked.state,
  )

  const refreshing = replay(
    [
      result(submitting.state, {
        type: "submit.succeeded",
        attempt: connectEffect(submitting.effects, "submit").attempt,
      }),
    ],
    submitting.state,
  )

  const selection = { providerID: "google-ai-plan", modelID: "gemini-4-hydrogen", variant: "high" }

  const done = replay(
    [
      result(
        refreshing.state,
        { type: "refresh.succeeded", attempt: connectEffect(refreshing.effects, "refresh").attempt },
        { hasModels: true, signInModel: selection },
      ),
    ],
    refreshing.state,
  )

  expect(done.effects.slice(-2)).toEqual([{ type: "dialog.close" }, { type: "model.apply", selection }])
  expect(types(done.effects)).toEqual([
    "connected.notify",
    "models.reveal",
    "toast.connected",
    "dialog.close",
    "model.apply",
  ])
  expect(replay([{ type: "disposed" }], done.state).state).toMatchObject({ status: "disposed", completed: true })
})

test("confirming a model closes once and keeps the outcome through disposal", () => {
  const empty = consoleWithoutModels()
  const refreshing = replay([{ type: "connect.input", event: { type: "refresh" } }], empty.state)

  const models = replay(
    [
      result(
        refreshing.state,
        { type: "refresh.succeeded", attempt: connectEffect(refreshing.effects, "refresh").attempt },
        { hasModels: true },
      ),
    ],
    refreshing.state,
  )

  const selection = { providerID: "opencode", modelID: "small" }

  const confirmed = replay([{ type: "model.confirmed", selection }], models.state)
  expect(confirmed.effects).toEqual([{ type: "dialog.close" }, { type: "model.apply", selection }])
  expect(replay([{ type: "model.confirmed", selection }], confirmed.state).effects).toEqual([])

  const disposed = replay([{ type: "disposed" }], confirmed.state)
  expect(disposed.state).toMatchObject({ status: "disposed", completed: true })
})

test("closing the models step without a pick applies no model", () => {
  const empty = consoleWithoutModels()
  const refreshing = replay([{ type: "connect.input", event: { type: "refresh" } }], empty.state)

  const models = replay(
    [
      result(
        refreshing.state,
        { type: "refresh.succeeded", attempt: connectEffect(refreshing.effects, "refresh").attempt },
        { hasModels: true },
      ),
    ],
    refreshing.state,
  )

  expect(selectProviderDialogView(models.state).body).toEqual({ kind: "models" })

  const disposed = replay([{ type: "disposed" }], models.state)
  expect(disposed.effects).toEqual([])
  expect(disposed.state).toMatchObject({ status: "disposed", completed: false })
})

test("closing the dialog during a sign-in cancels it", () => {
  const waiting = waitingOAuth("github-copilot")
  const disposed = replay([{ type: "disposed" }], waiting.state)

  expect(disposed.state.status).toBe("disposed")
  expect(types(disposed.effects)).toEqual(["connect.poll.stop", "connect.cancel"])
  expect(replay([selected("openai", true)], disposed.state).state).toBe(disposed.state)
})

test("a ChatGPT token sharing sign-in shows the welcome on close", () => {
  const sharing: ProviderConnectMethod = { id: "chatgpt-token-sharing", type: "oauth", label: "ChatGPT" }
  const waiting = waitingOAuth("openai", [sharing])
  const poll = connectEffect(waiting.effects, "poll")

  const refreshing = replay(
    [result(waiting.state, { type: "polled", attempt: poll.attempt, outcome: { status: "complete" } })],
    waiting.state,
  )

  const done = replay(
    [
      result(
        refreshing.state,
        { type: "refresh.succeeded", attempt: connectEffect(refreshing.effects, "refresh").attempt },
        { hasModels: true },
      ),
    ],
    refreshing.state,
  )

  expect(selectProviderDialogView(done.state).chatgptWelcome).toBe(true)
})

test("a lone method waits on the accounts list and starts once Add account is chosen", () => {
  const picked = replay([selected("github-copilot", true, accounts(1))])
  const listed = replay([loaded(picked.state, [oauth])], picked.state)
  expect(types(listed.effects)).toEqual([])
  expect(selectProviderDialogView(listed.state).body).toMatchObject({ kind: "accounts", canAdd: true })

  const added = replay([{ type: "account.add" }], listed.state)
  expect(types(added.effects)).toEqual(["connect.start"])

  // Back from the lone method goes straight to the accounts list.
  expect(selectProviderDialogView(replay([goBack(added.state)], added.state).state).frame).toBe("accounts")
})

test("an identity's sign-in leaves no account to add", () => {
  const identity: ProviderAccounts = { count: 1, activeID: "cred_acme", problem: false, identity: "Acme SSO" }
  const picked = replay([selected("github-copilot", true, identity)])
  const listed = replay([loaded(picked.state, [oauth])], picked.state)
  expect(selectProviderDialogView(listed.state).body).toMatchObject({
    kind: "accounts",
    canAdd: false,
    identity: "Acme SSO",
  })

  // A sign-in that needs renewing still signs in again from its row, which sends account.add.
  expect(types(replay([{ type: "account.add" }], listed.state).effects)).toEqual(["connect.start"])
})

test("a standalone dialog has no way back to the provider list", () => {
  const opened = replay([selected("opencode-go", false)], createProviderDialogState({ standalone: true }))
  const entering = replay([loaded(opened.state, [key])], opened.state)

  expect(selectProviderDialogView(entering.state).crumbs).toEqual([
    { kind: "root", target: undefined },
    { kind: "provider", target: undefined },
  ])
  expect(replay([goBack(entering.state)], entering.state).state).toBe(entering.state)
})

test("the Console sign-in link copy result belongs to its attempt", () => {
  const opened = replay([selected("opencode", false)])
  const choosing = replay([loaded(opened.state, [oauth, key])], opened.state)
  const started = replay([{ type: "connect.input", event: { type: "method.selected", index: 0 } }], choosing.state)

  const waiting = replay(
    [
      result(started.state, {
        type: "oauth.started",
        attempt: connectEffect(started.effects, "start").attempt,
        authorization: authorization("att_1"),
      }),
    ],
    started.state,
  )

  const session = provider(waiting.state).session

  const copied = replay([{ type: "link.copied", session, attemptID: "att_1", copied: true }], waiting.state)
  expect(selectProviderDialogView(copied.state).body).toEqual({ kind: "console-sign-in", copy: "copied" })

  const stale = replay([{ type: "link.copied", session, attemptID: "att_0", copied: false }], copied.state)
  expect(stale.state).toBe(copied.state)
})
