import {
  measureEditText,
  type RGBA,
  type BoxRenderable,
  type TextareaRenderable,
  type ScrollBoxRenderable,
} from "@opentui/core"
import fuzzysort from "fuzzysort"
import path from "path"
import { firstBy } from "remeda"
import {
  createMemo,
  createResource,
  createEffect,
  onMount,
  onCleanup,
  Index,
  Show,
  createSignal,
  type JSX,
} from "solid-js"
import { createStore } from "solid-js/store"
import { useEditorContext } from "../../context/editor"
import { useClient } from "../../context/client"
import { useData } from "../../context/data"
import { getScrollAcceleration } from "../../util/scroll"
import { useTuiPaths } from "../../context/runtime"
import { useConfig, useModelMentionsExperiment, useNewDesigns } from "../../config"
import { useLocation } from "../../context/location"
import { useTheme } from "../../context/theme"
import { SplitBorder } from "../../ui/border"
import { useRenderer } from "@opentui/solid"
import { useTerminalDimensions } from "../../util/terminal-dimensions"
import { Locale } from "../../util/locale"
import type { ChipData, PromptInfo, PromptPartRef } from "../../prompt/history"
import { useFrecency } from "../../prompt/frecency"
import { deleteCells } from "../../prompt/content"
import { Keymap, type KeymapCommand } from "../../context/keymap"
import { mentionTriggerIndex, slashTriggerIndex } from "../../prompt/display"
import type { FileSystemEntry } from "@opencode/client"
import { Skill } from "@opencode/schema/skill"
import { stringWidth } from "../../util/string-width"
import { parseFileLineRange, stripFileLineRange } from "../../prompt/parse"
import { moveSelection, reconcileSelectionWindow, revealSelectionOffset } from "../../ui/select-controller"
import { directoryAutocomplete, slashArgumentAutocomplete } from "../../prompt/directory-completion"
import {
  joinServerPath,
  listReferenceEntries,
  matchReferenceQuery,
  mentionSearchBase,
  resolveReferenceFile,
  serverFileURL,
} from "../../prompt/reference-completion"

export type AutocompleteRef = {
  onInput: (value: string) => void
  visible: false | "reference" | "command" | "directory"
  completeQueueableCommand: () => boolean
}

export type AutocompleteOption = {
  display: string
  value?: string
  aliases?: string[]
  disabled?: boolean
  description?: string
  isDirectory?: boolean
  onSelect?: () => void
  path?: string
  absolute?: string
  destructive?: { id: string; confirm: string; run: () => void }
  kind?: "skill" | "agent" | "reference" | "model"
  queueable?: boolean
}

type FileOptionEntry = {
  entry: FileSystemEntry
  serverPath: string
  displayPath: string
}

type AutocompleteResults = {
  options: AutocompleteOption[]
  entries: FileOptionEntry[]
  failed: boolean
  mode: AutocompleteRef["visible"]
  query: string
  resolved: boolean
  scope?: string
}

export function Autocomplete(props: {
  value: string
  sessionID?: string
  argumentAutocomplete?: (command: KeymapCommand) => "directory" | undefined
  directoryOptions?: (query: string) => AutocompleteOption[]
  setPrompt: (input: (prompt: PromptInfo) => void) => void
  setExtmark: (part: PromptPartRef, extmarkId: number) => void
  anchor: () => BoxRenderable
  input: () => TextareaRenderable
  ref: (ref: AutocompleteRef) => void
  fileStyleId: number
  agentStyleId: number
  skillStyleId: number
  hasSkill: (id: string) => boolean
  promptPartTypeId: () => number
}) {
  const editor = useEditorContext()
  const renderer = useRenderer()
  const client = useClient()
  const data = useData()
  const keymap = Keymap.use()
  const keymapCommands = Keymap.useCommands()
  const theme = useTheme()
  const dimensions = useTerminalDimensions()
  const frecency = useFrecency()
  const config = useConfig().data
  const newDesigns = useNewDesigns()
  const modelMentions = useModelMentionsExperiment()
  const paths = useTuiPaths()
  const location = useLocation()
  const [store, setStore] = createStore({
    index: 0,
    selected: 0,
    visible: false as AutocompleteRef["visible"],
  })

  const [positionTick, setPositionTick] = createSignal(0)
  const [dismissedValue, setDismissedValue] = createSignal<string>()
  const [confirming, setConfirming] = createSignal<string>()

  createEffect(() => {
    if (!store.visible) return
    const popMode = keymap.mode.push("autocomplete")
    onCleanup(popMode)
  })

  createEffect(() => {
    if (store.visible) {
      let lastPos = { x: 0, y: 0, width: 0 }
      const interval = setInterval(() => {
        const anchor = props.anchor()
        if (anchor.x !== lastPos.x || anchor.y !== lastPos.y || anchor.width !== lastPos.width) {
          lastPos = { x: anchor.x, y: anchor.y, width: anchor.width }
          setPositionTick((t) => t + 1)
        }
      }, 50)

      onCleanup(() => clearInterval(interval))
    }
  })

  const position = createMemo(() => {
    if (!store.visible) return { x: 0, y: 0, width: 0 }
    dimensions()
    positionTick()
    const anchor = props.anchor()
    const parent = anchor.parent
    const parentX = parent?.x ?? 0
    const parentY = parent?.y ?? 0

    return {
      x: anchor.x - parentX,
      y: anchor.y - parentY,
      width: anchor.width,
    }
  })

  const filter = createMemo(() => {
    if (!store.visible) return
    // Track props.value to make memo reactive to text changes
    props.value // <- there surely is a better way to do this, like making .input() reactive

    return props
      .input()
      .getTextRange(store.visible === "directory" ? store.index : store.index + 1, props.input().cursorOffset)
  })

  // filter() reads reactive props.value plus non-reactive cursor/text state.
  // On keypress those can be briefly out of sync, so filter() may return an empty/partial string.
  // Copy it into search in an effect because effects run after reactive updates have been rendered and painted
  // so the input has settled and all consumers read the same stable value.
  const [search, setSearch] = createSignal("")
  createEffect(() => {
    const next = filter()
    setSearch(next ? next : "")
  })

  function insertPart(
    text: string,
    part:
      | { type: "file"; value: NonNullable<PromptInfo["files"]>[number]; path?: string }
      | { type: "agent"; value: NonNullable<PromptInfo["agents"]>[number] }
      | { type: "skill"; value: NonNullable<PromptInfo["skills"]>[number] },
  ) {
    if (part.type === "skill" && props.hasSkill(part.value.id)) return
    const input = props.input()
    const currentCursorOffset = input.cursorOffset

    const needsSpace = input.getTextRange(currentCursorOffset, currentCursorOffset + 1) !== " "
    const prefix = "@"
    const append = prefix + text + (needsSpace ? " " : "")

    deleteCells(input, store.index, currentCursorOffset)
    input.insertText(append)

    const virtualText = prefix + text
    const extmarkStart = store.index
    const extmarkEnd = extmarkStart + measureEditText(virtualText, { widthMethod: renderer.widthMethod })

    const styleId =
      part.type === "file" ? props.fileStyleId : part.type === "skill" ? props.skillStyleId : props.agentStyleId

    const extmarkId = input.extmarks.create({
      start: extmarkStart,
      end: extmarkEnd,
      virtual: true,
      styleId,
      typeId: props.promptPartTypeId(),
      data: { [part.type]: part.value } satisfies ChipData,
    })

    props.setPrompt((draft) => {
      if (part.type === "file") {
        const files = (draft.files ??= [])
        const existingIndex = files.findIndex((file) => file.uri === part.value.uri)
        if (existingIndex !== -1) {
          const existing = files[existingIndex]
          if (existing?.mention) {
            existing.mention.start = extmarkStart
            existing.mention.end = extmarkEnd
            existing.mention.text = virtualText
          }
          return
        }
        if (part.value.mention) {
          part.value.mention.start = extmarkStart
          part.value.mention.end = extmarkEnd
          part.value.mention.text = virtualText
        }
        const index = files.length
        files.push(part.value)
        props.setExtmark({ type: "file", index }, extmarkId)
        return
      }

      if (part.type === "skill") {
        const skills = (draft.skills ??= [])
        if (skills.some((skill) => skill.id === part.value.id)) return
        if (part.value.mention) {
          part.value.mention.start = extmarkStart
          part.value.mention.end = extmarkEnd
          part.value.mention.text = virtualText
        }
        const index = skills.length
        skills.push(part.value)
        props.setExtmark({ type: "skill", index }, extmarkId)
        return
      }

      const agents = (draft.agents ??= [])
      if (part.value.mention) {
        part.value.mention.start = extmarkStart
        part.value.mention.end = extmarkEnd
        part.value.mention.text = virtualText
      }
      const index = agents.length
      agents.push(part.value)
      props.setExtmark({ type: "agent", index }, extmarkId)
    })

    if (part.type === "file" && part.path) frecency.updateFrecency(part.path)
  }

  function createFilePart(
    item: FileSystemEntry,
    filePath: string,
    lineRange?: { startLine: number; endLine?: number },
    displayPath = item.path,
  ) {
    const urlObj = serverFileURL(filePath)
    const filename =
      lineRange && item.type !== "directory"
        ? `${displayPath}#${lineRange.startLine}${lineRange.endLine === undefined ? "-" : lineRange.endLine !== lineRange.startLine ? `-${lineRange.endLine}` : ""}`
        : displayPath

    if (lineRange && item.type !== "directory") {
      urlObj.searchParams.set("start", String(lineRange.startLine))
      if (lineRange.endLine !== undefined) {
        urlObj.searchParams.set("end", String(lineRange.endLine))
      }
    }

    return {
      filename,
      part: {
        type: "file" as const,
        path: displayPath,
        value: {
          uri: urlObj.href,
          name: filename,
          mention: { start: 0, end: 0, text: "" },
        },
      },
    }
  }

  const references = createMemo(() => data.location.reference.list(location.current) ?? [])

  const referenceMatch = createMemo(() => {
    if (store.visible !== "reference") return
    return matchReferenceQuery(search(), references())
  })

  const activeReferenceScope = createMemo(() => {
    const match = referenceMatch()
    if (!match?.nested) return undefined
    return `${match.reference.name}\0${match.reference.path}`
  })

  function normalizeMentionPath(filePath: string) {
    const baseDir = location.current?.directory || data.location.info()?.directory || paths.cwd
    const absolute = path.resolve(filePath)
    const relative = path.relative(baseDir, absolute)

    if (relative && !relative.startsWith("..") && !path.isAbsolute(relative)) {
      return relative.split(path.sep).join("/")
    }

    return absolute.split(path.sep).join("/")
  }

  function insertFileMention(input: { filePath: string; lineStart: number; lineEnd: number }) {
    const item = normalizeMentionPath(input.filePath)
    const lineRange = {
      startLine: input.lineStart,
      endLine: input.lineEnd,
    }
    const { filename, part } = createFilePart({ path: item, type: "file" }, input.filePath, lineRange)
    const index = store.visible === "reference" ? store.index : props.input().cursorOffset

    setStore("visible", false)
    setStore("index", index)
    insertPart(filename, part)
  }

  function insertDirectory(directory: string) {
    const input = props.input()
    deleteCells(input, store.index, input.cursorOffset)
    input.insertText(directory)
  }

  const fileSearchKey = createMemo(
    () => {
      if (!store.visible || store.visible === "command") return
      const match = referenceMatch()
      if (match && !match.nested) return
      const base = mentionSearchBase(search())
      if (store.visible === "directory") {
        return {
          mode: "directory" as const,
          directory: location.current?.directory ?? paths.cwd,
          query: base,
          alias: undefined,
          referencePath: undefined,
          scope: undefined,
        }
      }
      if (match?.nested) {
        return {
          mode: "reference" as const,
          directory: location.current?.directory,
          query: match.subquery,
          alias: match.reference.name,
          referencePath: match.reference.path,
          scope: `${match.reference.name}\0${match.reference.path}`,
        }
      }
      return {
        mode: "reference" as const,
        directory: location.current?.directory,
        query: base,
        alias: undefined,
        referencePath: undefined,
        scope: undefined,
      }
    },
    undefined,
    {
      equals: (left, right) =>
        left === right ||
        (left !== undefined &&
          right !== undefined &&
          left.mode === right.mode &&
          left.directory === right.directory &&
          left.query === right.query &&
          left.alias === right.alias &&
          left.referencePath === right.referencePath &&
          left.scope === right.scope),
    },
  )

  const [files] = createResource(
    fileSearchKey,
    async (input, info): Promise<AutocompleteResults> => {
      const width = props.anchor().width - 4
      if (input.mode === "directory") {
        const result = await directoryAutocomplete(
          client.api.file,
          { directory: input.directory },
          input.query,
          paths.home,
        ).catch(() => undefined)
        if (!result)
          return info.value?.mode === input.mode && info.value.scope === undefined && info.value.query === input.query
            ? { ...info.value, failed: true }
            : { options: [], entries: [], failed: true, mode: input.mode, query: input.query, resolved: false }
        return {
          options: result.map((item) => ({
            display: Locale.truncateMiddle(item.value, width),
            value: item.value,
            isDirectory: true,
            path: item.value,
            absolute: item.absolute,
            onSelect: () => insertDirectory(item.value),
          })),
          entries: [],
          failed: false,
          mode: input.mode,
          query: input.query,
          resolved: true,
        }
      }

      if (input.alias !== undefined && input.referencePath !== undefined) {
        const data = await listReferenceEntries(
          client.api.file,
          { directory: input.directory },
          input.referencePath,
          input.query,
          20,
        )
        if (!data)
          return {
            options: [],
            entries: [],
            failed: true,
            mode: input.mode,
            query: input.query,
            resolved: false,
            scope: input.scope,
          }
        const alias = input.alias
        const referencePath = input.referencePath
        const entries: FileOptionEntry[] = data.flatMap((entry): FileOptionEntry[] => {
          const resolved = resolveReferenceFile(referencePath, alias, entry)
          return resolved ? [{ entry, serverPath: resolved.serverPath, displayPath: resolved.displayPath }] : []
        })
        return {
          options: [],
          entries,
          failed: false,
          mode: input.mode,
          query: input.query,
          resolved: true,
          scope: input.scope,
        }
      }

      const result = await client.api.file
        .find({ query: input.query, limit: 20, location: { directory: input.directory } })
        .then(
          (result) => result,
          () => undefined,
        )

      if (!result)
        return {
          options: [],
          entries: [],
          failed: true,
          mode: input.mode,
          query: input.query,
          resolved: false,
          scope: input.scope,
        }

      const rootDir = result.location.directory || input.directory || ""
      const entries: FileOptionEntry[] = result.data.map((entry) => ({
        entry,
        serverPath: joinServerPath(rootDir, entry.path),
        displayPath: entry.path,
      }))

      return {
        options: [],
        entries,
        failed: false,
        mode: input.mode,
        query: input.query,
        resolved: true,
        scope: input.scope,
      }
    },
    {
      initialValue: {
        options: [],
        entries: [],
        failed: false,
        mode: false as AutocompleteRef["visible"],
        query: "",
        resolved: false,
        scope: undefined,
      } satisfies AutocompleteResults,
    },
  )

  const visibleFiles = createMemo(() => {
    const value = files.loading ? files.latest : files()
    const scope = activeReferenceScope()
    const expectedQuery = fileSearchKey()?.query
    if (
      value?.mode === store.visible &&
      value.scope === scope &&
      (scope === undefined || value.query === expectedQuery)
    )
      return value
    return { options: [], entries: [], failed: false, query: "", resolved: false, scope }
  })

  const visibleFileOptions = createMemo((): AutocompleteOption[] => {
    const value = visibleFiles()
    if (store.visible !== "reference") return value.options
    const lineRange = parseFileLineRange(search()).lineRange
    const width = props.anchor().width - 4
    return value.entries.map((item): AutocompleteOption => {
      const filePart = createFilePart(item.entry, item.serverPath, lineRange, item.displayPath)
      return {
        display: Locale.truncateMiddle(filePart.filename, width),
        value: filePart.filename,
        isDirectory: item.entry.type === "directory",
        path: item.displayPath,
        onSelect: () => {
          insertPart(filePart.filename, filePart.part)
        },
      }
    })
  })

  const agents = createMemo(() => {
    return (data.location.agent.list() ?? [])
      .filter((agent) => !agent.hidden && agent.mode !== "primary")
      .map(
        (agent): AutocompleteOption => ({
          display: "@" + agent.id,
          kind: "agent",
          onSelect: () => {
            insertPart(agent.id, {
              type: "agent",
              value: {
                name: agent.id,
                mention: { start: 0, end: 0, text: "" },
              },
            })
          },
        }),
      )
  })

  const skillOptions = createMemo(() =>
    (data.location.skill.list(location.current) ?? []).map(
      (skill): AutocompleteOption => ({
        display: "@" + skill.id,
        description: skill.description,
        kind: "skill",
        onSelect: () => {
          insertPart(skill.id, {
            type: "skill",
            value: { id: Skill.ID.make(skill.id), mention: { start: 0, end: 0, text: "" } },
          })
        },
      }),
    ),
  )

  const referenceAliases = createMemo(() =>
    references()
      .filter((reference) => !reference.hidden)
      .map(
        (reference): AutocompleteOption => ({
          display: "@" + reference.name,
          kind: "reference",
          isDirectory: true,
          description: ` ${reference.source.type === "git" ? reference.source.repository : reference.source.path}`,
          onSelect: () => {
            insertPart(reference.name, {
              type: "file",
              path: reference.name,
              value: {
                uri: serverFileURL(reference.path).href,
                name: reference.name,
                mention: { start: 0, end: 0, text: "" },
              },
            })
          },
        }),
      ),
  )

  // Variants are listed once the query has a "#", so they don't crowd out other models.
  const models = createMemo(() => {
    if (!modelMentions() || store.visible !== "reference" || !search()) return []
    return (data.location.model.list(location.ref) ?? [])
      .filter((model) => model.status !== "deprecated")
      .flatMap((model) => {
        const reference = `${model.providerID}/${model.id}`
        const references = search().includes("#")
          ? model.variants.map((variant) => `${reference}#${variant.id}`)
          : [reference]
        return references.map(
          (value): AutocompleteOption => ({
            display: "@" + value,
            aliases: [model.name],
            description: model.name,
            kind: "model",
            onSelect: () => insertModel(value),
          }),
        )
      })
  })

  // A model is mentioned as plain text, as on desktop, so it needs no attachment to survive queueing, undo and history.
  function insertModel(reference: string) {
    const input = props.input()
    const cursor = input.cursorOffset
    const space = input.getTextRange(cursor, cursor + 1) === " " ? "" : " "
    deleteCells(input, store.index, cursor)
    input.insertText(`@${reference}${space}`)
  }

  function insertSlash(name: string) {
    const newText = `/${name} `
    const cursor = props.input().logicalCursor
    props.input().deleteRange(0, 0, cursor.row, cursor.col)
    props.input().insertText(newText)
    props.input().cursorOffset = measureEditText(newText, { widthMethod: renderer.widthMethod })
  }

  const commands = createMemo((): AutocompleteOption[] => {
    const results: AutocompleteOption[] = keymapCommands().flatMap((command) => {
      const slash = command.slash
      if (!slash) return []
      return [
        {
          display: `/${slash.name}`,
          aliases: slash.aliases,
          description: command.description ?? command.title,
          onSelect: slash.arguments ? () => insertSlash(slash.name) : command.run,
        },
      ]
    })
    const commandNames = new Set<string>()

    for (const serverCommand of data.location.command.list(location.current) ?? []) {
      commandNames.add(serverCommand.name)
      results.push({
        display: "/" + serverCommand.name,
        description: serverCommand.description,
        queueable: true,
        onSelect: () => insertSlash(serverCommand.name),
      })
    }

    results.sort((a, b) => a.display.localeCompare(b.display))

    // Pad for aliases too, since a row shows the alias the search matched.
    const max = firstBy(
      results.flatMap((x) => [x.display, ...(x.aliases ?? []).map((alias) => `/${alias}`)]),
      [(x) => x.length, "desc"],
    )?.length
    if (!max) return results
    return results.map((item) => ({
      ...item,
      display: item.display.padEnd(max + 2),
    }))
  })

  const supplementalDirectoryOptions = createMemo((): AutocompleteOption[] => {
    const results = visibleFiles()
    if (store.visible !== "directory" || !results.resolved) return []
    const width = props.anchor().width - 4
    return (props.directoryOptions?.(results.query) ?? []).map((item) => {
      const value = item.value
      return {
        ...item,
        display: Locale.truncateMiddle(item.display, width),
        onSelect: item.onSelect ?? (value ? () => insertDirectory(value) : undefined),
      }
    })
  })

  const options = createMemo(() => {
    const fileSearch = visibleFiles()
    const fileSearchOptions = visibleFileOptions()
    const referenceMatchValue = referenceMatch()
    const agentsValue = agents()
    const referenceAliasesValue = referenceAliases()
    const commandsValue = commands()
    const searchValue = search()

    if (store.visible === "directory") {
      const supplemental = supplementalDirectoryOptions()
      const paths = new Set(supplemental.map((item) => item.absolute))
      return [...supplemental, ...fileSearch.options.filter((item) => !paths.has(item.absolute))]
    }

    if (store.visible === "reference" && referenceMatchValue) {
      if (referenceMatchValue.nested) return fileSearchOptions
      return referenceAliasesValue.filter((item) => item.display === `@${referenceMatchValue.reference.name}`)
    }

    // Files come from fff already fuzzy ranked and filtered
    // it shouldn't be additionally sorted by fuzzysort as it will loose the results
    const fileOptions: AutocompleteOption[] = store.visible === "reference" ? fileSearchOptions : []
    const nonFileOptions: AutocompleteOption[] =
      store.visible === "reference"
        ? [...skillOptions(), ...referenceAliasesValue, ...agentsValue]
        : store.index === 0
          ? [...commandsValue]
          : []

    if (!searchValue) {
      return [...nonFileOptions, ...fileOptions]
    }

    const fuzziedNonFiles = fuzzysort
      .go(stripFileLineRange(searchValue), nonFileOptions, {
        keys: [
          (obj) => stripFileLineRange((obj.value ?? obj.display).trimEnd()),
          // Match description for slash commands only; for "@" it surfaced unrelated items.
          ...(store.visible === "command" ? ["description" as const] : []),
          (obj) => obj.aliases?.join(" ") ?? "",
        ],
        threshold: store.visible === "reference" ? 0.5 : 0,
        limit: 10,
        scoreFn: (objResults) => {
          const displayResult = objResults[0]
          let score = objResults.score
          const prefix = store.visible === "reference" ? "@" : store.visible === "command" ? "/" : ""
          if (
            (displayResult && displayResult.target.startsWith(prefix + searchValue)) ||
            matchedAlias(objResults.obj, searchValue)
          ) {
            score *= 2
          }
          const frecencyScore = objResults.obj.path ? frecency.getFrecency(objResults.obj.path) : 0
          return score * (1 + frecencyScore)
        },
      })
      .map((arr) => {
        const alias = matchedAlias(arr.obj, searchValue)
        return alias ? { ...arr.obj, display: `/${alias}`.padEnd(arr.obj.display.length) } : arr.obj
      })

    const modelOptions = fuzzysort
      .go(searchValue, models(), {
        keys: ["display", (obj) => obj.aliases?.join(" ") ?? ""],
        threshold: 0.5,
        limit: 10,
      })
      .map((result) => result.obj)
    // Naming a provider asks for its models. Otherwise they come last, in a few rows files can't take.
    const provider = searchValue.includes("/") ? searchValue.split("/")[0] : undefined
    if (provider && modelOptions.some((option) => option.display.startsWith(`@${provider}/`)))
      return [...modelOptions, ...fuzziedNonFiles, ...fileOptions].slice(0, 10)
    const trailing = modelOptions.slice(0, 3)
    return [...[...fuzziedNonFiles, ...fileOptions].slice(0, 10 - trailing.length), ...trailing]
  })

  createEffect(() => {
    filter()
    setStore("selected", 0)
    setConfirming(undefined)
  })

  function move(direction: -1 | 1) {
    if (!store.visible) return
    if (!options().length) return
    moveTo(moveSelection(store.selected, { count: options().length, delta: direction, policy: "wrap" }))
  }

  function moveTo(next: number) {
    if (next !== store.selected) setConfirming(undefined)
    setStore("selected", next)
    if (!scroll) return
    const offset = revealSelectionOffset(scroll.scrollTop, {
      count: options().length,
      limit: Math.min(height(), options().length),
      selected: next,
    })
    if (offset === scroll.scrollTop) return
    scroll.scrollBy(offset - scroll.scrollTop)
  }

  function syncSelectionWindow() {
    if (!scroll) return
    const selected = reconcileSelectionWindow(store.selected, {
      count: options().length,
      limit: Math.min(height(), options().length),
      offset: scroll.scrollTop,
    })
    if (selected === store.selected) return
    setConfirming(undefined)
    setStore("selected", selected)
  }

  function select() {
    const selected = options()[store.selected]
    if (!selected) return
    if (store.visible !== "directory") {
      hide(true)
      selected.onSelect?.()
      return
    }
    selected.onSelect?.()
    setDismissedValue(props.input().plainText)
    hide(true)
  }

  function triggerDestructive() {
    const action = options()[store.selected]?.destructive
    if (!action) return false
    if (confirming() !== action.id) {
      setConfirming(action.id)
      return
    }
    action.run()
    setStore("selected", Math.max(0, Math.min(store.selected, options().length - 2)))
    setConfirming(undefined)
  }

  function expandDirectory() {
    const selected = options()[store.selected]
    if (!selected) return

    const input = props.input()
    const currentCursorOffset = input.cursorOffset

    const displayText = (selected.value ?? selected.display).trimEnd()
    const selectedPath = displayText.startsWith("@") ? displayText.slice(1) : displayText

    if (store.visible === "directory") {
      insertDirectory(selectedPath.endsWith(path.sep) ? selectedPath : selectedPath + path.sep)
      setStore("selected", 0)
      return
    }

    deleteCells(input, store.index, currentCursorOffset)
    const nextPath = selectedPath.endsWith("/")
      ? selectedPath
      : selectedPath.endsWith("\\")
        ? `${selectedPath.slice(0, -1)}/`
        : `${selectedPath}/`
    input.insertText("@" + nextPath)

    setStore("selected", 0)
  }

  Keymap.createLayer(() => ({
    mode: "autocomplete",
    target: props.input,
    enabled: () => Boolean(store.visible),
    bindings: ["prompt.queue"],
    commands: [
      {
        id: "prompt.autocomplete.prev",
        title: "Previous autocomplete item",
        group: "Autocomplete",
        run() {
          move(-1)
        },
      },
      {
        id: "prompt.autocomplete.next",
        title: "Next autocomplete item",
        group: "Autocomplete",
        run() {
          move(1)
        },
      },
      {
        id: "prompt.autocomplete.hide",
        title: "Hide autocomplete",
        group: "Autocomplete",
        run() {
          hide()
        },
      },
      {
        id: "prompt.clear",
        title: "Dismiss autocomplete",
        group: "Autocomplete",
        run() {
          hide(true)
        },
      },
      {
        id: "prompt.autocomplete.select",
        title: "Select autocomplete item",
        group: "Autocomplete",
        run() {
          select()
        },
      },
      {
        id: "prompt.autocomplete.complete",
        title: "Complete autocomplete item",
        group: "Autocomplete",
        run() {
          const selected = options()[store.selected]
          if (selected?.isDirectory) {
            expandDirectory()
            return
          }

          select()
        },
      },
      {
        id: "prompt.autocomplete.destructive",
        title: "Confirm autocomplete action",
        group: "Autocomplete",
        bind: "ctrl+d",
        run: triggerDestructive,
      },
    ],
  }))

  function show(mode: Exclude<AutocompleteRef["visible"], false>, index = props.input().cursorOffset) {
    setStore({
      visible: mode,
      index,
    })
  }

  function hide(removeToken = false) {
    if (removeToken && store.visible === "command") {
      const input = props.input()
      deleteCells(input, store.index, input.cursorOffset)
      // Sync the prompt store immediately since onContentChange is async
      props.setPrompt((draft) => {
        draft.text = input.plainText
      })
    }
    setConfirming(undefined)
    setStore("visible", false)
  }

  onMount(() => {
    const unsubscribeMention = editor.onMention((mention) => {
      insertFileMention(mention)
    })

    onCleanup(() => {
      unsubscribeMention()
    })

    props.ref({
      get visible() {
        return store.visible
      },
      completeQueueableCommand() {
        if (store.visible !== "command" || !options()[store.selected]?.queueable) return false
        select()
        return true
      },
      onInput(value) {
        if (dismissedValue() === value) return
        setDismissedValue(undefined)
        const input = props.input()
        const offset = input.cursorOffset
        const beforeCursor = input.getTextRange(0, offset)
        const argument = slashArgumentAutocomplete(
          beforeCursor,
          renderer.widthMethod,
          keymapCommands(),
          props.argumentAutocomplete,
        )
        if (argument?.type === "directory") {
          show("directory", argument.index)
          return
        }

        if (store.visible) {
          if (
            // Typed text before the trigger
            props.input().cursorOffset <= store.index ||
            // There is a space between the trigger and the cursor
            props.input().getTextRange(store.index, props.input().cursorOffset).match(/\s/)
          ) {
            hide()
          }
          return
        }

        // Check if autocomplete should reopen (e.g., after backspace deleted a space)
        if (offset === 0) return

        const slash = slashTriggerIndex(beforeCursor, renderer.widthMethod)
        if (slash === 0) {
          show("command")
          setStore("index", slash)
          return
        }

        // Check for "@" trigger - find the nearest "@" before cursor with no whitespace between
        const idx = mentionTriggerIndex(beforeCursor, renderer.widthMethod)
        if (idx !== undefined) {
          show("reference")
          setStore("index", idx)
        }
      },
    })
  })

  const height = createMemo(() => {
    const count = options().length || 1
    if (!store.visible) return Math.min(10, count)
    positionTick()
    return Math.min(10, count, Math.max(1, props.anchor().y))
  })

  let scroll: ScrollBoxRenderable | undefined
  onCleanup(() => scroll?.verticalScrollBar.off("change", syncSelectionWindow))
  const scrollAcceleration = createMemo(() => getScrollAcceleration(config))
  const emptyMessage = createMemo(() => {
    const fileSearch = visibleFiles()
    if (store.visible === "command") return "No matching commands"
    if (store.visible === "directory") {
      if (files.loading) return "Searching…"
      if (fileSearch.failed) return "Could not search directories. Keep typing to try again."
      return "No matching directories"
    }
    if (files.loading) return "Searching…"
    if (fileSearch.failed) return "Could not search files. Keep typing to try again."
    if (modelMentions()) return "No matching files, agents, references, or models"
    return "No matching files, agents, or references"
  })
  const emptyError = createMemo(() => store.visible === "reference" && !files.loading && visibleFiles().failed)
  // The scrollbox paints this under the classic design; new designs paint it per row.
  const rowBackground = () => (newDesigns() ? theme.background.raised.high : undefined)
  const labels = {
    skill: "skill",
    agent: "agent",
    reference: "reference",
    model: "model",
  }

  return (
    <box
      visible={store.visible !== false}
      position="absolute"
      top={position().y - height()}
      left={position().x}
      width={position().width}
      zIndex={100}
      {...SplitBorder}
      // Under new designs each row draws its own left rail so the selected row can show the selection bar.
      border={newDesigns() ? ["right"] : SplitBorder.border}
      borderColor={theme.border.base}
    >
      <scrollbox
        ref={(r: ScrollBoxRenderable) => {
          scroll?.verticalScrollBar.off("change", syncSelectionWindow)
          scroll = r
          scroll.verticalScrollBar.on("change", syncSelectionWindow)
        }}
        // Under new designs rows paint the background themselves so the rail cell stays transparent like the border.
        backgroundColor={newDesigns() ? undefined : theme.background.raised.high}
        height={height()}
        scrollbarOptions={{ visible: false }}
        scrollAcceleration={scrollAcceleration()}
      >
        <Index
          each={store.visible ? options() : []}
          fallback={
            <AutocompleteRail enabled={newDesigns()}>
              <box
                paddingLeft={1}
                paddingRight={1}
                flexGrow={newDesigns() ? 1 : undefined}
                backgroundColor={rowBackground()}
              >
                {/* Under new designs the 1-row popup keeps the message on one line, so it never scrolls past the rail. */}
                <text
                  fg={emptyError() ? theme.text.feedback.error.base : theme.text.muted}
                  wrapMode={newDesigns() ? "none" : undefined}
                >
                  {newDesigns() ? Locale.truncate(emptyMessage(), Math.max(1, position().width - 4)) : emptyMessage()}
                </text>
              </box>
            </AutocompleteRail>
          }
        >
          {(option, index) => {
            const destructive = () => option().destructive
            const label = () => {
              const kind = option().kind
              return kind ? labels[kind] : undefined
            }
            const contentWidth = () => {
              const text = label()
              return Math.max(1, position().width - 4 - (text ? stringWidth(text) + 2 : 0))
            }
            const confirmingAction = () => {
              const action = destructive()
              return action !== undefined && action.id === confirming()
            }
            return (
              <AutocompleteRail
                enabled={newDesigns()}
                color={
                  confirmingAction()
                    ? theme.text.feedback.error.base
                    : index === store.selected
                      ? theme.text.formfield.focused
                      : undefined
                }
              >
                <box
                  paddingLeft={1}
                  paddingRight={1}
                  flexGrow={newDesigns() ? 1 : undefined}
                  backgroundColor={
                    confirmingAction()
                      ? theme.background.action.destructive.focused
                      : index === store.selected
                        ? theme.background.action.primary.focused
                        : rowBackground()
                  }
                  flexDirection="row"
                  onMouseMove={() => moveTo(index)}
                  onMouseDown={() => moveTo(index)}
                  onMouseUp={() => select()}
                >
                  <text
                    fg={
                      confirmingAction()
                        ? theme.text.action.destructive.focused
                        : index === store.selected
                          ? theme.text.action.primary.focused
                          : theme.text.base
                    }
                    flexShrink={0}
                    wrapMode="none"
                  >
                    {Locale.truncateMiddle(
                      confirmingAction() ? (destructive()?.confirm ?? "") : option().display,
                      contentWidth(),
                    )}
                  </text>
                  <Show when={!confirmingAction() && option().description}>
                    <text
                      fg={index === store.selected ? theme.text.action.primary.focused : theme.text.muted}
                      wrapMode="none"
                      flexShrink={1}
                      minWidth={0}
                    >
                      {" " + option().description?.replace(/\s+/g, " ").trim()}
                    </text>
                  </Show>
                  <Show when={!confirmingAction() && label()}>
                    <box flexGrow={1} minWidth={2} />
                    <text
                      flexShrink={0}
                      fg={index === store.selected ? theme.text.action.primary.focused : theme.text.muted}
                    >
                      {label()}
                    </text>
                  </Show>
                </box>
              </AutocompleteRail>
            )
          }}
        </Index>
      </scrollbox>
    </box>
  )
}

// Under new designs the popup's left border is drawn per row, so the selected row's segment
// becomes the selection bar, matching dialog rows. `color` overrides the border color.
function AutocompleteRail(props: { enabled: boolean; color?: RGBA; children: JSX.Element }) {
  const theme = useTheme()
  return (
    <Show when={props.enabled} fallback={props.children}>
      <box flexDirection="row">
        <text width={1} flexShrink={0} fg={props.color ?? theme.border.base}>
          ┃
        </text>
        {props.children}
      </box>
    </Show>
  )
}

// Slash commands list one row per command. When the search names an alias rather than the command,
// the row shows that alias so typing /quit lists /quit, not /exit.
function matchedAlias(option: AutocompleteOption, search: string) {
  if (!option.aliases || option.display.startsWith(`/${search}`)) return
  return option.aliases.find((alias) => alias === search) ?? option.aliases.find((alias) => alias.startsWith(search))
}
