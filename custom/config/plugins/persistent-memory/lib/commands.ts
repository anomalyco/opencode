/**
 * Slash-command handlers for `/memory`, `/skills` and `/profile`.
 * Pure functions over the engines so they can be unit-tested without a server,
 * and invoked from the plugin's command transform (zero model tokens).
 */

import * as fs from "node:fs"
import type { MemoryEngine, MemoryScope, MemoryType } from "./memory.ts"
import { MEMORY_SCOPES, MEMORY_TYPES, estimateTokens } from "./memory.ts"
import type { SkillBook, SkillStatus } from "./skills.ts"
import type { ProfileManager } from "./profiles.ts"
import { DEFAULT_PROFILE } from "./profiles.ts"
import { saveCandidate, type CaptureStore } from "./capture.ts"

export interface CommandServices {
  memory: MemoryEngine
  skills: SkillBook
  profiles: ProfileManager
  /** Auto-capture store (pending candidates + settings). */
  capture?: CaptureStore
  sessionId?: string
  /** Sync materialized skills + reload OpenCode's skill registry. */
  syncSkills?: () => Promise<unknown> | unknown
  /** Absolute path of the plugin directory (for fresh profile configs). */
  pluginPath?: string
}

function tokenizeArgs(input: string): string[] {
  const out: string[] = []
  const re = /"([^"]*)"|'([^']*)'|(\S+)/g
  let m: RegExpExecArray | null
  while ((m = re.exec(input)) !== null) out.push(m[1] ?? m[2] ?? m[3] ?? "")
  return out
}

function splitFlags(tokens: string[]): { flags: Record<string, string | boolean>, rest: string[] } {
  const flags: Record<string, string | boolean> = {}
  const rest: string[] = []
  for (const t of tokens) {
    if (t.startsWith("--")) {
      const eq = t.indexOf("=")
      if (eq > 2) flags[t.slice(2, eq)] = t.slice(eq + 1)
      else flags[t.slice(2)] = true
    } else rest.push(t)
  }
  return { flags, rest }
}

function flagList(value: string | boolean | undefined): string[] {
  if (typeof value !== "string") return []
  return value.split(",").map((v) => v.trim()).filter(Boolean)
}

const MEMORY_HELP = `Usage: /memory [command]
  /memory                      show memory status
  /memory list [--scope=user|project|global] [--type=...] [--tag=x] [--all] [query]
  /memory search <query>       keyword search
  /memory remember <text> [--scope=...] [--type=...] [--tag=a,b] [--confirm] [--pin]
  /memory edit <id> <new text> [--type=...] [--pin] [--confirm]
  /memory forget <id>          delete one entry
  /memory export [--out=file]  dump all memory as JSON
  /memory import <file>        import a JSON export
  /memory clear [scope] --confirm   wipe memory (all scopes if none given)
  /memory pending              auto-capture candidates waiting for your confirmation
  /memory save <id|all>        accept candidate(s) and store them
  /memory dismiss <id|all>     reject candidate(s)
  /memory auto [on|off]        toggle auto-capture (hint + end-of-task question)
Types: ${MEMORY_TYPES.join(", ")} | Scopes: ${MEMORY_SCOPES.join(", ")}`

const SKILLS_HELP = `Usage: /skills [command]
  /skills [list] [proposed|approved|rejected]
  /skills propose <name> :: <description> :: <content>
  /skills approve <id>     approve + materialize as a real SKILL.md
  /skills reject <id>
  /skills enable <id> | disable <id>
  /skills delete <id>
  /skills suggestions      repeated procedures worth saving as a skill`

const PROFILE_HELP = `Usage: /profile [command]
  /profile                     list profiles (active marked)
  /profile list
  /profile create <name> [--from <profile|default>] [--sessions] [--config-only]
  /profile switch <name>       set active profile (takes effect on next launch)
  /profile env [name]          print environment variables for a profile
  /profile delete <name> [--purge]`

export async function handleMemoryCommand(rawArgs: string, svc: CommandServices): Promise<string> {
  const args = rawArgs.trim()
  const { memory } = svc
  if (!args || args === "status") {
    const s = memory.stats()
    const scopeLines = MEMORY_SCOPES.map((scope) => {
      const info = s.perScope[scope]
      const types = Object.entries(info.byType)
        .map(([t, n]) => `${t}:${n}`)
        .join(" ")
      return `  ${scope}: ${info.total}${types ? ` (${types})` : ""}${info.flagged ? ` [${info.flagged} flagged]` : ""}`
    })
    const hint = s.total === 0 ? "\nNo memories yet. Save one with: /memory remember <text>" : "\nFull text: memory_recall(id) · Delete: /memory forget <id>"
    let autoLine = ""
    if (svc.capture) {
      const pending = svc.capture.listPending().length
      const settings = svc.capture.getSettings()
      autoLine =
        `\nAuto-capture: ${settings.autoCapture ? "on" : "off"} (fallback ${settings.fallbackCapture ? "on" : "off"})` +
        ` · pending candidates: ${pending}${pending > 0 ? " → /memory pending" : ""}`
    }
    return `🧠 Persistent memory (revision ${s.revision})\n${scopeLines.join("\n")}${hint}${autoLine}`
  }

  const tokens = tokenizeArgs(args)
  const cmd = tokens.shift()!.toLowerCase()
  const { flags, rest } = splitFlags(tokens)

  switch (cmd) {
    case "help":
      return MEMORY_HELP

    case "list": {
      const scope = typeof flags.scope === "string" && (MEMORY_SCOPES as readonly string[]).includes(flags.scope)
        ? (flags.scope as MemoryScope)
        : undefined
      const type = typeof flags.type === "string" && (MEMORY_TYPES as readonly string[]).includes(flags.type)
        ? (flags.type as MemoryType)
        : undefined
      const limit = typeof flags.limit === "string" ? Number(flags.limit) || undefined : undefined
      const query = rest.length > 0 ? rest.join(" ") : undefined
      const entries = memory.list({
        scope,
        type,
        tag: flagList(flags.tag)[0],
        query,
        limit,
        includeFlagged: flags.all === true,
      })
      if (entries.length === 0) return "No memories found."
      const lines = entries.map(
        (e) => `- ${e.id} [${e.scope}/${e.type}]${e.flagged?.injection ? " ⚠flagged" : ""} v${e.version}: ${e.summary}`,
      )
      return `📝 ${entries.length} memory item(s):\n${lines.join("\n")}`
    }

    case "search": {
      const q = rest.join(" ")
      if (!q) return "Usage: /memory search <query>"
      const entries = memory.search(q, 10)
      if (entries.length === 0) return `No memories matching "${q}".`
      return entries.map((e) => `- ${e.id} [${e.scope}/${e.type}]: ${e.summary}`).join("\n")
    }

    case "remember": {
      const content = rest.join(" ").trim()
      if (!content) return "Usage: /memory remember <text> [--scope=user|project|global] [--type=...] [--tag=a,b] [--confirm]"
      const scope = (typeof flags.scope === "string" ? flags.scope : "project") as MemoryScope
      const type = (typeof flags.type === "string" ? flags.type : "lesson") as MemoryType
      const res = memory.add({
        scope,
        type,
        content,
        tags: flagList(flags.tag),
        confirm: flags.confirm === true,
        pinned: flags.pin === true,
        source: { kind: "command", sessionId: svc.sessionId },
      })
      if (!res.ok) {
        if (res.reason === "secret") {
          return `⛔ ${res.message}\nRedacted preview: ${res.redacted}`
        }
        return `⚠️ ${res.message}`
      }
      if (res.duplicate) return `Already remembered as ${res.entry.id} [${res.entry.scope}/${res.entry.type}]: ${res.entry.summary}`
      return `✅ Saved ${res.entry.id} [${res.entry.scope}/${res.entry.type}] v1: ${res.entry.summary}`
    }

    case "edit": {
      const id = rest.shift()
      if (!id) return "Usage: /memory edit <id> <new text> [--type=...] [--pin] [--confirm]"
      const content = rest.join(" ").trim()
      const patch: any = {}
      if (content) patch.content = content
      if (typeof flags.type === "string") patch.type = flags.type
      if (flags.pin === true) patch.pinned = true
      if (flags.unpin === true) patch.pinned = false
      if (flags.confirm === true) patch.confirm = true
      if (Object.keys(patch).length === 0) return "Nothing to change. Provide new text, --type, --pin or --unpin."
      const res = memory.update(id, patch)
      if (!res.ok) return `❌ ${res.message}`
      return `✏️ Updated ${res.entry.id} to v${res.entry.version}: ${res.entry.summary}`
    }

    case "forget":
    case "delete": {
      const id = rest[0]
      if (!id) return "Usage: /memory forget <id>"
      const ok = memory.forget(id)
      return ok ? `🗑️ Forgot ${id}.` : `Memory ${id} not found.`
    }

    case "export": {
      const payload = JSON.stringify(memory.exportAll(), null, 2)
      if (typeof flags.out === "string") {
        fs.writeFileSync(flags.out, payload, "utf8")
        return `📦 Exported memory to ${flags.out} (${payload.length} bytes).`
      }
      return payload
    }

    case "import": {
      const file = rest[0]
      if (!file) return "Usage: /memory import <file.json>"
      try {
        const payload = JSON.parse(fs.readFileSync(file, "utf8"))
        const res = memory.importAll(payload, { merge: flags.merge === true })
        memory.invalidate()
        if (res.error) return `❌ ${res.error}`
        return `📥 Imported ${res.imported} memories (skipped ${res.skipped}).`
      } catch (err: any) {
        return `❌ Import failed: ${err.message}`
      }
    }

    case "clear": {
      const scopeArg = rest[0]
      const scope = scopeArg && (MEMORY_SCOPES as readonly string[]).includes(scopeArg) ? (scopeArg as MemoryScope) : undefined
      if (scopeArg && !scope) return `Unknown scope "${scopeArg}". Use: ${MEMORY_SCOPES.join(", ")}`
      const count = memory.list({ scope }).length
      if (flags.confirm !== true) {
        return `⚠️ This would delete ${count} memories${scope ? ` in scope "${scope}"` : " in ALL scopes"}. Re-run with --confirm to proceed.`
      }
      const removed = memory.clear(scope)
      return `🗑️ Cleared ${removed} memories${scope ? ` (scope: ${scope})` : ""}.`
    }

    case "pending": {
      if (!svc.capture) return "Auto-capture is not available in this context."
      const pending = svc.capture.listPending()
      if (pending.length === 0) return "No pending memory candidates."
      const lines = pending.map(
        (c) =>
          `- ${c.id} [${c.scope}/${c.type}]${c.needsConfirm ? " ⚠needs-confirm" : ""}: ${c.summary}` +
          (c.reason ? `\n    reason: ${c.reason}` : "") +
          (c.askedAt ? " (already offered)" : ""),
      )
      return `💾 ${pending.length} pending candidate(s):\n${lines.join("\n")}\nSave: /memory save <id|all> · Dismiss: /memory dismiss <id|all>`
    }

    case "save": {
      if (!svc.capture) return "Auto-capture is not available in this context."
      const id = rest[0]
      if (!id) return "Usage: /memory save <id|all>"
      const targets = id === "all" ? svc.capture.listPending() : [svc.capture.get(id)].filter(Boolean)
      if (targets.length === 0) return id === "all" ? "No pending candidates." : `Candidate ${id} not found. See /memory pending`
      const lines: string[] = []
      for (const c of targets as any[]) {
        const res = saveCandidate(c, memory)
        svc.capture.remove(c.id)
        if (res.ok) {
          lines.push(
            res.duplicate
              ? `Already remembered as ${res.entry.id} (${c.id} cleared)`
              : `✅ Saved ${res.entry.id} [${res.entry.scope}/${res.entry.type}] v1: ${res.entry.summary}`,
          )
        } else {
          lines.push(`❌ ${c.id}: ${res.message}`)
        }
      }
      return lines.join("\n")
    }

    case "dismiss": {
      if (!svc.capture) return "Auto-capture is not available in this context."
      const id = rest[0]
      if (!id) return "Usage: /memory dismiss <id|all>"
      const n = svc.capture.dismiss(id === "all" ? "all" : id)
      return n > 0 ? `🗑️ Dismissed ${n} candidate(s).` : id === "all" ? "No pending candidates." : `Candidate ${id} not found.`
    }

    case "auto": {
      if (!svc.capture) return "Auto-capture is not available in this context."
      const arg = rest[0]?.toLowerCase()
      if (arg === "on" || arg === "off") {
        const settings = svc.capture.setSettings({ autoCapture: arg === "on" })
        return `Auto-capture is now ${settings.autoCapture ? "on" : "off"}.`
      }
      const settings = svc.capture.getSettings()
      return (
        `Auto-capture: ${settings.autoCapture ? "on" : "off"} · fallback: ${settings.fallbackCapture ? "on" : "off"} · minTools: ${settings.minTools}\n` +
        `Toggle: /memory auto on|off`
      )
    }

    default:
      return `Unknown /memory command "${cmd}".\n${MEMORY_HELP}`
  }
}

export async function handleSkillsCommand(rawArgs: string, svc: CommandServices): Promise<string> {
  const args = rawArgs.trim()
  const { skills } = svc
  const tokens = tokenizeArgs(args)
  const cmd = (tokens.shift() ?? "list").toLowerCase()
  const { flags, rest } = splitFlags(tokens)

  const sync = async () => {
    if (svc.syncSkills) await svc.syncSkills()
  }

  switch (cmd) {
    case "help":
      return SKILLS_HELP

    case "list": {
      const statusArg = rest[0] ?? (typeof flags.status === "string" ? flags.status : undefined)
      const status = statusArg && ["proposed", "approved", "rejected"].includes(statusArg) ? (statusArg as SkillStatus) : undefined
      const list = skills.list({ status })
      const due = skills.dueSuggestions()
      const head = `🎓 Learned skills${status ? ` (${status})` : ""}: ${list.length}`
      const lines = list.map(
        (s) =>
          `- ${s.id} [${s.status}${s.status === "approved" ? (s.enabled ? ", enabled" : ", disabled") : ""}] used ${s.usageCount}x\n    ${s.description}\n    created ${s.createdAt} · source ${s.source.kind}${s.source.sessionId ? `:${s.source.sessionId}` : ""}${s.approvedAt ? ` · approved ${s.approvedAt}` : ""}`,
      )
      const tail = due.length > 0 ? `\n\n💡 ${due.length} repeated procedure(s) could become a skill. Run /skills suggestions` : ""
      return [head, ...lines].join("\n") + tail
    }

    case "propose": {
      const text = rest.join(" ")
      const parts = text.split("::").map((p) => p.trim())
      if (parts.length < 3) return "Usage: /skills propose <name> :: <description> :: <content>"
      const [name, description, ...contentParts] = parts
      const res = skills.propose({
        name,
        description,
        content: contentParts.join("::"),
        source: { kind: "command", sessionId: svc.sessionId },
      })
      if (!res.ok) return `❌ ${res.message}`
      const s = res.skill
      return `📝 Skill "${s.id}" ${res.updated ? "updated" : "proposed"} (not active yet). Approve with: /skills approve ${s.id}`
    }

    case "approve": {
      const id = rest[0]
      if (!id) return "Usage: /skills approve <id>"
      const skill = skills.approve(id)
      if (!skill) return `Skill ${id} not found.`
      await sync()
      return `✅ Skill "${skill.id}" approved and materialized at ${skill.file}. OpenCode can now discover it by description and load it with the skill tool.`
    }

    case "reject": {
      const id = rest[0]
      if (!id) return "Usage: /skills reject <id>"
      const skill = skills.reject(id)
      if (!skill) return `Skill ${id} not found.`
      await sync()
      return `❌ Skill "${skill.id}" rejected.`
    }

    case "enable":
    case "disable": {
      const id = rest[0]
      if (!id) return `Usage: /skills ${cmd} <id>`
      const skill = cmd === "enable" ? skills.enable(id) : skills.disable(id)
      if (!skill) return `Skill ${id} not found or not approved. Approve it first.`
      await sync()
      return cmd === "enable"
        ? `✅ Skill "${skill.id}" enabled (advertised to the model).`
        : `⏸️ Skill "${skill.id}" disabled (hidden from the model; still loadable by id).`
    }

    case "delete": {
      const id = rest[0]
      if (!id) return "Usage: /skills delete <id>"
      const ok = skills.remove(id)
      await sync()
      return ok ? `🗑️ Skill "${id}" deleted.` : `Skill ${id} not found.`
    }

    case "suggestions": {
      const due = skills.dueSuggestions()
      if (due.length === 0) return "No repeated procedures waiting for a skill proposal."
      return due
        .map(
          (p) =>
            `- ${p.signature} ×${p.count}: tools [${p.tools.join(", ")}] sample: "${p.sample}"\n  → /skills propose <name> :: <description> :: <content>`,
        )
        .join("\n")
    }

    default:
      return `Unknown /skills command "${cmd}".\n${SKILLS_HELP}`
  }
}

export function handleProfileCommand(rawArgs: string, svc: CommandServices): string {
  const args = rawArgs.trim()
  const tokens = tokenizeArgs(args)
  const cmd = (tokens.shift() ?? "list").toLowerCase()
  const { flags, rest } = splitFlags(tokens)
  const pm = svc.profiles

  switch (cmd) {
    case "help":
      return PROFILE_HELP

    case "list": {
      const list = pm.list()
      const active = pm.getActive()
      const lines = list.map(
        (p) => `${p.name === active ? "→" : " "} ${p.name}${p.isDefault ? " (default)" : ""}${p.copiedFrom ? ` (copied from ${p.copiedFrom})` : ""}\n    config: ${p.configDir}\n    data:   ${p.dataDir}`,
      )
      return `👤 Profiles — active: ${active}\n${lines.join("\n")}`
    }

    case "create": {
      const name = rest[0]
      if (!name) return "Usage: /profile create <name> [--from <profile|default>] [--sessions] [--config-only]"
      try {
        const from = typeof flags.from === "string" ? flags.from : undefined
        const view = pm.create(name, {
          copyFrom: from,
          includeSessions: flags.sessions === true,
          configOnly: flags["config-only"] === true,
        })
        return `✅ Profile "${view.name}" created.\n  config: ${view.configDir}\n  data:   ${view.dataDir}${from ? `\n  copied from: ${from}` : ""}\nLaunch with it: profile.ps1 run ${view.name}`
      } catch (err: any) {
        return `❌ ${err.message}`
      }
    }

    case "switch": {
      const name = rest[0]
      if (!name) return "Usage: /profile switch <name>"
      try {
        const { profile, env } = pm.switch(name)
        const envLines = Object.entries(env)
          .map(([k, v]) => `  $env:${k}="${v}"`)
          .join("\n")
        return (
          `✅ Active profile is now "${profile.name}".\n` +
          `A running server cannot be re-rooted; the switch applies on next launch.\n` +
          `  profile.ps1 run            (uses active profile)\n` +
          `  or set:\n${envLines}`
        )
      } catch (err: any) {
        return `❌ ${err.message}`
      }
    }

    case "env": {
      const name = rest[0] ?? pm.getActive()
      try {
        const env = pm.envFor(name)
        const lines = Object.entries(env).map(([k, v]) => `  $env:${k}="${v}"`)
        return `Environment for profile "${name}":\n${lines.join("\n")}`
      } catch (err: any) {
        return `❌ ${err.message}`
      }
    }

    case "delete": {
      const name = rest[0]
      if (!name) return "Usage: /profile delete <name> [--purge]"
      try {
        const ok = pm.remove(name, { purge: flags.purge === true })
        return ok ? `🗑️ Profile "${name}" deleted${flags.purge === true ? " with its data" : " (data kept on disk)"}.` : `Profile "${name}" not found.`
      } catch (err: any) {
        return `❌ ${err.message}`
      }
    }

    default:
      return `Unknown /profile command "${cmd}".\n${PROFILE_HELP}`
  }
}

export { DEFAULT_PROFILE, estimateTokens }
