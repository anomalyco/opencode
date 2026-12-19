import { Plugin } from "@opencode/plugin"

const id = "opencode.voice-switch"
const labels = { gpt: "GPT Live 1.1", gemini: "Gemini Live" } as const
const geminiLive = "gemini-4-live"
const iosLive = "gemini-3.8-live"

export type VoiceProvider = keyof typeof labels

export interface VoiceModelDraft {
  id: string
  name?: string
  modelID: string
  providerID: string
  type?: string
  enabled: boolean
  status: string
  settings?: Record<string, unknown>
  headers?: Record<string, string>
  capabilities: {
    tools: boolean
    output: readonly string[]
  }
}

export interface VoiceIntegrationSummary {
  readonly id: string
  readonly connections: readonly {
    readonly type: string
    readonly method?: string
    readonly status?: { readonly status: string }
  }[]
}

export interface VoiceAccess {
  readonly gpt: "openai" | "opencode" | undefined
  readonly gemini: "google" | undefined
  readonly separateLive: boolean
}

export interface VoiceFilterState {
  readonly current: VoiceProvider | undefined
  readonly gpt: string | undefined
  readonly gemini: string | undefined
}

// Match Voice.source: ChatGPT OAuth cannot start realtime sessions. Never resolve credentials here.
export function sources(integrations: readonly VoiceIntegrationSummary[]): VoiceAccess {
  const ready = (provider: string) =>
    integrations
      .find((item) => item.id === provider)
      ?.connections.some(
        (connection) =>
          connection.status?.status !== "needs_auth" &&
          (connection.type === "env" ||
            connection.method === "key" ||
            (provider === "opencode" && connection.method === "oauth")),
      )

  return {
    gpt: ready("openai") ? "openai" : ready("opencode") ? "opencode" : undefined,
    gemini: ready("google") ? "google" : undefined,
    separateLive:
      ready("openai") === true &&
      integrations.find((item) => item.id === "openai")?.connections[0]?.method === "oauth",
  }
}

// ModelEditor passes fresh drafts on each transform pass. Never retain drafts or change the chat default.
export function filter(
  models: VoiceModelDraft[],
  access: VoiceAccess,
  preferred: VoiceProvider,
): VoiceFilterState {
  // When ChatGPT OAuth is the active OpenAI connection, chat models use the Codex catalogue
  // and base URL while Voice.source uses the separate API key. Scope the override to the
  // realtime Live entry so chat models stay untouched.
  if (access.separateLive && access.gpt === "openai") {
    const live = models.find(
      (model) =>
        model.providerID === "openai" &&
        model.id === "gpt-live-1.1" &&
        model.modelID === model.id &&
        model.type === "realtime" &&
        model.status === "active" &&
        model.capabilities.tools &&
        model.capabilities.output.includes("audio"),
    )
    if (live) {
      live.settings = { ...live.settings, baseURL: "https://api.openai.com/v1" }
      live.headers = { ...live.headers, "chatgpt-account-id": "", "x-codex-beta-features": "" }
      live.enabled = true
    }
  }

  const voices = models.filter(
    (model) =>
      model.type === "realtime" &&
      model.enabled &&
      model.capabilities.tools &&
      model.capabilities.output.some((output) => output.startsWith("audio")) &&
      model.status !== "deprecated",
  )

  const choices: { gpt?: VoiceModelDraft; gemini?: VoiceModelDraft } = {
    gpt: voices.find((model) => model.providerID === access.gpt && model.modelID === "gpt-live-1.1"),
    gemini: voices.find(
      (model) => model.providerID === access.gemini && model.id === geminiLive && model.modelID === geminiLive,
    ),
  }

  const current: VoiceProvider | undefined = choices[preferred] ? preferred : choices.gpt ? "gpt" : undefined
  const selected = current ? choices[current] : undefined

  for (const draft of voices) {
    // OpenCode iOS requests gemini-3.8-live while Voice.session pins modelID in Google's setup.
    if (
      current === "gemini" &&
      draft.providerID === access.gemini &&
      draft.id === iosLive &&
      draft.modelID === iosLive
    ) {
      draft.modelID = geminiLive
      draft.name = "Gemini 4 Live (iOS)"
    } else if (draft !== selected) {
      draft.enabled = false
    }
  }

  return { current, gpt: choices.gpt?.id, gemini: choices.gemini?.id }
}

// Config model flags run after plugin transforms. Clear explicitly forced-on GPT voice flags
// while preserving explicit disables and unrelated model settings.
export function prepareVoiceProfile(config: unknown) {
  const isRecord = (value: unknown): value is Record<string, unknown> =>
    typeof value === "object" && value !== null && !Array.isArray(value)
  const providers = isRecord(config) && config.providers
  const restore: { op: "add"; path: string; value: false }[] = []
  if (!isRecord(providers)) return restore
  for (const name of ["opencode", "openai"]) {
    const provider = providers[name]
    if (!isRecord(provider) || !isRecord(provider.models)) continue
    for (const modelID of ["gpt-live-1.1", "gpt-live-1"]) {
      const model = provider.models[modelID]
      if (!isRecord(model) || model.disabled !== false) continue
      restore.push({ op: "add", path: `/providers/${name}/models/${modelID}/disabled`, value: false })
      delete model.disabled
    }
  }
  return restore
}

type PluginContext = Parameters<Plugin.Plugin["setup"]>[0]
type SessionID = Parameters<PluginContext["session"]["form"]["list"]>[0]["sessionID"]
type FormID = Parameters<PluginContext["session"]["form"]["cancel"]>[0]["formID"]

interface Member {
  ctx: PluginContext
  access: VoiceAccess
  state: VoiceFilterState
  cards: Map<SessionID, FormID>
}

interface ServerState {
  members: Set<Member>
  preferred: VoiceProvider
  tail: Promise<void>
}

// One plugin instance per Location; voice requests without a directory run in the config Location.
const serviceKey = Symbol.for("opencode.voice-switch.v1")
const scope = globalThis as typeof globalThis & { [serviceKey]?: ServerState }
const server: ServerState = (scope[serviceKey] ??= {
  members: new Set(),
  preferred: "gpt",
  tail: Promise.resolve(),
})

function serial(job: () => Promise<void>) {
  const result = server.tail.then(job)
  server.tail = result.catch(() => {})
  return result
}

async function refresh(member: Member, access?: VoiceAccess) {
  member.access = access ?? sources((await member.ctx.integration.list()).data)
  await member.ctx.model.reload()
  await member.ctx.model.list({ types: ["realtime"] })
}

// A submitted form is already settled. Refresh only other pending cards owned by this plugin.
async function updateCards(members: Iterable<Member>) {
  for (const member of members) {
    for (const [sessionID, formID] of Array.from(member.cards)) {
      try {
        await member.ctx.session.form.cancel({ sessionID, formID })
        member.cards.delete(sessionID)
        await card(member, sessionID)
      } catch {
        console.error(`${id}: failed to refresh voice card; run /voice again`)
      }
    }
  }
}

async function select(member: Member, target: VoiceProvider) {
  await refresh(member)
  if (!member.state[target]) throw new Error(`${labels[target]} is unavailable on this server.`)
  const previous = server.preferred
  if (previous === target) return
  server.preferred = target
  const apply = async () => {
    const results = await Promise.allSettled(Array.from(server.members, (item) => refresh(item)))
    for (const result of results) if (result.status === "rejected") throw result.reason
  }
  try {
    await apply()
    if (member.state.current !== target) throw new Error("Selected voice provider became unavailable.")
    await member.ctx.storage.set("voice", target)
  } catch (error) {
    server.preferred = previous
    await apply()
    throw error
  }
  await updateCards(server.members)
}

async function card(member: Member, sessionID: SessionID, warning?: string) {
  const forms = member.ctx.session.form
  const pending = (await forms.list({ sessionID })).find((form) => form.metadata?.owner === id)
  if (pending) {
    member.cards.set(sessionID, pending.id)
    return
  }
  const { current, gpt, gemini } = member.state
  const status = current
    ? `Next call: ${current === "gemini" ? "Gemini 4 Live" : labels[current]}.`
    : "No voice provider available."
  const consoleNote = gpt && member.access.gpt === "opencode" ? "GPT Live requires an OpenCode Console balance." : ""
  const description = [
    warning,
    status,
    !gpt && "GPT Live is unavailable.",
    !gemini && "Gemini Live is unavailable.",
    consoleNote,
  ]
    .filter(Boolean)
    .join(" ")

  const form = await forms.create({
    sessionID,
    title: "Voice",
    metadata: { kind: "question", owner: id },
    fields: [
      {
        key: "q0",
        type: "string",
        required: true,
        custom: false,
        title: "Voice",
        description,
        options: Object.values(labels).map((label) => ({ value: label, label })),
      },
    ],
  })
  member.cards.set(sessionID, form.id)
}

async function listen(member: Member, signal: AbortSignal) {
  const types = [
    "form.replied",
    "form.cancelled",
    "integration.updated",
    "credential.switched",
    "credential.updated",
  ] as const

  for await (const event of member.ctx.event.subscribe({ types: [...types], signal })) {
    if (signal.aborted) return
    const isForm = event.type === "form.replied" || event.type === "form.cancelled"
    if (isForm && !member.cards.has(event.data.sessionID)) continue
    if (
      !isForm &&
      event.type !== "integration.updated" &&
      !["google", "openai", "opencode"].includes(event.data.integrationID)
    ) {
      continue
    }

    await serial(async () => {
      if (signal.aborted) return
      if (!isForm) {
        const next = sources((await member.ctx.integration.list()).data)
        const changed =
          next.gpt !== member.access.gpt ||
          next.gemini !== member.access.gemini ||
          next.separateLive !== member.access.separateLive
        if (event.type !== "integration.updated" && !changed) return
        const before = member.state
        await refresh(member, next)
        if (changed || before.gpt !== member.state.gpt || before.gemini !== member.state.gemini) {
          await updateCards([member])
        }
        return
      }

      const { sessionID, id: formID } = event.data
      if (member.cards.get(sessionID) !== formID) return
      member.cards.delete(sessionID)
      if (event.type === "form.cancelled") return
      const target = (["gpt", "gemini"] as const).find((key) => labels[key] === event.data.answer.q0)
      if (!target) return
      try {
        await select(member, target)
      } catch {
        await card(member, sessionID, `Could not select ${labels[target]}.`)
        return
      }
      await card(member, sessionID)
    }).catch(() => console.error(`${id}: failed to update voice selection`))
  }
}

export default Plugin.define({
  id,
  async setup(ctx) {
    const member: Member = {
      ctx,
      access: sources([]),
      state: filter([], sources([]), "gpt"),
      cards: new Map(),
    }
    const controller = new AbortController()

    await serial(async () => {
      if (!server.members.size) {
        server.preferred = (await ctx.storage.get("voice")) === "gemini" ? "gemini" : "gpt"
      }
      member.access = sources((await ctx.integration.list()).data)
      await ctx.model.transform((editor) => {
        const models = ["openai", "opencode", "google", "xai"].flatMap((provider) =>
          editor.list(provider),
        ) as unknown as VoiceModelDraft[]
        member.state = filter(models, member.access, server.preferred)
      })
      await ctx.command.transform((editor) => {
        editor.add({
          name: "voice",
          description: "Choose the voice provider for the next call",
          execute: ({ sessionID }) =>
            serial(async () => {
              await refresh(member)
              await card(member, sessionID)
            }),
        })
        for (const target of ["gpt", "gemini"] as const) {
          editor.add({
            name: `voice-${target}`,
            description: `Use ${labels[target]} for the next call`,
            execute: () => serial(() => select(member, target)),
          })
        }
      })
      server.members.add(member)
    })

    void listen(member, controller.signal).catch(() => {
      if (!controller.signal.aborted) console.error(`${id}: event stream interrupted`)
    })

    return () => {
      controller.abort()
      server.members.delete(member)
    }
  },
})
