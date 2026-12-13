import type { UiI18n } from "@opencode/ui/context/i18n"
import { getFilename } from "@opencode/util/path"
import { cappedExecuteToolCallCount } from "../../message/current-tool-state"
import { factsOf, summarize, withoutFallbacks, type FactMode, type FactPart } from "../../timeline/facts"
import { CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, splitToolNamespace } from "../codemode"
import { launchKeys, verbKeys, workKey } from "../events"
import type { ActivityGroupPart } from "./context-group"

// The most consequential work names a group: changing files over running commands, and both over reading.
const modePriority: FactMode[] = ["edit", "run", "tool", "explore"]

const modeVerb = {
  explore: "ui.timeline.activity.explored",
  edit: "ui.timeline.activity.edited",
  run: "ui.timeline.activity.ran",
  tool: "ui.timeline.activity.used",
} as const

/**
 * A group's parts as facts. What background work reported counts as its outcome; notices count nothing. A script's
 * files count where they are placed, so only those in the group.
 */
export function activityFacts(parts: readonly ActivityGroupPart[], scriptSteps = false) {
  const facts = factsOf(
    parts.flatMap((part, index): FactPart[] => {
      // Thoughts one after another count as one, as they show.
      if (part.type === "reasoning") return parts[index - 1]?.type === "reasoning" ? [] : [part]

      if (part.type === "tool") return [part]

      if (part.type !== "event") return []
      const { kind, verb, failed } = part.event

      return [{ type: "outcome", id: part.id, outcome: { kind, verb, failed, key: workKey(part.event) } }]
    }),
    true,
    scriptSteps,
  )

  return withoutFallbacks([
    ...facts.filter((fact) => fact.kind !== "file" || fact.via !== "script"),
    ...parts.flatMap((part) => (part.type === "file" ? [part.file] : [])),
  ])
}

/**
 * Names a stretch of the agent's work by its main mode, then what its other calls did: "Edited 4 files · 2 commands,
 * started 1 shell". A background shell is counted once by its outcome.
 */
export function activityLabel(parts: readonly ActivityGroupPart[], i18n: UiI18n, scriptSteps = false) {
  const cappedScripts = new Map(
    parts.flatMap((part) => {
      if (part.type !== "tool") return []
      const count = cappedExecuteToolCallCount(part)

      return count ? [[part, count] as const] : []
    }),
  )

  const capped = [...cappedScripts.values()].reduce((total, count) => total + count, 0)
  const cappedLabel = capped ? [i18n.plural("ui.tool.execute.calls", capped)] : []
  const facts = activityFacts(parts.filter((part) => part.type !== "tool" || !cappedScripts.has(part)), scriptSteps)
  const summary = summarize(facts)
  const launches = summary.background.verbs
  const launched = launches.map((bucket) => i18n.plural(launchKeys[bucket.verb], bucket.count))

  // Files a script changed name the group as edits do, where they are placed in it.
  // Counting a script's steps, an edit step leads only once its files have landed.
  const mode = modePriority.find((item) =>
    item === "edit" && scriptSteps
      ? summary.files.length > 0
      : summary.modes[item] > 0 || (item === "edit" && summary.files.length > 0),
  )

  if (!mode) {
    const [first, ...rest] = launches

    if (!first) {
      if (!capped) return

      return { verb: i18n.t(modeVerb.tool), main: i18n.plural("ui.tool.execute.calls", capped), others: [] }
    }

    return {
      verb: i18n.t(verbKeys[first.verb]),
      main: i18n.plural("ui.timeline.event.shells", first.count),
      others: [...rest.map((bucket) => i18n.plural(launchKeys[bucket.verb], bucket.count)), ...cappedLabel],
    }
  }

  const files = summary.files

  const foregroundCalls = facts.flatMap((fact) => (fact.kind === "call" && !fact.background ? [fact] : []))
  const codemodeSearches = foregroundCalls.filter((call) => call.name === CODEMODE_SEARCH_TOOL).length
  const modelCalls = foregroundCalls.filter((call) => call.name === CODEMODE_LLM_TOOL).length

  // Reads count as files where exploring names the group, and as reads beside other work.
  const explore = (main: boolean) =>
    [
      [main ? "ui.timeline.activity.files" : "ui.timeline.activity.reads", summary.reads] as const,
      ["ui.timeline.activity.searches", summary.searches + codemodeSearches] as const,
      ["ui.timeline.activity.webSearches", summary.webSearches] as const,
      ["ui.timeline.activity.pages", summary.pages] as const,
      ["ui.timeline.activity.skills", summary.skills] as const,
    ].flatMap(([key, value]) => (value > 0 ? [i18n.plural(key, value)] : []))

  // Commands are counted, never quoted: a command can be any length.
  const commands = summary.commands ? [i18n.plural("ui.timeline.activity.commands", summary.commands)] : []

  // Flattened namespaced MCP/arbitrary tools render their raw namespace inside inline mono chips.
  const directNamespaces = [
    ...new Set(
      foregroundCalls.flatMap((call) => {
        if (call.mode !== "tool" || call.id.includes(":step:")) return []
        const ns = splitToolNamespace(call.name)?.namespace

        return ns ? [ns] : []
      }),
    ),
  ]

  const directNamespaceTools = new Set(
    foregroundCalls.flatMap((call) =>
      call.mode === "tool" && !call.id.includes(":step:") && splitToolNamespace(call.name) ? [call.name] : [],
    ),
  )

  const remainingTools = summary.tools.filter((name) => name !== CODEMODE_LLM_TOOL && !directNamespaceTools.has(name))
  // Counting a script's steps, tools the timeline doesn't know read as one "Tool", after the ones it does.
  const titles = remainingTools.map((name) => toolTitle(name, i18n))
  const other = i18n.t("ui.timeline.activity.otherTool")
  const unknown = scriptSteps && remainingTools.some((name, index) => titles[index] === name)

  const used = [
    ...(modelCalls > 0 ? [i18n.plural("ui.timeline.activity.modelCalls", modelCalls)] : []),
    ...new Set(titles.filter((title, index) => !scriptSteps || title !== remainingTools[index])),
    ...(unknown ? [other] : []),
  ]

  const others = {
    explore: explore(false),
    edit: files.length ? [i18n.plural("ui.timeline.activity.editedFiles", files.length)] : [],
    run: commands,
    tool: used,
  }

  const main = {
    // A few files read better by name; past that, the count says more than a list that truncates.
    edit:
      files.length <= 2
        ? files.map((path) => getFilename(path)).join(", ")
        : i18n.plural("ui.timeline.activity.files", files.length),
    run: commands[0]!,
    tool: used.join(", "),
    explore: explore(true).join(", "),
  }[mode]

  return {
    verb: i18n.t(modeVerb[mode]),
    main,
    chips: mode === "tool" ? directNamespaces : [],
    others: [...modePriority.filter((item) => item !== mode).flatMap((item) => others[item]), ...launched, ...cappedLabel],
    otherChips: mode !== "tool" ? directNamespaces : [],
    otherChipsVerb:
      mode !== "tool" && directNamespaces.length > 0 ? i18n.t("ui.timeline.activity.usedOther") : undefined,
  }
}

/** An activity label as one line of text, where there is one. */
export function activityText(value: ReturnType<typeof activityLabel>) {
  if (!value) return

  const head = [value.verb, ...(value.chips ?? []), value.main].filter(Boolean).join(" ")

  const otherChips = value.otherChips?.length
    ? [[value.otherChipsVerb, ...value.otherChips].filter(Boolean).join(" ")]
    : []

  const tail = [...value.others, ...otherChips].filter(Boolean).join(", ")

  return {
    text: [head, tail].filter(Boolean).join(" · "),
  }
}

/** What a group without activity used: its thoughts, or updates. */
export function usedLabel(parts: readonly ActivityGroupPart[], i18n: UiI18n) {
  const count = summarize(activityFacts(parts)).thoughts

  if (!count) {
    const text = i18n.t("ui.messagePart.context.updates")

    return { text, title: "", before: text, count: undefined, between: "", after: "" }
  }

  const title = i18n.plural("ui.messagePart.context.thought", count)
  const text = i18n.plural("ui.messagePart.tools.used", count, { tools: title })
  const index = text.indexOf(title)
  const before = text.slice(0, index).trim()
  const countText = String(count)
  const countIndex = before.indexOf(countText)
  const after = text.slice(index + title.length).trim()

  if (countIndex === -1) return { text, title, before, count: undefined, between: "", after }

  return {
    text,
    title,
    before: before.slice(0, countIndex).trim(),
    count,
    between: before.slice(countIndex + countText.length).trim(),
    after,
  }
}

// What a call is named in a group's label.
function toolTitle(name: string, i18n: UiI18n) {
  const key = {
    read: "ui.tool.read",
    list: "ui.tool.list",
    glob: "ui.tool.glob",
    grep: "ui.tool.grep",
    browser: "ui.tool.browser",
    webfetch: "ui.tool.fetch",
    websearch: "ui.tool.searchWeb",
    subagent: "ui.tool.agent.default",
    shell: "ui.tool.shell",
    execute: "ui.tool.execute",
    edit: "ui.messagePart.title.edit",
    write: "ui.messagePart.title.write",
    patch: "ui.tool.patch",
    question: "ui.tool.questions",
    skill: "ui.tool.skill",
  }[name]

  return key ? i18n.t(key) : name
}
