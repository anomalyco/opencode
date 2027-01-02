export function canonicalToolName(name: string) {
  if (name === "bash") return "shell"
  if (name === "task") return "subagent"
  if (name === "apply_patch") return "patch"
  return name
}

export function finiteNumber(value: unknown): number | undefined {
  if (typeof value !== "number" || !Number.isFinite(value)) return
  return value
}

function primitiveEntries(input: Record<string, unknown>, omit: readonly string[] = []) {
  return Object.entries(input).filter(
    ([key, value]) =>
      !omit.includes(key) && (typeof value === "string" || typeof value === "number" || typeof value === "boolean"),
  )
}

export function primitiveInputSummary(input: Record<string, unknown>, omit: readonly string[] = []) {
  const entries = primitiveEntries(input, omit)
  if (entries.length === 0) return ""
  return `[${entries.map(([key, value]) => `${key}=${String(value)}`).join(", ")}]`
}

export type ExecuteCall = {
  tool: string
  status: "running" | "completed" | "error" | "interrupted"
  input?: Record<string, unknown>
}

export function executeCalls(value: unknown): ExecuteCall[] {
  if (!Array.isArray(value)) return []
  return value.flatMap((call) => {
    if (!isRecord(call)) return []
    const tool = call.tool
    const status = call.status
    if (
      typeof tool !== "string" ||
      (status !== "running" && status !== "completed" && status !== "error" && status !== "interrupted")
    )
      return []
    return [{ tool, status, input: isRecord(call.input) ? call.input : undefined }]
  })
}

const MODEL_TOOLS: Record<string, { title: string; running: string; icon: string; pending: string }> = {
  generate_text: { title: "Generate text", running: "Generating text", icon: "✦", pending: "Generating text…" },
  "generate.text": { title: "Generate text", running: "Generating text", icon: "✦", pending: "Generating text…" },
  generate_image: { title: "Generate image", running: "Generating image", icon: "✦", pending: "Generating image…" },
  "generate.image": { title: "Generate image", running: "Generating image", icon: "✦", pending: "Generating image…" },
  generate_video: { title: "Generate video", running: "Generating video", icon: "✦", pending: "Generating video…" },
  "generate.video": { title: "Generate video", running: "Generating video", icon: "✦", pending: "Generating video…" },
  classify: { title: "Classify", running: "Classifying", icon: "◇", pending: "Classifying…" },
}

export function modelToolChrome(tool: string) {
  return MODEL_TOOLS[tool]
}

function filesSummary(files: unknown) {
  if (!Array.isArray(files)) return
  const names = files.flatMap((item) => {
    if (typeof item !== "string" || !item.trim()) return []
    const clean = item.trim().split(/[?#]/, 1)[0]!
    return [clean.split(/[/\\]/).filter(Boolean).at(-1) ?? item.trim()]
  })
  if (names.length === 0) return
  return names.length === 1 ? names[0] : `${names[0]}, +${names.length - 1}`
}

function firstNonEmptyLine(value: string) {
  return value
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find((line) => line.length > 0)
}

export function modelToolSummary(
  tool: string,
  input: Record<string, unknown>,
  running: boolean,
  model?: string,
): string | undefined {
  const chrome = MODEL_TOOLS[tool]
  if (!chrome) return
  const isClassify = tool === "classify"
  const isVideo = tool === "generate_video" || tool === "generate.video"
  const isMedia = isVideo || tool === "generate_image" || tool === "generate.image"
  const rawSubject = isClassify
    ? (typeof input.input === "string"
        ? firstNonEmptyLine(input.input)
        : Array.isArray(input.input)
          ? input.input
              .map((part) =>
                typeof part === "string" ? part : isRecord(part) && typeof part.text === "string" ? part.text : "",
              )
              .map(firstNonEmptyLine)
              .find(Boolean)
          : undefined) ?? filesSummary(input.files)
    : typeof input.prompt === "string"
      ? firstNonEmptyLine(input.prompt)
      : undefined
  const parts = [running ? chrome.running : chrome.title]
  if (rawSubject) {
    const collapsed = rawSubject.replace(/\s+/g, " ")
    const shown = stringWidth(collapsed) > 64 ? Locale.truncateWidth(collapsed, 64) : collapsed
    parts.push(`"${shown}"`)
  }
  if (isClassify && Array.isArray(input.questions)) {
    const names = input.questions
      .flatMap((q) => (isRecord(q) && typeof q.name === "string" ? [q.name.trim()] : []))
      .filter(Boolean)
    if (names.length > 0) {
      const shown = names.length <= 4 ? names.join(", ") : `${names.slice(0, 3).join(", ")}, +${names.length - 3}`
      parts.push(`(${shown})`)
    }
  }
  const tail: string[] = []
  if (isMedia && typeof input.aspect === "string" && input.aspect.trim()) tail.push(input.aspect.trim())
  const duration = isVideo ? finiteNumber(input.duration) : undefined
  if (duration !== undefined && duration > 0) {
    tail.push(Number.isInteger(duration) ? `${duration}s` : `${duration.toFixed(1)}s`)
  }
  if (model?.trim()) tail.push(model.trim())
  return [parts.join(" "), ...tail].join(" · ")
}

export function executeCallSummary(call: ExecuteCall) {
  const input = call.input ?? {}
  const rawModel = typeof input.model === "string" ? input.model : undefined
  const modelSummary = modelToolSummary(call.tool, input, call.status === "running", rawModel)
  if (modelSummary) return modelSummary
  const args = primitiveInputSummary(input).replace(/\s+/g, " ")
  return `${call.tool}${args ? ` ${args}` : ""}`
}

type HttpUrl = { head: string; rest: string }

export function fitExecuteCallSummary(call: ExecuteCall, maxWidth: number) {
  const full = executeCallSummary(call)
  if (modelToolChrome(call.tool)) return full
  if (!Number.isFinite(maxWidth) || maxWidth <= 0) return full
  let overflow = stringWidth(full) - maxWidth
  if (overflow <= 0) return full

  const entries = primitiveEntries(call.input ?? {}).map(([key, value]) => {
    const raw = String(value).replace(/\s+/g, " ")
    return { label: key.replace(/\s+/g, " "), raw, url: parseHttpUrl(raw) }
  })
  if (!entries.some((entry) => entry.url !== undefined)) return full

  const values = entries.map((entry) => entry.raw)
  const trim = (mode: "url-path" | "other" | "url-host") => {
    entries.forEach((entry, index) => {
      if (overflow <= 0 || (mode === "other") === Boolean(entry.url)) return
      const width = stringWidth(values[index]!)
      const min =
        mode === "url-path"
          ? Math.min(
              width,
              stringWidth(entry.url!.head) + (entry.url!.rest.startsWith("/") ? 2 : entry.url!.rest ? 1 : 0),
            )
          : mode === "other"
            ? width <= 4
              ? width
              : 1
            : 1
      const limit = Math.max(min, width - overflow)
      if (limit >= width) return
      const next = entry.url ? shortenUrl(entry.url, limit) : Locale.truncateWidth(values[index]!, limit)
      values[index] = next
      overflow -= width - stringWidth(next)
    })
  }
  trim("url-path")
  trim("other")
  const urlWidth = entries.reduce((sum, entry, index) => sum + (entry.url ? stringWidth(values[index]!) : 0), 0)
  if (overflow > 0 && overflow < urlWidth) trim("url-host")

  return `${call.tool} [${entries.map((entry, index) => `${entry.label}=${values[index]!}`).join(", ")}]`
}

function parseHttpUrl(value: string): HttpUrl | undefined {
  const trimmed = value.trim()
  const match = trimmed.match(/^(https?:\/\/)([^/?#\\]+)/i)
  if (!match) return
  const parsed = URL.parse(trimmed)
  if (!parsed || (parsed.protocol !== "http:" && parsed.protocol !== "https:") || !parsed.hostname) return
  const authority = match[2]!
  const at = authority.lastIndexOf("@")
  const head = at === -1 ? `${match[1]!}${authority}` : `${match[1]!}…@${authority.slice(at + 1)}`
  return { head, rest: trimmed.slice(match[0].length) }
}

function shortenUrl(url: HttpUrl, maxWidth: number) {
  const base = `${url.head}${url.rest}`
  if (stringWidth(base) <= maxWidth) return base
  if (!url.rest.startsWith("/")) return Locale.truncateWidth(base, maxWidth)
  const cut = url.rest.search(/[?#]/)
  const pathname = cut === -1 ? url.rest : url.rest.slice(0, cut)
  const segments = pathname.split("/").filter(Boolean)
  if (segments.length < 2) return Locale.truncateWidth(base, maxWidth)
  const compact = `${url.head}/…/${segments.at(-1)!}${pathname.endsWith("/") ? "/" : ""}${cut === -1 ? "" : url.rest.slice(cut)}`
  return stringWidth(compact) <= maxWidth ? compact : Locale.truncateWidth(base, maxWidth)
}

export function webSearchProviderName(provider: unknown) {
  if (typeof provider !== "string" || !provider) return ""
  if (provider === "opencode") return "OpenCode"
  return `${provider[0].toUpperCase()}${provider.slice(1)}`
}

export function webSearchProviderLabel(provider: unknown) {
  const name = webSearchProviderName(provider)
  return name ? `Web Search via ${name}` : "Web Search"
}

export function toolDisplayMetadata(state: unknown): Record<string, unknown> {
  if (!state || typeof state !== "object" || Array.isArray(state)) return {}
  if (!("status" in state) || state.status === "streaming") return {}
  if (!("metadata" in state) || !state.metadata || typeof state.metadata !== "object") return {}
  if (Array.isArray(state.metadata)) return {}
  return state.metadata as Record<string, unknown>
}

export function toolDisplayContent(state: SessionMessageAssistantTool["state"]) {
  if (state.status === "streaming" || state.status === "running") return []
  return state.content ?? []
}

export function nonEmptyToolContent<T>(content: ReadonlyArray<T> | undefined): [T, ...T[]] | undefined {
  if (!content) return undefined
  const [first, ...rest] = content
  return first === undefined ? undefined : [first, ...rest]
}
import type { SessionMessageAssistantTool } from "@opencode/client/promise"
import { Locale } from "./locale"
import { isRecord } from "./record"
import { stringWidth } from "./string-width"
