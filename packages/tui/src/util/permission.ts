import { Locale } from "./locale"
import { canonicalToolName, finiteNumber, webSearchProviderLabel } from "./tool-display"

type Dict = Record<string, unknown>

export type PermissionPresentation = {
  icon: string
  title: string
  lines: string[]
  diff?: string
  patch?: string
  file?: string
}

export type PermissionPresentationInput = {
  action: string
  resources: ReadonlyArray<unknown>
  metadata?: unknown
  input?: unknown
  toolMetadata?: unknown
}

export function permissionPresentation(
  source: PermissionPresentationInput,
  formatPath: (value: string) => string = (value) => value,
): PermissionPresentation {
  const action = canonicalToolName(source.action)
  const input = normalizeInput(action, source.input)
  const metadata = { ...dict(source.toolMetadata), ...dict(source.metadata) }
  const resources = source.resources.filter((item): item is string => typeof item === "string")

  if (action === "edit") {
    const file = text(input.path) || resources[0] || ""
    const first = dict(Array.isArray(metadata.files) ? metadata.files[0] : undefined)
    const diff = text(first.patch) || text(first.diff) || text(metadata.diff) || undefined
    return {
      icon: "→",
      title: `Edit ${formatPath(file)}`,
      lines: [],
      diff,
      patch: diff ? undefined : text(input.patchText) || undefined,
      file,
    }
  }

  if (action === "read" || action === "list") {
    const value = text(input.path) || resources[0] || ""
    const title = action === "read" ? "Read" : "List"
    return {
      icon: "→",
      title: `${title} ${formatPath(value)}`,
      lines: value ? [`Path: ${formatPath(value)}`] : [],
    }
  }

  if (action === "glob" || action === "grep") {
    const pattern = text(input.pattern) || resources[0] || ""
    const title = action === "glob" ? "Glob" : "Grep"
    return {
      icon: "✱",
      title: `${title} "${pattern}"`,
      lines: pattern ? [`Pattern: ${pattern}`] : [],
    }
  }

  if (action === "shell") {
    const command = text(input.command)
    return {
      icon: "#",
      title: "Shell command",
      lines: command ? [`$ ${command}`] : resources.map((item) => `- ${item}`),
    }
  }

  if (action === "subagent") {
    const agent = text(input.agent) || "general"
    const description = text(input.description)
    return {
      icon: "#",
      title: `${Locale.titlecase(agent)} Subagent`,
      lines: description ? [`◉ ${description}`] : [],
    }
  }

  if (action === "webfetch") {
    const url = text(input.url) || text(metadata.url)
    return {
      icon: "%",
      title: `WebFetch ${url}`,
      lines: url ? [`URL: ${url}`] : [],
    }
  }

  if (action === "websearch") {
    const query = text(input.query) || text(metadata.query)
    const title = webSearchProviderLabel(metadata.provider)
    return {
      icon: "◈",
      title: query ? `${title} "${query}"` : title,
      lines: query ? [`Query: ${query}`] : [],
    }
  }

  if (action === "lsp") {
    const file = text(input.path)
    const operation = text(input.operation) || "request"
    const line = finiteNumber(input.line)
    const character = finiteNumber(input.character)
    const position = line !== undefined && character !== undefined ? `${line}:${character}` : undefined
    return {
      icon: "→",
      title: `LSP ${operation}${file ? ` ${formatPath(file)}${position ? `:${position}` : ""}` : ""}`,
      lines: [
        ...(input.operation ? [`Operation: ${operation}`] : []),
        ...(file ? [`Path: ${formatPath(file)}`] : []),
        ...(position ? [`Position: ${position}`] : []),
      ],
    }
  }

  if (action === "external_directory") {
    const raw = text(metadata.parentDir) || text(metadata.filepath) || resources[0] || ""
    const directory = wildcardDirectory(raw)
    return {
      icon: "←",
      title: `Access external directory ${formatPath(directory)}`,
      lines: resources.map((item) => `- ${item}`),
    }
  }

  if (action === "opencode_api") {
    const req = dict(metadata.input)
    const target = text(req.method) && text(req.url) ? `${text(req.method)} ${text(req.url)}` : resources[0] || ""
    const directory = text(req.directory)
    const body = text(req.body)
    return {
      icon: "%",
      title: target ? `OpenCode API ${target}` : "OpenCode API",
      lines: [
        ...(target ? [`Request: ${target}`] : []),
        ...(directory ? [`Directory: ${formatPath(directory)}`] : []),
        ...(body ? [`Body: ${body}`] : []),
      ],
    }
  }

  if (action === "handoff") {
    const message = text(metadata.message) || text(input.message)
    return {
      icon: "→",
      title: "Send to main agent",
      lines: message ? message.split("\n") : [],
    }
  }

  if (action === "artifact_publish") {
    return {
      icon: "↑",
      title: `Publish "${text(metadata.title)}" to ${text(metadata.destination)} (${text(metadata.visibility)})`,
      lines: [],
    }
  }

  if (action === "doom_loop") {
    return doomLoopPresentation(dict(source.metadata), source.input, formatPath)
  }

  return {
    icon: "⚙",
    title: `Call tool ${source.action}`,
    lines: [`Tool: ${source.action}`],
  }
}

function doomLoopTargetLine(
  tool: string,
  rawInput: unknown,
  formatPath: (value: string) => string,
): string | undefined {
  const toolAction = canonicalToolName(tool)
  const input = normalizeInput(toolAction, rawInput)
  if (toolAction === "shell") {
    const command = text(input.command)
    return command ? `$ ${command}` : undefined
  }
  if (
    toolAction === "read" ||
    toolAction === "edit" ||
    toolAction === "write" ||
    toolAction === "list" ||
    toolAction === "cd"
  ) {
    const path = text(input.path)
    return path ? `Path: ${formatPath(path)}` : undefined
  }
  if (toolAction === "glob" || toolAction === "grep") {
    const pattern = text(input.pattern)
    return pattern ? `Pattern: ${pattern}` : undefined
  }
  if (toolAction === "webfetch") {
    const url = text(input.url)
    return url ? `URL: ${url}` : undefined
  }
  if (toolAction === "websearch") {
    const query = text(input.query)
    return query ? `Query: ${query}` : undefined
  }
  if (toolAction === "subagent") {
    const description = text(input.description)
    return description ? `◉ ${description}` : undefined
  }
  if (toolAction === "lsp") {
    const path = text(input.path)
    return path ? `Path: ${formatPath(path)}` : undefined
  }
  return undefined
}

function doomLoopPresentation(
  metadata: Dict,
  rawInput: unknown,
  formatPath: (value: string) => string,
): PermissionPresentation {
  const signal = text(metadata.signal)
  const tool = text(metadata.tool) || "tool"
  const count = finiteNumber(metadata.count)
  const aStreak = finiteNumber(metadata.aStreak)
  const target = text(metadata.tool) ? doomLoopTargetLine(tool, rawInput, formatPath) : undefined

  const targetLines = target ? [target] : []
  const standardRecovery =
    "Allow continues this call; reject with feedback to steer the model; plain reject blocks this call."
  const circuitRecovery =
    "Allow resets the loop counter; reject with feedback to steer; plain reject pauses until your next message (or switch models)."

  if (signal === "circuit") {
    return {
      icon: "⟳",
      title: "Pause suspected tool-call loop (circuit breaker)",
      lines: [
        count !== undefined
          ? `Circuit breaker: ${count} consecutive calls produced no new information.`
          : "Circuit breaker: consecutive calls produced no new information.",
        ...targetLines,
        circuitRecovery,
      ],
    }
  }

  if (signal === "a") {
    return {
      icon: "⟳",
      title: "Continue after identical tool outputs",
      lines: [
        count !== undefined
          ? `Signal A: ${tool} returned identical output ${count} times in a row.`
          : `Signal A: ${tool} returned identical output repeatedly.`,
        ...targetLines,
        standardRecovery,
      ],
    }
  }

  if (signal === "b") {
    const corr = aStreak !== undefined ? ` (${tool} repeated ${aStreak} times)` : ""
    return {
      icon: "⟳",
      title: "Continue after repeated no-progress calls",
      lines: [
        count !== undefined
          ? `Signal B: ${count} calls in a row produced no new information${corr}.`
          : `Signal B: recent calls produced no new information${corr}.`,
        ...targetLines,
        standardRecovery,
      ],
    }
  }

  if (signal === "c") {
    return {
      icon: "⟳",
      title: "Continue after repeated identical failures",
      lines: [
        count !== undefined
          ? `Signal C: ${tool} failed ${count} times in a row with the same error.`
          : `Signal C: ${tool} failed repeatedly with the same error.`,
        ...targetLines,
        standardRecovery,
      ],
    }
  }

  if (signal === "guard") {
    const prior = aStreak !== undefined ? ` (${aStreak} identical outputs before)` : ""
    return {
      icon: "⟳",
      title: "Continue after repeated calls in one message",
      lines: [
        count !== undefined
          ? `Same-message guard: ${tool} was emitted ${count} times in one assistant message${prior}.`
          : `Same-message guard: ${tool} repeated within one assistant message${prior}.`,
        ...targetLines,
        standardRecovery,
      ],
    }
  }

  if (signal === "unobserved") {
    return {
      icon: "⟳",
      title: "Continue after repeated background calls",
      lines: [
        count !== undefined
          ? `Unobserved calls: ${tool} ran ${count} times without observable output.`
          : `Unobserved calls: ${tool} ran repeatedly without observable output.`,
        ...targetLines,
        standardRecovery,
      ],
    }
  }

  return {
    icon: "⟳",
    title: "Continue after repeated tool calls",
    lines: ["This keeps the session running despite a suspected tool-call loop."],
  }
}

function wildcardDirectory(value: string) {
  const wildcard = value.indexOf("*")
  if (wildcard === -1) return value
  const prefix = value.slice(0, wildcard)
  if (/^[\\/]+$/.test(prefix) || /^[A-Za-z]:[\\/]$/.test(prefix)) return prefix
  return prefix.replace(/[\\/]+$/, "")
}

export function permissionAlwaysLines(input: { action: string; save?: ReadonlyArray<string> }): string[] {
  const save = input.save ?? []
  if (save.length === 1 && save[0] === "*") {
    return [`This will always allow ${input.action} for this project.`]
  }
  return ["This will always allow the following patterns for this project.", ...save.map((item) => `- ${item}`)]
}

export function permissionOptionLabel(option: "once" | "always" | "reject" | "confirm" | "cancel") {
  if (option === "once") return "Allow once"
  if (option === "always") return "Always allow"
  if (option === "reject") return "Reject"
  if (option === "confirm") return "Confirm"
  return "Cancel"
}

function normalizeInput(action: string, value: unknown): Dict {
  const input = dict(value)
  const path = text(input.path) || text(input.filePath) || text(input.filepath)
  const agent = text(input.agent) || text(input.subagent_type)
  return {
    ...input,
    ...(["read", "edit", "write", "list", "cd", "lsp"].includes(action) && path ? { path } : {}),
    ...(action === "subagent" && agent ? { agent } : {}),
  }
}

function dict(value: unknown): Dict {
  if (!value || typeof value !== "object" || Array.isArray(value)) return {}
  return value as Dict
}

function text(value: unknown) {
  return typeof value === "string" ? value : ""
}
