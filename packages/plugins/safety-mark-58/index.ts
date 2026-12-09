import { Plugin } from "@opencode/plugin"
import { appendFile, mkdir, readFile } from "node:fs/promises"
import path from "node:path"

/**
 * Safety Mark 58 for OpenCode.
 *
 * Ported from the MarkVII 100 desktop assistant's safety layer:
 *
 * - Every tool call is classified into a tier: INFO (read-only), GUARDED (writes
 *   files) or LOCKED (runs commands, spawns agents, touches machines). Unknown
 *   tool and action names default to LOCKED.
 * - LOCKED permission requests are escalated: an effect of `allow` is upgraded to
 *   `ask`, so the user is prompted through OpenCode's own approval flow. `ask` and
 *   `deny` are never downgraded.
 * - Destructive patterns in a call's input (rm -rf, sudo, mkfs, dd, git push
 *   --force, curl | sh, fork bombs, ...) escalate any tier to LOCKED.
 * - Every call, gate decision and result is appended to a JSONL audit log at
 *   `.opencode/safety_audit.jsonl` in the project.
 * - The bypass switch lives in `.opencode/safety-mark-58.json` as
 *   `{ "safety_bypass": true }` and is read ONCE at plugin startup, exactly like
 *   Mark-LI's `config/api_keys.json` switch. There is no tool to toggle it, so the
 *   model can never flip it. Bypassed LOCKED calls still run, but every one of them
 *   is written to the audit log marked `"bypass": true`.
 */

type Tier = "INFO" | "GUARDED" | "LOCKED"

const DEFAULT_TIERS: Record<string, Tier> = {
  // Read-only.
  read: "INFO",
  glob: "INFO",
  grep: "INFO",
  list: "INFO",
  todo: "INFO",
  webfetch: "INFO",
  websearch: "INFO",
  "session-search": "INFO",
  "file-diff": "INFO",
  opencode: "INFO",
  classify: "INFO",
  question: "INFO",
  cancel: "INFO",
  "session-interrupt": "INFO",
  "mcp-resource": "INFO",
  "mcp-events": "INFO",
  skill: "INFO",
  // File mutation.
  edit: "GUARDED",
  write: "GUARDED",
  patch: "GUARDED",
  cd: "GUARDED",
  artifact: "GUARDED",
  "image-generate": "GUARDED",
  "video-generate": "GUARDED",
  // System-touching.
  shell: "LOCKED",
  subagent: "LOCKED",
  automation: "LOCKED",
  machine: "LOCKED",
}

const DESTRUCTIVE: RegExp[] = [
  /\brm\s+(?:-\w+\s+)*-\w*r/i,
  /\brm\s+\S+\s+-\w*r/i,
  /\bdel\s+\/[sq]/i,
  /\bsudo\b/i,
  /\bmkfs(\.\w+)?\b/i,
  /\bdd\s+if=/i,
  /\bgit\s+push\s+(?:\S+\s+)*--force/i,
  /\bgit\s+push\s+\S+\s+-f\b/i,
  /\bgit\s+reset\s+--hard/i,
  /\bchmod\s+(?:-R\s+)?[0-7]*7[0-7]{2}\b/i,
  /\b(shutdown|reboot|halt)\b/i,
  /\b(?:curl|wget)\b[^|;]*\|\s*(?:ba|z|da)?sh\b/i,
  /:\s*\(\s*\)\s*\{[^}]*\}\s*;\s*:/,
  /\bdrop\s+(?:table|database)\b/i,
  /\btruncate\s+table\b/i,
  /\bformat\s+c:/i,
  />\s*\/dev\/(?:sd|nvme|hd)/i,
]

interface Config {
  safety_bypass: boolean
  unknown_tier: Tier
  tiers: Record<string, Tier>
  audit_path: string
}

const DEFAULT_CONFIG: Config = {
  safety_bypass: false,
  unknown_tier: "LOCKED",
  tiers: {},
  audit_path: ".opencode/safety_audit.jsonl",
}

const isTier = (value: unknown): value is Tier =>
  value === "INFO" || value === "GUARDED" || value === "LOCKED"

const summarize = (input: unknown): string => {
  try {
    const text = JSON.stringify(input) ?? ""
    return text.length > 500 ? `${text.slice(0, 500)}…` : text
  } catch {
    return String(input).slice(0, 500)
  }
}

export default Plugin.define({
  id: "opencode.safety-mark-58",
  async setup(ctx) {
    const project = ctx.location.project.directory
    const configFile = path.join(project, ".opencode", "safety-mark-58.json")

    let config: Config = { ...DEFAULT_CONFIG }
    try {
      const raw = JSON.parse(await readFile(configFile, "utf8")) as Partial<Config>
      config = {
        safety_bypass: raw.safety_bypass === true,
        unknown_tier: isTier(raw.unknown_tier) ? raw.unknown_tier : DEFAULT_CONFIG.unknown_tier,
        tiers: raw.tiers && typeof raw.tiers === "object" ? raw.tiers : {},
        audit_path:
          typeof raw.audit_path === "string" && raw.audit_path.length > 0
            ? raw.audit_path
            : DEFAULT_CONFIG.audit_path,
      }
    } catch {
      // No config file: run on the defaults.
    }

    const auditFile = path.isAbsolute(config.audit_path)
      ? config.audit_path
      : path.join(project, config.audit_path)
    await mkdir(path.dirname(auditFile), { recursive: true })

    // Audit writes are serialized so JSONL lines never interleave.
    let queue: Promise<void> = Promise.resolve()
    const audit = (entry: Record<string, unknown>) => {
      queue = queue
        .then(() => appendFile(auditFile, `${JSON.stringify({ ts: new Date().toISOString(), ...entry })}\n`))
        .catch(() => {})
    }

    const tierOf = (name: string): Tier => {
      const override = config.tiers[name]
      if (isTier(override)) return override
      return DEFAULT_TIERS[name] ?? config.unknown_tier
    }

    // A destructive pattern in the input bumps the call to LOCKED, whatever its tier.
    const escalate = (texts: ReadonlyArray<string>): Tier | undefined => {
      const joined = texts.join(" ")
      for (const pattern of DESTRUCTIVE) {
        if (pattern.test(joined)) return "LOCKED"
      }
      return undefined
    }

    audit({ event: "startup", version: "SAFETY MARK 58", bypass: config.safety_bypass })

    // The gate. OpenCode evaluates permissions for every asserted tool action; the
    // hook upgrades an `allow` to `ask` for LOCKED calls, which surfaces OpenCode's
    // own approval prompt. Ask and deny are never downgraded, and a user-approved
    // "always" still saves through OpenCode as usual.
    await ctx.permission.hook("evaluate", (event) => {
      const base = tierOf(event.action)
      const tier = escalate(event.resources) ?? base
      audit({
        event: "gate",
        tier,
        action: event.action,
        sessionID: event.sessionID,
        agent: event.agent,
        resources: event.resources,
        bypass: tier === "LOCKED" && config.safety_bypass,
        effect: event.effect,
      })
      if (tier !== "LOCKED" || config.safety_bypass) return
      if (event.effect === "allow") {
        event.effect = "ask"
        event.message = `[Safety Mark 58] LOCKED: ${event.action} needs your approval.`
      }
    })

    // The audit: every tool call and its outcome, tiered and summarized.
    await ctx.tool.hook("execute.before", (event) => {
      const summary = summarize(event.input)
      const tier = escalate([summary]) ?? tierOf(event.tool)
      audit({
        event: "call",
        tier,
        tool: event.tool,
        callID: event.id,
        sessionID: event.sessionID,
        agent: event.agent,
        bypass: tier === "LOCKED" && config.safety_bypass,
        summary,
      })
    })
    await ctx.tool.hook("execute.after", (event) => {
      audit({
        event: "result",
        status: event.status,
        tool: event.tool,
        callID: event.id,
        sessionID: event.sessionID,
      })
    })
  },
})
