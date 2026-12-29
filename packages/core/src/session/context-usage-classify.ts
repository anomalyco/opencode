import type { BucketID } from "@opencode/schema/session-context-usage"
import { isRecord } from "@opencode/util/record"
import type { SessionMessage } from "./message.js"

export interface GlobalPaths {
  readonly home: string
  readonly config: string
}

const FILE_INNER = new Set(["read", "edit", "write", "grep", "glob", "ls"])
const FILE_DIRECT = new Set([...FILE_INNER, "list"])
const SHELL_TOOLS = new Set(["shell", "bash"])
const norm = (s: string) => s.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase()
const str = (v: unknown) => (typeof v === "string" ? v : "")
const compact = (s: string, max = 48) => s.replace(/\s+/g, " ").trim().slice(0, max)

/** Estimates tokens from chars (4.0 prose default; pass 3.5 for dense code, schemas, or tool I/O). */
export const estimateTokens = (chars: number, cpt = 4.0) => (chars > 0 ? Math.round(chars / cpt) : 0)

export const promptCharsPerToken = (source: string) =>
  source === "core/codemode" || source.startsWith("tool/") || source.startsWith("api/") ? 3.5 : 4.0

export const isGlobalAgentsPath = (rawPath: string, paths: GlobalPaths) => {
  const n = norm(rawPath)
  const cfg = norm(paths.config)
  if (cfg && n.startsWith(`${cfg}/`)) return true
  const home = norm(paths.home)
  return home.length > 0 && n.startsWith(`${home}/.`)
}

const SOURCE_BUCKET: Readonly<Record<string, BucketID>> = {
  "core/codemode": "cm_catalog",
  "core/codemode-file": "cm_catalog",
  "core/codemode-agents": "cm_catalog",
  "core/mcp-guidance": "mcp",
  "core/skill-guidance": "skills",
  "core/instructions": "agents_local",
  "core/cwd-instructions": "agents_local",
}

export const bucketForSource = (key: string): BucketID => SOURCE_BUCKET[key] ?? "baseline"

export function classifyToolCall(
  name: string,
  input: unknown,
  metadata: unknown,
): { readonly cat: BucketID; readonly label: string; readonly isCm: boolean } {
  const inp = isRecord(input) ? input : undefined
  if (name === "execute") {
    const calls = isRecord(metadata) && Array.isArray(metadata.toolCalls) ? metadata.toolCalls : []
    const kinds = new Set<"files" | "shell" | "other">()
    let path = "",
      cmd = "",
      tool = ""
    for (const c of calls) {
      if (!isRecord(c)) continue
      const inner = str(c.tool)
      if (!tool && inner) tool = inner
      const ci = isRecord(c.input) ? c.input : undefined
      if (!path) path = str(ci?.path)
      if (!cmd) cmd = str(ci?.command)
      kinds.add(FILE_INNER.has(inner) ? "files" : SHELL_TOOLS.has(inner) ? "shell" : "other")
    }
    if (kinds.size === 1 && kinds.has("files")) return { cat: "files", label: path || "execute", isCm: false }
    if (kinds.size === 1 && kinds.has("shell")) return { cat: "shell", label: compact(cmd) || "shell", isCm: false }
    return { cat: "codemode", label: tool ? `execute (${tool})` : "execute", isCm: true }
  }
  if (name === "skill") return { cat: "skills", label: str(inp?.id) || "skill", isCm: false }
  if (name === "subagent" || name === "task")
    return { cat: "agents", label: compact(str(inp?.description)) || name, isCm: false }
  if (FILE_DIRECT.has(name))
    return { cat: "files", label: str(inp?.path) || str(inp?.filePath) || str(inp?.pattern) || name, isCm: false }
  if (SHELL_TOOLS.has(name)) return { cat: "shell", label: compact(str(inp?.command)) || "shell", isCm: false }
  return { cat: "codemode", label: name, isCm: true }
}

const SYNTHETIC_SRC: Readonly<Record<string, readonly [BucketID, number]>> = {
  subagent: ["agents", 4.0],
  codemode: ["codemode", 3.5],
  shell: ["shell", 3.5],
}

export function classifySynthetic(message: SessionMessage.Synthetic, paths: GlobalPaths) {
  const { text, description, metadata } = message
  const instr = isRecord(metadata?.instruction) ? metadata.instruction : undefined
  const files = Array.isArray(instr?.paths) ? instr.paths.filter((p): p is string => typeof p === "string" && !!p) : []
  if (files.length > 0) {
    const blocks = files.length > 1 ? text.split(/\n\n(?=Instructions from: )/) : [text]
    const share = Math.max(1, Math.round(text.length / files.length))
    return files.map((file, i) => {
      const cat: BucketID = isGlobalAgentsPath(file, paths) ? "agents_global" : "agents_local"
      const chars = blocks.length === files.length ? blocks[i]!.length : share
      return { cat, label: file, chars, est: Math.max(1, estimateTokens(chars)) }
    })
  }
  const src = str(metadata?.source)
  const hit = SYNTHETIC_SRC[src]
  const cat: BucketID = hit ? hit[0] : "notices"
  const label = description || (hit ? src : src ? `${src} notice` : "notice")
  return [{ cat, label, chars: text.length, est: estimateTokens(text.length, hit ? hit[1] : 4.0) }]
}

/** Routes a durable `<system-update>` notice using `metadata.instructionSources` (see `message-updater.ts`). */
export function routeSystemUpdate(message: SessionMessage.System) {
  if (!message.text) return []
  const raw = message.metadata?.instructionSources
  const source = Array.isArray(raw) ? (raw.find((s): s is string => typeof s === "string" && s.length > 0) ?? "") : ""
  const cat: BucketID = source ? bucketForSource(source) : "notices"
  return [
    {
      source,
      cat,
      chars: message.text.length,
      est: Math.max(1, estimateTokens(message.text.length, promptCharsPerToken(source))),
    },
  ]
}
