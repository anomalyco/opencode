import { ClientError, OpenCode, type SessionStatsInfo } from "@opencode/client"
import { Service } from "@opencode/client/effect/service"
import { TokenUsage } from "@opencode/schema/token-usage"
import { activityCalendar } from "@opencode/util/activity-calendar"
import { Effect, Option } from "effect"
import { EOL } from "node:os"
import { Commands } from "../commands"
import { Runtime } from "../../framework/runtime"
import { ServerConnection } from "../../services/server-connection"
import { errorMessage } from "../../util/error"

const handler = Effect.fn("cli.stats")(function* (input: Runtime.Input<typeof Commands.commands.stats>) {
  const days = Option.getOrUndefined(input.days)
  const year = Option.getOrUndefined(input.year)
  const project = Option.getOrUndefined(input.project) || undefined
  if ([days !== undefined, year !== undefined, input.all].filter(Boolean).length > 1)
    yield* Effect.fail(new Error("--days, --year, and --all cannot be combined"))

  const server = yield* ServerConnection.resolve()
  const client = OpenCode.make({ baseUrl: server.endpoint.url, headers: Service.headers(server.endpoint) })
  const range = statsRange({ days, year, all: input.all })
  const projectID =
    project === "."
      ? yield* request(server.endpoint.url, (signal) =>
          client.location
            .get({ location: { directory: process.cwd() } }, { signal })
            .then((location) => location.project.id),
        )
      : project
  const details = input.models || input.tools || input.cost || input.full
  const stats = yield* request(server.endpoint.url, (signal) =>
    client.experimental.session.stats(
      {
        from: range.from,
        to: range.to,
        project: projectID,
        timezone: Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC",
        tools: input.json || input.tools || input.full ? "detail" : details ? "none" : "summary",
      },
      { signal },
    ),
  )
  const output = input.json
    ? JSON.stringify(stats, null, 2)
    : renderStats(stats, {
        label: range.label,
        scope: project === undefined ? "all projects" : project === "." ? "current project" : "selected project",
        models: input.models || input.full,
        tools: input.tools || input.full,
        cost: input.cost || input.full,
        limit: input.limit,
        color: process.stdout.isTTY && process.env.NO_COLOR === undefined,
        width: process.stdout.columns ?? 80,
      })
  process.stdout.write(output + EOL)
})

export default Runtime.handler(Commands.commands.stats, (input) =>
  handler(input).pipe(
    Effect.catch((error) =>
      Effect.sync(() => {
        process.stderr.write(errorMessage(error) + EOL)
        process.exitCode = 1
      }),
    ),
  ),
)

export function request<A>(url: string, run: (signal: AbortSignal) => Promise<A>) {
  return Effect.tryPromise({
    try: () => run(AbortSignal.timeout(30_000)),
    catch: (cause) =>
      cause instanceof ClientError && cause.reason === "Transport"
        ? new Error(`Could not reach server at ${url}`, { cause })
        : cause,
  })
}

type RenderOptions = {
  label: string
  scope: string
  models: boolean
  tools: boolean
  cost: boolean
  limit: number
  color: boolean
  width: number
}

const colors = terminalPalette()

export function renderStats(stats: SessionStatsInfo, options: RenderOptions) {
  const totalTokens = TokenUsage.total(stats.tokens)
  const toolTotals = stats.tools.mode === "none" ? undefined : stats.tools.totals
  const terminalTools = toolTotals ? toolTotals.succeeded + toolTotals.failed : 0
  const toolRate = !toolTotals || terminalTools === 0 ? undefined : (toolTotals.succeeded / terminalTools) * 100
  const primary = `1;${colors.primary}`
  const sessionLine = [
    metricCount(stats.sessions, "session", options.color),
    stats.subagents > 0 ? metricCount(stats.subagents, "subagent", options.color) : undefined,
  ]
    .filter((value) => value !== undefined)
    .join(" · ")
  const toolSummary = !toolTotals
    ? "tool stats unavailable"
    : toolRate === undefined
      ? "no tool calls"
      : `${style(formatPercent(toolRate), primary, options.color)} tool success`
  const details = options.models || options.tools || options.cost
  const empty = stats.sessions === 0 && stats.prompts === 0 && stats.steps === 0
  const heading = `${style("opencode stats", primary, options.color)} ${style(`· ${options.label} · ${options.scope}`, "2", options.color)}`
  const lines = details
    ? [style(`${options.label} · ${options.scope}`, "2", options.color)]
    : empty
      ? [
          heading,
          "",
          style("no activity in this range", "2", options.color),
          "",
          style("opencode.ai", "2", options.color),
        ]
      : [
          heading,
          "",
          ...renderActivity(stats.activity, stats.range.from, stats.range.to, options.color, options.width),
          "",
          sessionLine,
          `${metricCount(stats.prompts, "prompt", options.color)} · ${metricCount(stats.steps, "step", options.color)} · ${metricCount(totalTokens, "token", options.color)}`,
          `${toolSummary} · ${metricCount(stats.activeDays, "active day", options.color)} · best streak ${style(stats.streak.toString(), primary, options.color)} day${stats.streak === 1 ? "" : "s"}`,
          "",
          style("opencode.ai", "2", options.color),
        ]

  if (options.cost) lines.push(...(lines.length > 0 ? [""] : []), ...renderCost(stats))
  if (options.models)
    lines.push(...(lines.length > 0 ? [""] : []), ...renderModels(stats, options.limit, options.width))
  if (options.tools) lines.push(...(lines.length > 0 ? [""] : []), ...renderTools(stats, options.limit, options.width))
  return lines.join(EOL)
}

function statsRange(input: { days?: number; year?: number; all: boolean }) {
  const now = new Date()
  const to = now.getTime() + 1
  if (input.all) return { from: undefined, to, label: "all time" }
  if (input.days !== undefined) {
    const from = new Date(now.getFullYear(), now.getMonth(), now.getDate())
    from.setDate(from.getDate() - Math.max(0, input.days - 1))
    return {
      from: from.getTime(),
      to,
      label: input.days === 0 || input.days === 1 ? "today" : `last ${input.days} days`,
    }
  }
  const year = input.year ?? now.getFullYear()
  return {
    from: new Date(year, 0, 1).getTime(),
    to: year === now.getFullYear() ? to : new Date(year + 1, 0, 1).getTime(),
    label: year === now.getFullYear() ? `${year} so far` : year.toString(),
  }
}

function renderActivity(
  activity: SessionStatsInfo["activity"],
  from: number,
  to: number,
  color: boolean,
  width: number,
) {
  const calendar = activityCalendar({ activity, from, to, maxWeeks: width - 4 })
  const months = calendar.months
    .map((month, index) =>
      (index === calendar.months.length - 1 || month.label.length <= month.span ? month.label : "").padEnd(month.span),
    )
    .join("")
    .trimEnd()
  const weekdays = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
  return [
    style(
      calendar.clipped ? `activity · last ${calendar.weeks.length} weeks` : "activity",
      `1;${colors.primary}`,
      color,
    ),
    `   ${style(months, "2", color)}`,
    ...weekdays.flatMap((label, day) => [
      `${style(label, "2", color)} ${calendar.weeks.map((week) => (week[day].level < 0 ? " " : paintActivity(week[day].level, color))).join("")}`,
      ...(day === weekdays.length - 1 ? [] : [""]),
    ]),
    "",
    `   ${style("less", "2", color)} ${[0, 1, 2, 3, 4].map((level) => paintActivity(level, color)).join("")} ${style("more", "2", color)}`,
  ]
}

function renderCost(stats: SessionStatsInfo) {
  const input = stats.tokens.input + stats.tokens.cache.read + stats.tokens.cache.write
  const cached = input === 0 ? 0 : (stats.tokens.cache.read / input) * 100
  return [
    "COST & TOKENS",
    row("cost", `$${stats.cost.toFixed(2)}`),
    row("input", formatNumber(stats.tokens.input)),
    row("output", formatNumber(stats.tokens.output)),
    row("reasoning", formatNumber(stats.tokens.reasoning)),
    row("cache read", formatNumber(stats.tokens.cache.read)),
    row("cache write", formatNumber(stats.tokens.cache.write)),
    row("cached input", formatPercent(cached)),
  ]
}

function renderModels(stats: SessionStatsInfo, limit: number, width: number) {
  if (stats.models.length === 0) return ["MODELS", "  no model usage"]
  const models = stats.models.slice(0, limit)
  const more = stats.models.length - models.length
  if (width < 68)
    return [
      "MODELS",
      ...models.flatMap((item) => [
        truncate(
          `${item.model.providerID}/${item.model.id}${item.model.variant ? `#${item.model.variant}` : ""}`,
          width,
        ),
        `  ${formatNumber(TokenUsage.total(item.tokens))} tokens · ${formatNumber(item.steps)} steps · $${item.cost.toFixed(2)}`,
      ]),
      ...(more > 0 ? ["", `+${more.toLocaleString("en-US")} more model${more === 1 ? "" : "s"}`] : []),
    ]
  return [
    "MODELS",
    tableHeader("model", "tokens", "steps", "cost"),
    ...models.map((item) =>
      tableRow(
        `${item.model.providerID}/${item.model.id}${item.model.variant ? `#${item.model.variant}` : ""}`,
        formatNumber(TokenUsage.total(item.tokens)),
        formatNumber(item.steps),
        `$${item.cost.toFixed(2)}`,
      ),
    ),
    ...(more > 0 ? ["", `+${more.toLocaleString("en-US")} more model${more === 1 ? "" : "s"}`] : []),
  ]
}

function renderTools(stats: SessionStatsInfo, limit: number, width: number) {
  if (stats.tools.mode !== "detail") return ["TOOL RELIABILITY", "  tool details unavailable"]
  if (stats.tools.usage.length === 0) return ["TOOL RELIABILITY", "  no tool calls"]
  const tools = stats.tools.usage.slice(0, limit)
  const more = stats.tools.usage.length - tools.length
  if (width < 68)
    return [
      "TOOL RELIABILITY",
      ...tools.flatMap((tool) => {
        const terminal = tool.succeeded + tool.failed
        return [
          truncate(tool.name, width),
          `  ${formatNumber(tool.calls)} calls · ${terminal === 0 ? "-" : formatPercent((tool.failed / terminal) * 100)} error · ${tool.durationP50 === undefined ? "-" : formatDuration(tool.durationP50)} p50`,
        ]
      }),
      "",
      `${formatNumber(stats.tools.totals.succeeded + stats.tools.totals.failed)} finished calls · ${formatNumber(stats.tools.totals.unfinished)} unfinished`,
      ...(more > 0 ? [`+${more.toLocaleString("en-US")} more tool${more === 1 ? "" : "s"}`] : []),
    ]
  return [
    "TOOL RELIABILITY",
    tableHeader("tool", "calls", "error", "p50"),
    ...tools.map((tool) => {
      const terminal = tool.succeeded + tool.failed
      return tableRow(
        tool.name,
        formatNumber(tool.calls),
        terminal === 0 ? "-" : formatPercent((tool.failed / terminal) * 100),
        tool.durationP50 === undefined ? "-" : formatDuration(tool.durationP50),
      )
    }),
    "",
    `${formatNumber(stats.tools.totals.succeeded + stats.tools.totals.failed)} finished calls · ${formatNumber(stats.tools.totals.unfinished)} unfinished`,
    ...(more > 0 ? [`+${more.toLocaleString("en-US")} more tool${more === 1 ? "" : "s"}`] : []),
  ]
}

function row(label: string, value: string) {
  return `  ${label.padEnd(20)}${value}`
}

function tableHeader(label: string, second: string, third: string, fourth: string) {
  return tableRow(label, second, third, fourth)
}

const graphemes = new Intl.Segmenter(undefined, { granularity: "grapheme" })

function tableRow(label: string, second: string, third: string, fourth: string) {
  return `${padEndWidth(truncate(label, 34), 34)}${second.padStart(10)}${third.padStart(12)}${fourth.padStart(12)}`
}

function padEndWidth(value: string, width: number) {
  const padding = width - displayWidth(value)
  return padding > 0 ? value + " ".repeat(padding) : value
}

function truncate(value: string, width: number) {
  if (width <= 0) return ""
  if (displayWidth(value) <= width) return value
  if (width === 1) return "…"
  let result = ""
  let used = 0
  for (const part of graphemes.segment(value)) {
    const next = displayWidth(part.segment)
    if (used + next > width - 1) break
    result += part.segment
    used += next
  }
  return result + "…"
}

function displayWidth(value: string) {
  if (typeof Bun !== "undefined") return Bun.stringWidth(value)
  let total = 0
  for (const part of graphemes.segment(value)) {
    const codePoint = part.segment.codePointAt(0)
    if (codePoint === undefined) continue
    if (/^\p{Mark}+$/u.test(part.segment) || /[\u0000-\u001F\u007F-\u009F\u200B-\u200D\uFE00-\uFE0F]/u.test(part.segment)) {
      if (!part.segment.includes("\u200D")) continue
    }
    total += isWideSegment(part.segment, codePoint) ? 2 : 1
  }
  return total
}

function isWideSegment(segment: string, codePoint: number) {
  if (/\p{Emoji_Presentation}|\uFE0F|\u200D/u.test(segment)) return true
  return (
    codePoint >= 0x1100 &&
    (codePoint <= 0x115f ||
      codePoint === 0x2329 ||
      codePoint === 0x232a ||
      (codePoint >= 0x2e80 && codePoint <= 0xa4cf && codePoint !== 0x303f) ||
      (codePoint >= 0xac00 && codePoint <= 0xd7a3) ||
      (codePoint >= 0xf900 && codePoint <= 0xfaff) ||
      (codePoint >= 0xfe10 && codePoint <= 0xfe19) ||
      (codePoint >= 0xfe30 && codePoint <= 0xfe6f) ||
      (codePoint >= 0xff00 && codePoint <= 0xff60) ||
      (codePoint >= 0xffe0 && codePoint <= 0xffe6) ||
      (codePoint >= 0x20000 && codePoint <= 0x3fffd))
  )
}

const units = ["k", "m", "b"]

function formatNumber(value: number) {
  if (value < 1_000) return Math.round(value).toLocaleString("en-US")
  // Pick the unit after rounding, so 999,960 is 1m rather than 1000k.
  const index = units.findIndex(
    (_, index) => index === units.length - 1 || Number((value / 1_000 ** (index + 1)).toFixed(1)) < 1_000,
  )
  return `${trimDecimal(value / 1_000 ** (index + 1))}${units[index]}`
}

function trimDecimal(value: number) {
  return value.toFixed(1).replace(/\.0$/, "")
}

function formatPercent(value: number) {
  return `${value.toFixed(value >= 10 ? 1 : 2)}%`
}

function formatDuration(value: number) {
  if (value < 1_000) return `${Math.round(value)}ms`
  return `${trimDecimal(value / 1_000)}s`
}

function metricCount(value: number, noun: string, color: boolean) {
  return `${style(formatNumber(value), `1;${colors.primary}`, color)} ${noun}${value === 1 ? "" : "s"}`
}

function style(value: string, code: string, color: boolean) {
  return color ? `\x1b[${code}m${value}\x1b[0m` : value
}

function paintActivity(level: number, color: boolean) {
  const glyph = ["·", "░", "▒", "▓", "█"][level]
  if (!color) return glyph
  if (level === 0) return `\x1b[2m${glyph}\x1b[22m`
  return `\x1b[${colors.activity[level - 1]}m${glyph}\x1b[39m`
}

function terminalPalette() {
  const background = Number(process.env.COLORFGBG?.split(";").at(-1))
  if (Number.isFinite(background) && background >= 7)
    return {
      primary: "38;2;59;125;216",
      activity: ["38;2;153;169;192", "38;2;122;155;200", "38;2;90;140;208", "38;2;59;125;216"],
    }
  if (Number.isFinite(background))
    return {
      primary: "38;2;250;178;131",
      activity: ["38;2;117;99;87", "38;2;161;125;102", "38;2;206;152;116", "38;2;250;178;131"],
    }
  return { primary: "36", activity: ["2;36", "36", "1;36", "1;96"] }
}
