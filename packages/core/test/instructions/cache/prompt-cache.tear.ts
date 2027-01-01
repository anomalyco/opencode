// Prompt-cache stability is critical: every byte the provider already cached must be sent again unchanged, or the
// next request pays for the whole prompt again. This model encodes that contract for the instruction system, and it
// should rarely change. Loosening an invariant or adding an allowed rebuild needs a deliberate decision and evidence
// that the change is unavoidable. See README.md next to this file.
//
// It drives the real session runner and instruction sources (harness.ts) through seeded sequences of steps and
// changes to everything instructions read, and checks the provider request bytes after each step.
import { assert, choice, host, test, type Choice } from "@anomaly/tear/mbt"
import { Session } from "@opencode/core/session"
import { App, agents, type AgentName, type Recorded } from "./harness"

const topTools = ["alpha", "beta"] as const
const namespaced = [
  { namespace: "files", name: "grep" },
  { namespace: "files", name: "glob" },
  { namespace: "web", name: "fetch" },
] as const
const servers = { github: ["get_issue", "list_prs"], slack: ["post"] } as const
type Server = keyof typeof servers
type Key = string

type Act =
  | { op: "step"; session: number }
  | { op: "noteStep"; session: number }
  | { op: "waitStep"; session: number }
  | { op: "persistent"; session: number; on: boolean }
  | { op: "addTool"; tool: string; namespace?: string; pinned: boolean }
  | { op: "removeTool"; tool: string }
  | { op: "pin"; tool: string; pinned: boolean }
  | { op: "describeTool"; tool: string }
  | { op: "attachMcp"; server: Server }
  | { op: "detachMcp"; server: Server }
  | { op: "mcpInstructions"; server: Server }
  | { op: "mcpFlap"; server: Server }
  | { op: "agentsMd"; content: string | null }
  | { op: "entry"; session: number; value: string | null }
  | { op: "switchAgent"; session: number; agent: AgentName }
  | { op: "nextDay" }
  | { op: "hoursPass" }
  | { op: "toggleCodeMode" }
  | { op: "compact"; session: number }
  | { op: "fork"; session: number; at: number }
  | { op: "revert"; session: number; at: number }
  | { op: "restart" }
  | { op: "reorderPlugins" }

type Issue = { readonly name: string; readonly detail: string }
type Reply = { readonly issues: ReadonlyArray<Issue>; readonly busts: ReadonlyArray<string> }

/** What the test tracks per session; everything else it reads from the app. */
interface Tracked {
  readonly id: Session.ID
  /** User prompts still in the session's history, in order. */
  prompts: string[]
  /** The last step request the session sent. */
  last?: Recorded
  /** Sources a world change since the last step may have changed. */
  dirty: Set<Key>
  /** Why the next request may rebuild its prefix, and from which message on. */
  rebuild?: { readonly reason: string; readonly keep: number }
  /** The next request may change its tool definitions: the set of directly callable tools changed. */
  toolsChanged: boolean
  /** A process restarted since the last step. */
  restarted: boolean
  /** The parent's last request when this session was forked, and the prompt it was forked before, until its first step. */
  forkedFrom?: { readonly last?: Recorded; readonly before: string }
  noticesSeen: number
}

class Model {
  readonly sessions: Tracked[] = []
  readonly busts: Record<string, number> = {}
  prompts = 0
  edits = 0

  constructor(readonly app: App) {}

  static async open() {
    const app = await App.open()
    const model = new Model(app)
    await model.addSession(Session.ID.make("ses_cache_main"), [])
    await app.createSession(model.sessions[0]!.id)
    return model
  }

  private async addSession(id: Session.ID, prompts: string[]) {
    this.sessions.push({ id, prompts, dirty: new Set(), toolsChanged: false, restarted: false, noticesSeen: 0 })
  }

  private touch(keys: ReadonlyArray<Key>, tools = false) {
    for (const session of this.sessions) {
      for (const key of keys) session.dirty.add(key)
      if (tools) session.toolsChanged = true
    }
  }

  async act(action: Act): Promise<Reply> {
    const world = this.app.world
    const issues: Issue[] = []
    const busts: string[] = []
    switch (action.op) {
      case "step":
      case "noteStep":
      case "waitStep": {
        const session = this.sessions[action.session]!
        const text = `prompt ${++this.prompts}`
        const before = (await this.app.notices(session.id)).length
        const remindersBefore = (await this.app.reminders(session.id)).length
        if (action.op === "noteStep") {
          // The tool call edits AGENTS.md between the turn's two model calls.
          this.touch(["core/instructions"])
          await this.app.stepWithNote(session.id, text, `Noted in turn ${this.prompts}.`)
        } else if (action.op === "waitStep") {
          // Long enough between the turn's two model calls to renew a Persistent deadline, and maybe roll the date.
          this.touch(["core/date"])
          await this.app.stepWithWait(session.id, text, 13)
        } else await this.app.step(session.id, text)
        session.prompts.push(text)
        const requests = (await this.app.drain()).filter((item) => item.kind === "step")
        for (const request of requests) {
          const result = this.compare(session, request)
          issues.push(...result.issues)
          busts.push(...result.busts)
          session.last = request
        }
        const notices = (await this.app.notices(session.id)).slice(before)
        for (const notice of notices) {
          const unexpected = notice.keys.filter((key) => !session.dirty.has(key))
          if (unexpected.length > 0)
            issues.push({
              name: session.restarted ? "restart-determinism" : "no-op-silence",
              detail: `notice for ${unexpected.join(", ")} after nothing they read changed: ${notice.text.slice(0, 200)}`,
            })
        }
        const last = requests.at(-1)
        if (last) issues.push(...(await this.app.audit(session.id, last.request)))
        issues.push(
          ...(await this.checkReminders(
            action.session,
            requests,
            (await this.app.reminders(session.id)).slice(remindersBefore),
            action.op === "waitStep",
          )),
        )
        session.dirty.clear()
        session.toolsChanged = false
        session.restarted = false
        session.rebuild = undefined
        session.forkedFrom = undefined
        break
      }
      case "addTool":
        world.tools[action.tool] = {
          name: action.tool,
          ...(action.namespace ? { namespace: action.namespace } : {}),
          pinned: action.pinned,
          description: `The ${action.tool} tool.`,
        }
        world.order.push(action.tool)
        this.touch(["core/codemode"], !world.codeMode)
        break
      case "removeTool":
        delete world.tools[action.tool]
        world.order = world.order.filter((name) => name !== action.tool)
        this.touch(["core/codemode"], !world.codeMode)
        break
      case "pin":
        world.tools[action.tool] = { ...world.tools[action.tool]!, pinned: action.pinned }
        this.touch(["core/codemode"])
        break
      case "describeTool":
        world.tools[action.tool] = {
          ...world.tools[action.tool]!,
          description: `The ${action.tool} tool, revision ${++this.edits}.`,
        }
        this.touch(["core/codemode"], !world.codeMode)
        break
      case "attachMcp":
        world.mcp[action.server] = {
          instructions: `Use ${action.server} for ${action.server} work.`,
          tools: servers[action.server],
          connected: true,
          generation: 0,
        }
        world.order.push(action.server)
        this.touch(["core/codemode", "core/mcp-guidance"], !world.codeMode)
        break
      case "detachMcp":
        delete world.mcp[action.server]
        world.order = world.order.filter((name) => name !== action.server)
        this.touch(["core/codemode", "core/mcp-guidance"], !world.codeMode)
        break
      case "mcpInstructions":
        world.mcp[action.server] = {
          ...world.mcp[action.server]!,
          instructions: `Use ${action.server} carefully, revision ${++this.edits}.`,
        }
        this.touch(["core/mcp-guidance"])
        break
      case "mcpFlap": {
        // Disconnects and reconnects between two steps; no step sees it down.
        const server = world.mcp[action.server]!
        world.mcp[action.server] = { ...server, connected: false }
        await this.app.sync()
        world.mcp[action.server] = { ...server, connected: true, generation: server.generation + 1 }
        await this.app.sync()
        break
      }
      case "agentsMd":
        world.agentsMd = action.content ?? undefined
        this.touch(["core/instructions"])
        break
      case "entry": {
        const session = this.sessions[action.session]!
        await this.app.entry(session.id, "ticket", action.value ?? undefined)
        session.dirty.add("api/ticket")
        break
      }
      case "persistent": {
        const session = this.sessions[action.session]!
        await this.app.entry(session.id, "openai.persistent-mode", action.on ? "Persistent mode is active." : undefined)
        session.dirty.add("api/openai.persistent-mode")
        break
      }
      case "switchAgent": {
        const session = this.sessions[action.session]!
        await this.app.switchAgent(session.id, action.agent)
        // Plan denies edit: a catalog update in Code Mode, a different set of direct tools without it.
        for (const key of ["core/agent", "core/codemode", "core/tool-guidance"]) session.dirty.add(key)
        if (!world.codeMode) session.toolsChanged = true
        break
      }
      case "nextDay":
        world.now += 24 * 60 * 60 * 1000
        this.touch(["core/date"])
        break
      case "hoursPass": {
        const before = new Date(world.now).toDateString()
        world.now += 5 * 60 * 60 * 1000
        if (new Date(world.now).toDateString() !== before) this.touch(["core/date"])
        break
      }
      case "toggleCodeMode":
        world.codeMode = !world.codeMode
        // The agents' permissions change, which only takes effect when plugins register again.
        await this.app.restart()
        this.touch(["core/codemode", "core/mcp-guidance"], true)
        for (const session of this.sessions) session.restarted = true
        break
      case "compact": {
        const session = this.sessions[action.session]!
        await this.app.compact(session.id)
        await this.app.drain()
        // A compaction replaces the history before it with a summary: the one rebuild the contract allows.
        session.rebuild = { reason: "compaction", keep: 0 }
        break
      }
      case "fork": {
        const parent = this.sessions[action.session]!
        const before = parent.prompts[action.at]!
        const id = await this.app.fork(parent.id, before)
        await this.addSession(id, parent.prompts.slice(0, action.at))
        const child = this.sessions.at(-1)!
        child.forkedFrom = { last: parent.last, before }
        // The fork starts from the parent's instructions at the boundary: updates the parent got after it may be sent.
        const copied = new Set((await this.app.notices(id)).map((notice) => notice.seq))
        for (const notice of await this.app.notices(parent.id))
          if (!copied.has(notice.seq)) for (const key of notice.keys) child.dirty.add(key)
        for (const key of parent.dirty) child.dirty.add(key)
        child.toolsChanged = parent.toolsChanged
        break
      }
      case "revert": {
        const session = this.sessions[action.session]!
        const target = session.prompts[action.at]!
        const notices = await this.app.notices(session.id)
        await this.app.revert(session.id, target)
        const kept = new Set((await this.app.notices(session.id)).map((notice) => notice.seq))
        // Updates the revert removed may be sent again; nothing else may.
        for (const notice of notices) if (!kept.has(notice.seq)) for (const key of notice.keys) session.dirty.add(key)
        session.prompts = session.prompts.slice(0, action.at)
        // A fork reverted before its first step resends less of its parent's history.
        if (session.forkedFrom) session.forkedFrom = { ...session.forkedFrom, before: target }
        if (session.last) session.rebuild = { reason: "revert", keep: indexOfPrompt(session.last, target) }
        break
      }
      case "restart":
        await this.app.restart()
        for (const session of this.sessions) session.restarted = true
        break
      case "reorderPlugins":
        world.order = [...world.order.slice(1), ...world.order.slice(0, 1)]
        world.planFirst = !world.planFirst
        await this.app.restart()
        for (const session of this.sessions) session.restarted = true
        break
    }
    for (const bust of busts) this.busts[bust] = (this.busts[bust] ?? 0) + 1
    return { issues, busts }
  }

  /**
   * Persistent mode's reminders: a bounded number per model call, a deadline and the time in every Persistent request of
   * the main session, a renewal when a turn outlives half the budget, and only the off notice once it is off.
   */
  private async checkReminders(
    index: number,
    requests: ReadonlyArray<Recorded>,
    added: ReadonlyArray<{ readonly text: string }>,
    waited: boolean,
  ): Promise<Issue[]> {
    const issues: Issue[] = []
    const texts = added.map((item) => item.text)
    if (added.length > 2 * requests.length + 1)
      issues.push({
        name: "reminders-bounded",
        detail: `${added.length} reminders for ${requests.length} model calls: ${JSON.stringify(texts)}`,
      })
    if (!(await this.app.persistent(this.sessions[index]!.id))) {
      if (texts.some((text) => text !== "The previous reasoning budget and deadline no longer apply."))
        issues.push({ name: "reminders-off", detail: `reminders while Persistent is off: ${JSON.stringify(texts)}` })
      return issues
    }
    // Forks are separate sessions held to the same rules; the main session is the one known to be a root.
    if (index !== 0) return issues
    for (const request of requests) {
      const sent = flatten(request.body.messages)
      if (!sent.includes("The task deadline is") || !sent.includes("current_time_reminder"))
        issues.push({ name: "reminders-visible", detail: "a Persistent request has no deadline or time reminder" })
    }
    if (waited && !texts.some((text) => text.includes("This replaces the previous task deadline.")))
      issues.push({ name: "reminders-renewed", detail: `no renewal after 13 hours: ${JSON.stringify(texts)}` })
    return issues
  }

  /** Checks that `request` resends the session's previous request byte for byte, except where a rebuild is allowed. */
  private compare(session: Tracked, request: Recorded): Reply {
    const issues: Issue[] = []
    const busts: string[] = []
    const fork = session.forkedFrom
    const previous = fork ? fork.last : session.last
    if (!previous) return { issues, busts }
    const keep = fork
      ? indexOfPrompt(previous, fork.before)
      : session.rebuild
        ? session.rebuild.keep
        : previous.body.messages.length
    const name = session.restarted ? "restart-determinism" : "prefix-stable"
    const label = fork ? "the fork's first request" : "the next request"
    const toolsChanged = JSON.stringify(previous.body.tools) !== JSON.stringify(request.body.tools)
    if (toolsChanged) {
      if (session.toolsChanged) busts.push("tool definitions")
      else issues.push({ name, detail: `${label} changed the tool definitions` })
    }
    // The system prompt names the direct tools, so it changes with them; the conversation after it may not.
    const from = (messages: ReadonlyArray<unknown>) =>
      toolsChanged && session.toolsChanged
        ? messages.findIndex((message) => (message as { role: string }).role !== "system")
        : 0
    const sent = flatten(previous.body.messages.slice(from(previous.body.messages), keep))
    const next = flatten(request.body.messages.slice(from(request.body.messages)))
    if (!next.startsWith(sent)) {
      if (session.rebuild?.reason === "compaction" && !fork) busts.push("compaction")
      else {
        const at = commonPrefix(sent, next)
        issues.push({
          name,
          detail: `${label} changed bytes already sent, at ${at} of ${sent.length}: ${JSON.stringify(sent.slice(Math.max(0, at - 80), at + 160))} -> ${JSON.stringify(next.slice(Math.max(0, at - 80), at + 160))}`,
        })
      }
    }
    return { issues, busts }
  }
}

/**
 * The messages as one stream, in the order a provider reads them. Providers cache a token prefix, so text appended to
 * the last message already sent (two adjacent notices merged into one user message) keeps the cache, and the
 * comparison is on this stream rather than on whole messages.
 */
function flatten(messages: ReadonlyArray<unknown>) {
  return messages
    .map((message) => {
      const { role, content, ...rest } = message as { role: string; content: unknown }
      const parts =
        typeof content === "string" ? [content] : Array.isArray(content) ? content.map(part) : [JSON.stringify(content)]
      return `\u0000${role}\u0001${JSON.stringify(rest)}\u0001${parts.join("\u0002")}`
    })
    .join("")
}

function part(value: unknown) {
  const item = value as { type?: string; text?: unknown }
  return typeof item.text === "string" ? `${item.type}:${item.text}` : JSON.stringify(value)
}

function commonPrefix(left: string, right: string) {
  const length = Math.min(left.length, right.length)
  for (let index = 0; index < length; index++) if (left[index] !== right[index]) return index
  return length
}

/** The index of the request message that carries a user prompt. */
function indexOfPrompt(request: Recorded, prompt: string) {
  const index = request.body.messages.findIndex((message) => JSON.stringify(message).includes(JSON.stringify(prompt)))
  return index < 0 ? request.body.messages.length : index
}

const app = host<Model, Act, Reply, { readonly busts: Record<string, number> }>({
  open: () => Model.open(),
  act: (model, action) => model.act(action),
  observe: (model) => ({ busts: { ...model.busts } }),
  close: (model) => model.app.close(),
})

export default test<Act, undefined, { app: typeof app }>({
  id: "prompt-cache",
  description: "instruction updates never change bytes the provider already cached",
  maxSteps: 24,
  hosts: { app },
  choices(w): Choice<Act>[] {
    const model = w.apps.app
    const world = model.app.world
    const sessions = model.sessions
    const tools = Object.values(world.tools)
    const attached = (Object.keys(servers) as Server[]).filter((name) => world.mcp[name])
    const out: Choice<Act>[] = []
    sessions.forEach((session, index) => {
      out.push(choice<Act>({ op: "step", session: index }, index === 0 ? 24 : 8))
      out.push(choice<Act>({ op: "noteStep", session: index }, 3))
      out.push(choice<Act>({ op: "waitStep", session: index }, 3))
      out.push(choice<Act>({ op: "persistent", session: index, on: true }, 3))
      out.push(choice<Act>({ op: "persistent", session: index, on: false }))
      if (session.last) out.push(choice<Act>({ op: "compact", session: index }))
      for (const agent of agents) out.push(choice<Act>({ op: "switchAgent", session: index, agent }))
      out.push(choice<Act>({ op: "entry", session: index, value: `Ticket ${model.edits % 3}.` }))
      out.push(choice<Act>({ op: "entry", session: index, value: null }))
      if (session.prompts.length > 1 && sessions.length < 3) {
        const at = session.prompts.length - 1
        out.push(choice<Act>({ op: "fork", session: index, at }))
        out.push(choice<Act>({ op: "revert", session: index, at }))
      }
    })
    for (const name of topTools)
      if (!world.tools[name])
        for (const pinned of [true, false]) out.push(choice<Act>({ op: "addTool", tool: name, pinned }, 2))
    for (const tool of namespaced)
      if (!world.tools[tool.name])
        for (const pinned of [true, false])
          out.push(choice<Act>({ op: "addTool", tool: tool.name, namespace: tool.namespace, pinned }, 2))
    for (const tool of tools) {
      out.push(choice<Act>({ op: "removeTool", tool: tool.name }))
      out.push(choice<Act>({ op: "pin", tool: tool.name, pinned: !tool.pinned }, 2))
      out.push(choice<Act>({ op: "describeTool", tool: tool.name }))
    }
    for (const server of Object.keys(servers) as Server[]) {
      if (!world.mcp[server]) out.push(choice<Act>({ op: "attachMcp", server }, 2))
    }
    for (const server of attached) {
      out.push(choice<Act>({ op: "detachMcp", server }))
      out.push(choice<Act>({ op: "mcpInstructions", server }))
      out.push(choice<Act>({ op: "mcpFlap", server }, 2))
    }
    out.push(choice<Act>({ op: "agentsMd", content: `Follow rule ${model.edits + 1}.` }, 2))
    if (world.agentsMd !== undefined) out.push(choice<Act>({ op: "agentsMd", content: null }))
    out.push(choice<Act>({ op: "nextDay" }))
    out.push(choice<Act>({ op: "hoursPass" }))
    out.push(choice<Act>({ op: "toggleCodeMode" }))
    out.push(choice<Act>({ op: "restart" }, 2))
    out.push(choice<Act>({ op: "reorderPlugins" }))
    return out
  },
  act(w, action) {
    w.hosts.app.send(action)
  },
  reply(w, sent, reply) {
    const result = reply as Reply
    for (const bust of result.busts) w.emit("allowed-rebuild", bust)
    for (const issue of result.issues) assert(false, issue.name, `${JSON.stringify(sent.action)}: ${issue.detail}`)
  },
})
