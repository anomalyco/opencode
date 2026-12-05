import type { BucketID, ItemRef } from "@opencode/schema/session-context-usage"
import { isRecord } from "@opencode/util/record"
import type { SessionMessage } from "./message.js"
import type { SessionStored } from "./stored.js"

export interface GlobalPaths {
  readonly home: string
  readonly config: string
}

const FILE_INNER = new Set(["read", "edit", "write", "grep", "glob", "ls"])
const FILE_DIRECT = new Set([...FILE_INNER, "list"])
const SHELL_TOOLS = new Set(["shell", "bash"])
const BG_KIND_RE = /<background-result\b[^>]*\bkind="([^"]+)"/
const BG_CMD_RE = /<background-result\b[^>]*\bcommand="([^"]+)"/
const GLOBAL_HINTS = [
  "/.config/opencode/",
  "/.claude/",
  "/.opencode/agents",
  "/appdata/roaming/opencode/",
  "/appdata/roaming/rune-opencode/",
]

const norm = (s: string) => s.replace(/\\/g, "/").toLowerCase()
const str = (v: unknown) => (typeof v === "string" ? v : "")
const joinPaths = (paths: ReadonlyArray<string>) => {
  const unique = [...new Set(paths)]
  return unique[0] ? (unique.length > 1 ? `${unique[0]} +${unique.length - 1}` : unique[0]) : ""
}
const instrPaths = (meta: Record<string, unknown> | undefined) => {
  const instr = isRecord(meta?.instruction) ? meta.instruction : undefined
  return Array.isArray(instr?.paths)
    ? instr.paths.filter((p): p is string => typeof p === "string" && p.length > 0)
    : []
}

export const estimateTokens = (chars: number, cpt = 3.5) => (chars > 0 ? Math.round(chars / cpt) : 0)
/** Prose baseline sources tokenize near ~4.0 chars/tok; dense catalogs/schemas stay at 3.5. */
export const promptCharsPerToken = (source: string) =>
  source === "core/codemode" || source.startsWith("tool/") || source.startsWith("api/") ? 3.5 : 4.0
export const snippet = (text: string, max: number) => text.replace(/\s+/g, " ").trim().slice(0, max)
export const shortPath = (raw: string) => {
  const parts = raw.replace(/\\/g, "/").split("/").filter(Boolean)
  return parts.length >= 2 ? parts.slice(-2).join("/") : raw
}

export const isGlobalAgentsPath = (rawPath: string, paths: GlobalPaths) => {
  const n = norm(rawPath)
  if (n.includes("/temp/") || n.includes("/worktrees/")) return false
  const cfg = norm(paths.config)
  if (cfg && n.startsWith(`${cfg}/`)) return true
  if (GLOBAL_HINTS.some((hint) => n.includes(hint))) return true
  const home = norm(paths.home)
  return home.length > 0 && n.startsWith(`${home}/.`)
}

export const cleanReasoningLabel = (text: string) => {
  for (const line of text.split(/\r?\n/)) {
    const clean = line
      .replace(/^[*#>\s`]+/, "")
      .replace(/[*_`]+$/, "")
      .replace(/\s+/g, " ")
      .trim()
    if (clean) return clean.slice(0, 52)
  }
  return "Encrypted thinking"
}

const leadingComment = (code: string) => {
  for (const raw of code.split(/\r?\n/)) {
    const t = raw.trim()
    if (!t) continue
    if (!t.startsWith("//")) break
    if (/^\/\/\s*@input:/i.test(t)) continue
    const comment = t.slice(2).replace(/\s+/g, " ").trim()
    if (comment) return comment.slice(0, 44)
  }
  return ""
}

const SOURCE_META: Readonly<Record<string, readonly [string, BucketID, ItemRef["kind"]]>> = {
  "core/codemode": ["Code Mode catalog", "cm_catalog", "instruction_codemode"],
  "core/codemode-agents": ["agent()/llm() guide", "cm_catalog", "instruction_codemode"],
  "core/mcp-guidance": ["MCP server instructions", "mcp", "instruction_mcp"],
  "core/reference-guidance": ["project references", "baseline", "instruction_reference"],
  "core/skill-guidance": ["skills index", "skills", "instruction_skill"],
  "core/machines/v2": ["machines guidance", "baseline", "instruction"],
  "core/machines": ["machines guidance", "baseline", "instruction"],
  "core/instructions": ["AGENTS.md instructions", "agents_local", "instruction_agent"],
  "core/cwd-instructions": ["cwd AGENTS.md instructions", "agents_local", "instruction_agent"],
  "core/date": ["current date", "baseline", "instruction"],
  "core/environment": ["environment", "baseline", "instruction"],
  "core/agent": ["agent instructions", "baseline", "instruction"],
}

export const describeSource = (key: string): { label: string; cat: BucketID; ref: ItemRef } => {
  const hit = SOURCE_META[key]
  if (hit) return { label: hit[0], cat: hit[1], ref: { kind: hit[2], source: key } }
  if (key.startsWith("api/")) {
    return {
      label: `entry: ${key.slice(4)}`,
      cat: "baseline",
      ref: { kind: "instruction", source: key, name: key.slice(4) },
    }
  }
  return { label: key.replace(/^core\//, ""), cat: "baseline", ref: { kind: "instruction", source: key } }
}

export function classifyToolCall(tool: SessionMessage.AssistantTool, nextExecSeq: () => number) {
  const input = isRecord(tool.state.input) ? tool.state.input : undefined
  const meta = tool.state.status === "completed" || tool.state.status === "error" ? tool.state.metadata : undefined
  if (tool.name === "execute") {
    const seq = nextExecSeq()
    const calls = isRecord(meta) && Array.isArray(meta.toolCalls) ? meta.toolCalls : []
    const code = str(input?.code)
    const kinds = new Set<"files" | "shell" | "other">()
    const counts = new Map<string, number>()
    const paths: string[] = []
    let firstCmd = ""
    for (const c of calls) {
      if (!isRecord(c)) continue
      const inner = str(c.tool)
      counts.set(inner, (counts.get(inner) ?? 0) + 1)
      const ci = isRecord(c.input) ? c.input : undefined
      if (str(ci?.path)) paths.push(shortPath(str(ci?.path)))
      if (!firstCmd) firstCmd = str(ci?.command)
      kinds.add(FILE_INNER.has(inner) ? "files" : SHELL_TOOLS.has(inner) ? "shell" : "other")
    }
    if (/Bun\.(file|write|Glob)/.test(code)) kinds.add("files")
    const prov = [...counts.entries()]
      .slice(0, 4)
      .map(([n, c]) => (c > 1 ? `${n}x${c}` : n))
      .join(" · ")
    const comment = leadingComment(code)
    const pathLabel = joinPaths(paths)
    if (kinds.size === 1 && kinds.has("files"))
      return {
        cat: "files" as BucketID,
        label: comment || pathLabel || `Files script #${seq}`,
        detail: prov || "Bun.file",
        isCm: false,
        detailFixed: true,
        execKind: "pure" as const,
      }
    if (kinds.size === 1 && kinds.has("shell"))
      return {
        cat: "shell" as BucketID,
        label: comment || (firstCmd ? snippet(firstCmd, 36) : `shell #${seq}`),
        detail: prov || "shell",
        isCm: false,
        detailFixed: true,
        execKind: "pure" as const,
      }
    return {
      cat: "codemode" as BucketID,
      label: comment || pathLabel || `Script #${seq}`,
      detail: prov || "script",
      isCm: true,
      detailFixed: false,
      execKind: "mixed" as const,
    }
  }
  if (tool.name === "skill")
    return {
      cat: "skills" as BucketID,
      label: str(input?.id) || "skill",
      detail: "loaded skill",
      isCm: false,
      detailFixed: true,
      loadedSkill: true,
    }
  if (tool.name === "subagent" || tool.name === "task")
    return {
      cat: "agents" as BucketID,
      label: (str(input?.description) || tool.name).slice(0, 38),
      detail: "subagent call",
      isCm: false,
      detailFixed: true,
    }
  if (FILE_DIRECT.has(tool.name)) {
    const target = str(input?.path) || str(input?.filePath) || str(input?.pattern)
    return {
      cat: "files" as BucketID,
      label: target ? shortPath(target) : tool.name,
      detail: tool.name,
      isCm: false,
      detailFixed: true,
    }
  }
  if (SHELL_TOOLS.has(tool.name))
    return {
      cat: "shell" as BucketID,
      label: str(input?.command) ? snippet(str(input?.command), 36) : "shell",
      detail: tool.name,
      isCm: false,
      detailFixed: true,
    }
  return { cat: "codemode" as BucketID, label: tool.name, detail: "tool", isCm: true, detailFixed: false }
}

export function classifySynthetic(message: SessionMessage.Synthetic, paths: GlobalPaths) {
  const { text, description, metadata } = message
  const files = instrPaths(metadata)
  if (files.length > 0) {
    const blocks = files.length > 1 ? text.split(/\n\n(?=Instructions from: )/) : [text]
    const share = Math.max(1, Math.round(text.length / files.length))
    return files.map((file, i) => {
      const global = isGlobalAgentsPath(file, paths)
      const chars = blocks.length === files.length ? blocks[i]!.length : share
      return {
        cat: (global ? "agents_global" : "agents_local") as BucketID,
        label: (shortPath(file) || "AGENTS.md").slice(0, 44),
        detail: global ? "global lazy" : "dir-scoped lazy",
        chars,
        est: Math.max(1, estimateTokens(chars)),
      }
    })
  }
  const src = str(metadata?.source)
  const kind =
    src === "subagent" || src === "codemode" || src === "shell"
      ? src
      : src
        ? "notices"
        : (BG_KIND_RE.exec(text)?.[1] ?? "")
  if (kind === "subagent")
    return [
      {
        cat: "agents" as BucketID,
        label: (description || "subagent result").slice(0, 44),
        detail: "subagent result",
        chars: text.length,
        est: estimateTokens(text.length),
      },
    ]
  if (kind === "codemode")
    return [
      {
        cat: "codemode" as BucketID,
        label: (description || "background script").slice(0, 44),
        detail: "background script",
        chars: text.length,
        est: estimateTokens(text.length, 3.1),
      },
    ]
  if (kind === "shell")
    return [
      {
        cat: "shell" as BucketID,
        label: (description || snippet(BG_CMD_RE.exec(text)?.[1] ?? "", 44) || "background shell").slice(0, 44),
        detail: "background shell",
        chars: text.length,
        est: estimateTokens(text.length, 3.1),
      },
    ]
  return [
    {
      cat: "notices" as BucketID,
      label: (description || (src ? `${src} notice` : "harness notice")).slice(0, 44),
      detail: src === "console.watch" ? "watch event" : "harness notice",
      chars: text.length,
      est: estimateTokens(text.length, 3.8),
    },
  ]
}

export function describeKeptMessage(message: SessionMessage.Info | SessionStored.User, paths: GlobalPaths) {
  switch (message.type) {
    case "user": {
      const preview = snippet(message.text, 34)
      if (preview) return { label: `Kept user: ${preview}`, detail: "kept user" }
      const sk = message.skills?.find((s) => s.text !== undefined)
      if (sk) return { label: `Kept skill: ${sk.name}`, detail: "kept skill" }
      const f = message.files?.[0]
      return f?.name
        ? { label: `Kept · ${shortPath(f.name)}`, detail: "kept attachment" }
        : { label: "Kept user message", detail: "kept user" }
    }
    case "assistant": {
      const touched: string[] = []
      let firstTool = ""
      let firstText = ""
      for (const part of message.content) {
        if (part.type === "text" && !firstText) firstText = snippet(part.text, 33)
        if (part.type !== "tool") continue
        if (!firstTool) firstTool = part.name
        const inp = isRecord(part.state.input) ? part.state.input : undefined
        const direct = str(inp?.path) || str(inp?.filePath)
        if (direct) touched.push(shortPath(direct))
        const meta =
          part.state.status === "completed" || part.state.status === "error" ? part.state.metadata : undefined
        if (isRecord(meta) && Array.isArray(meta.toolCalls)) {
          for (const c of meta.toolCalls)
            if (isRecord(c) && isRecord(c.input) && str(c.input.path)) touched.push(shortPath(str(c.input.path)))
        }
      }
      const pl = joinPaths(touched)
      if (pl) return { label: `Kept · ${pl}`, detail: "kept tool" }
      if (firstText) return { label: `Kept reply: ${firstText}`, detail: "kept reply" }
      return { label: firstTool ? `Kept · ${firstTool}` : "Kept reply", detail: firstTool ? "kept tool" : "kept reply" }
    }
    case "skill":
      return { label: `Kept skill: ${message.name}`, detail: "kept skill" }
    case "shell":
      return { label: `Kept shell: ${snippet(message.command, 32) || "shell"}`, detail: "kept shell" }
    case "location-switched":
      return { label: "Kept directory change", detail: "kept notice" }
    case "synthetic": {
      const files = instrPaths(message.metadata)
      if (files[0])
        return {
          label: `Kept · ${shortPath(files[0]) || "AGENTS.md"}`,
          detail: isGlobalAgentsPath(files[0], paths) ? "kept global rules" : "kept rules",
        }
      const src = str(message.metadata?.source) || BG_KIND_RE.exec(message.text)?.[1] || ""
      return { label: src ? `Kept ${src}` : "Kept notice", detail: "kept synthetic" }
    }
    default:
      return { label: "Kept message", detail: "<recent-context>" }
  }
}

const makeUpdateSpan = (source: string, chars: number) => {
  const info = source ? describeSource(source) : undefined
  const cat: BucketID = info ? info.cat : "notices"
  const label =
    cat === "cm_catalog"
      ? "Catalog update"
      : cat === "mcp"
        ? "MCP update"
        : cat === "skills"
          ? "Skills update"
          : info
            ? `${info.label} update`
            : "System update"
  return { source, cat, label, chars, est: Math.max(1, estimateTokens(chars, promptCharsPerToken(source))) }
}

/** Attributes `<system-update>` using persisted `metadata.instructions.spans`, falling back to `instructionSources[0]`. */
export function routeSystemUpdate(message: SessionMessage.System) {
  if (!message.text) return []
  const instructions = isRecord(message.metadata?.instructions) ? message.metadata.instructions : undefined
  const rawSpans = isRecord(instructions?.spans) ? instructions.spans : undefined
  if (rawSpans) {
    const out = Object.entries(rawSpans).flatMap(([src, len]) =>
      typeof len === "number" && len > 0 ? [makeUpdateSpan(src, len)] : [],
    )
    if (out.length > 0) return out
  }
  const sources = Array.isArray(message.metadata?.instructionSources)
    ? message.metadata.instructionSources.filter((s): s is string => typeof s === "string" && s.length > 0)
    : []
  return [makeUpdateSpan(sources[0] ?? "", message.text.length)]
}
