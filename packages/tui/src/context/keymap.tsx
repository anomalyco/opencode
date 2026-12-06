import type { KeymapActive, KeymapCommand, KeymapLayer, KeymapPending } from "@opencode/plugin/tui/context"
import { InputRenderable, TextareaRenderable, type KeyEvent, type Renderable } from "@opentui/core"
import { stringifyKeyStroke, type Binding, type CommandContext } from "@opentui/keymap"
import {
  createTextareaBindings,
  registerBackspacePopsPendingSequence,
  registerBaseLayoutFallback,
  registerCommaBindings,
  registerEditBufferCommands,
  registerEscapeClearsPendingSequence,
  registerTextareaMappingSuspension,
  registerTimedLeader,
} from "@opentui/keymap/addons/opentui"
import { createBindingLookup, formatCommandBindings, formatKeySequence } from "@opentui/keymap/extras"
import { createDefaultOpenTuiKeymap } from "@opentui/keymap/opentui"
import { KeymapProvider, useBindings, useKeymapSelector } from "@opentui/keymap/solid"
import { useRenderer } from "@opentui/solid"
import {
  createComputed,
  createContext,
  createMemo,
  createSignal,
  onCleanup,
  useContext,
  type Accessor,
  type ParentProps,
} from "solid-js"
import { useConfig } from "../config"
import { TuiKeybind } from "../config/keybind"
import { resolveInteractivity, useInteractivity } from "./interactivity"

declare module "@opentui/keymap" {
  interface Command {
    opencode?: KeymapCommand
    slash?: {
      name: string
      aliases?: string[]
      arguments?: true
    }
  }
}

const MODE = { key: "opencode.mode", base: "base" } as const

type OpenTuiKeymap = Parameters<typeof KeymapProvider>[0]["keymap"]
type Mode = ReturnType<typeof createMode>
type KeymapConfig = {
  readonly keybinds: {
    get(command: string): readonly Binding<Renderable, KeyEvent>[]
  }
  readonly leader?: { readonly timeout: number }
  readonly leader_timeout?: number
}

export const COMMAND_PALETTE_COMMAND = "command.palette.show"

const Context = createContext<{
  readonly keymap: OpenTuiKeymap
  readonly config: KeymapConfig
  readonly mode: Mode
  readonly dispatch: (id: string, input?: string) => void
  readonly input: (id: string) => string | undefined
}>()

function Provider(props: ParentProps<{ config?: KeymapConfig }>) {
  const renderer = useRenderer()
  const config: KeymapConfig = props.config ?? useConfig().data
  const keymap = createDefaultOpenTuiKeymap(renderer)
  const mode = createMode(keymap)
  let invocation: { readonly id: string; readonly input?: string } | undefined
  const dispatch = (id: string, input?: string) => {
    const previous = invocation
    invocation = { id, input }
    try {
      keymap.dispatchCommand(id)
    } finally {
      invocation = previous
    }
  }
  const dispose = [
    registerCommaBindings(keymap),
    keymap.appendBindingExpander((context) => {
      const key = Object.entries({ enter: "return", esc: "escape", pgdown: "pagedown", pgup: "pageup" }).reduce(
        (result, [alias, value]) =>
          result.replace(new RegExp(`(^|[+,\\s>])${alias}(?=$|[+,\\s<])`, "gi"), `$1${value}`),
        context.input,
      )
      if (key === context.input) return
      return [{ key, displays: context.displays }]
    }),
    registerBaseLayoutFallback(keymap),
    registerEscapeClearsPendingSequence(keymap),
    registerBackspacePopsPendingSequence(keymap),
    registerEditBufferCommands(keymap, renderer),
    registerTextareaMappingSuspension(keymap, renderer),
  ]
  const leader = config.keybinds.get("leader")?.[0]?.key
  if (leader) {
    dispose.push(
      registerTimedLeader(keymap, {
        trigger: leader,
        name: "leader",
        timeoutMs: config.leader?.timeout ?? ("leader_timeout" in config ? config.leader_timeout : undefined) ?? 2000,
      }),
      // A leader sequence with no reachable command must not type its last key into the focused input.
      keymap.intercept("key:after", (context) => {
        if (context.reason === "sequence-miss" && context.sequence[0]?.tokenName === "leader") context.consume()
      }),
    )
  }
  onCleanup(() => {
    dispose.reverse().forEach((item) => item())
    mode.dispose()
  })
  return (
    <KeymapProvider keymap={keymap}>
      <Context.Provider
        value={{
          keymap,
          config,
          mode,
          dispatch,
          input: (id) => (invocation?.id === id ? invocation.input : undefined),
        }}
      >
        <TextareaBindings />
        <TextareaPageCommands />
        {props.children}
      </Context.Provider>
    </KeymapProvider>
  )
}

function TextareaBindings() {
  const renderer = useRenderer()
  const config = useValue().config
  useBindings(() => ({
    enabled: () => {
      const editor = renderer.currentFocusedEditor
      return editor instanceof TextareaRenderable && !(editor instanceof InputRenderable)
    },
    bindings: createTextareaBindings(
      [
        "input.move.left",
        "input.move.right",
        "input.move.up",
        "input.move.down",
        "input.select.left",
        "input.select.right",
        "input.select.up",
        "input.select.down",
        "input.line.home",
        "input.line.end",
        "input.select.line.home",
        "input.select.line.end",
        "input.visual.line.home",
        "input.visual.line.end",
        "input.select.visual.line.home",
        "input.select.visual.line.end",
        "input.buffer.home",
        "input.buffer.end",
        "input.select.buffer.home",
        "input.select.buffer.end",
        "input.delete.line",
        "input.delete.to.line.end",
        "input.delete.to.line.start",
        "input.backspace",
        "input.delete",
        "input.newline",
        "input.undo",
        "input.redo",
        "input.word.forward",
        "input.word.backward",
        "input.select.word.forward",
        "input.select.word.backward",
        "input.delete.word.forward",
        "input.delete.word.backward",
        "input.select.all",
        "input.submit",
      ].flatMap((command) => config.keybinds.get(command)),
    ),
  }))
  return null
}

// Keybinds the input navigation layer claims. A keybind the user configured for another command wins
// over these defaults: the claimed key follows the user's assignment while the input keeps its other keys.
const INPUT_NAVIGATION_IDS = new Set([
  "input.page.up",
  "input.page.down",
  "input.home",
  "input.end",
  "input.line.home",
  "input.line.end",
  "input.buffer.home",
  "input.buffer.end",
])

const DEFAULT_KEYBINDS = createBindingLookup(TuiKeybind.toBindingConfig(TuiKeybind.parse({})))

const keybindKeys = (bindings: readonly Binding<Renderable, KeyEvent>[]) =>
  bindings.flatMap((binding) => {
    const key = binding.key
    return typeof key === "string" ? key.split(",").map((part) => part.trim()).filter(Boolean) : [stringifyKeyStroke(key)]
  })

const sameKeys = (left: readonly string[], right: readonly string[]) =>
  left.length === right.length && [...left].sort().join("\u0000") === [...right].sort().join("\u0000")

function TextareaPageCommands() {
  const renderer = useRenderer()
  const config = useValue().config
  const focusedEditor = () => {
    const editor = renderer.currentFocusedEditor
    return editor instanceof TextareaRenderable && !(editor instanceof InputRenderable) ? editor : undefined
  }
  const page = (direction: number) => {
    const editor = focusedEditor()
    if (!editor) return false
    const rows = Math.max(1, Math.floor(editor.height))
    for (let i = 0; i < rows; i++) {
      if (direction < 0) editor.moveCursorUp()
      else editor.moveCursorDown()
    }
  }
  // The first press moves within the line; a press while already at the line boundary moves to the buffer edge,
  // instead of the buffer cycling to the neighboring line that gotoLineHome/gotoLineEnd do on their own.
  // The boundary check compares the logical cursor with the line end in display cells: cursorOffset counts cells
  // while plainText indexes UTF-16 units, so indexing the text with the offset breaks on wide characters.
  const home = () => {
    const editor = focusedEditor()
    if (!editor) return false
    if (editor.logicalCursor.col === 0) editor.gotoBufferHome()
    else editor.gotoLineHome()
  }
  const end = () => {
    const editor = focusedEditor()
    if (!editor) return false
    const eol = editor.editBuffer.getEOL()
    if (editor.logicalCursor.col === eol.col && editor.logicalCursor.row === eol.row) editor.gotoBufferEnd()
    else editor.gotoLineEnd()
  }
  createLayer(() => {
    // Explicit keybinds are the ones whose effective keys differ from the shipped defaults. Their keys
    // are claimed for the user's assignment, so an untouched input command skips its own default key
    // while another command claims it, and a command the user rebound keeps all of its keys.
    const explicit = new Set<string>()
    for (const id of Object.keys(TuiKeybind.Definitions)) {
      if (INPUT_NAVIGATION_IDS.has(id)) continue
      const effective = keybindKeys(config.keybinds.get(id))
      if (!effective.length) continue
      if (!sameKeys(effective, keybindKeys(DEFAULT_KEYBINDS.get(id)))) {
        for (const key of effective) explicit.add(key)
      }
    }
    const claimable = (id: string) => {
      const defaults = keybindKeys(DEFAULT_KEYBINDS.get(id))
      if (!sameKeys(keybindKeys(config.keybinds.get(id)), defaults)) return true
      return !defaults.some((key) => explicit.has(key))
    }
    return {
      // Global: while the textarea is focused the mode is composer, so a base-mode layer would never match.
      // Priority 1 beats the session layers, which bind the same navigation keys at priority 0.
      mode: "global",
      priority: 1,
      enabled: () => focusedEditor() !== undefined,
      commands: [
        {
          id: "input.page.up",
          title: "Page up",
          description: "Move up one page in input",
          run: () => page(-1),
          bind: claimable("input.page.up") ? undefined : false,
        },
        {
          id: "input.page.down",
          title: "Page down",
          description: "Move down one page in input",
          run: () => page(1),
          bind: claimable("input.page.down") ? undefined : false,
        },
        {
          id: "input.home",
          title: "Home",
          description: "Move to start of line, then start of buffer in input",
          run: home,
          bind: claimable("input.home") ? undefined : false,
        },
        {
          id: "input.end",
          title: "End",
          description: "Move to end of line, then end of buffer in input",
          run: end,
          bind: claimable("input.end") ? undefined : false,
        },
      ],
      // The base TextareaBindings layer also binds these, but at priority 0 the session layers win, so input
      // navigation is registered here alongside the page commands. The same explicit-wins rule applies:
      // a key the user assigned elsewhere is left to their assignment.
      bindings: ["input.line.home", "input.line.end", "input.buffer.home", "input.buffer.end"].filter(claimable),
    }
  })
  return null
}

export type { KeymapCommand, KeymapLayer } from "@opencode/plugin/tui/context"

export interface Keymap {
  /** Dispatches a reachable command by ID. */
  dispatch(id: string, input?: string): void
  /** Controls mutually exclusive OpenCode input modes. */
  readonly mode: {
    /** Returns the active mode. */
    current(): string
    /** Pushes a mode until the returned cleanup is called. The mode only claims input while `active` is true. */
    push(mode: string, active?: Accessor<boolean>): () => void
  }
  /** Registers a low-level keymap interceptor. */
  intercept: OpenTuiKeymap["intercept"]
  /** Returns whether an event matches the configured leader key. */
  isLeader(event: KeyEvent): boolean
}

function use(): Keymap {
  const value = useValue()
  const enabled = useInteractivity()
  const leader = value.config.keybinds.get("leader")?.[0]?.key
  const isLeader = leader ? value.keymap.createKeyMatcher(leader) : () => false
  return {
    dispatch(id, input) {
      value.dispatch(id, input)
    },
    mode: {
      current: value.mode.current,
      push: (mode, active) => {
        const interactive = resolveInteractivity(enabled)
        return value.mode.push(mode, active ? () => interactive() && active() : interactive)
      },
    },
    intercept: value.keymap.intercept.bind(value.keymap),
    isLeader,
  }
}

function createLayer(input: () => KeymapLayer) {
  const value = useValue()
  const enabled = useInteractivity()
  // The keymap rebuilds a re-registered layer when a command's `opencode` object is new,
  // so each command keeps one object while its data is unchanged.
  const stable = new Map<string, KeymapCommand & { readonly id: string }>()
  useBindings(() => {
    const layer = input()
    const { commands, bindings, mode, ...options } = layer
    const grouped = groupCommands(commands)
    return {
      ...options,
      enabled: enabled() ? options.enabled : false,
      ...(mode === "global" ? {} : { mode: mode ?? MODE.base }),
      commands: grouped.named.map((command) => {
        const previous = stable.get(command.id)
        if (previous && sameData(previous, command))
          Object.assign(
            previous,
            Object.fromEntries(Object.entries(command).filter(([, value]) => typeof value === "function")),
          )
        else stable.set(command.id, command)
        const kept = stable.get(command.id)!
        const { id, description, group, palette, bind, run, ...definition } = kept
        return {
          ...definition,
          name: id,
          opencode: kept,
          run: (context: CommandContext<Renderable, KeyEvent>) => run(value.input(id), context.event),
          ...(description === undefined ? {} : { desc: description }),
          ...(group === undefined ? {} : { category: group }),
          ...(palette === undefined ? {} : { namespace: "palette" }),
        }
      }),
      bindings: [
        ...grouped.inline.map((command) => ({
          key: command.bind,
          cmd: () => {
            if (command.enabled === false) return false
            if (typeof command.enabled === "function" && !command.enabled()) return false
            return command.run()
          },
          ...(command.title === undefined && command.description === undefined
            ? {}
            : { desc: command.title ?? command.description }),
          ...(command.group === undefined ? {} : { group: command.group }),
        })),
        ...grouped.named.flatMap((command) => {
          if (command.bind === false) return []
          const configured = value.config.keybinds.get(command.id)
          if (configured.length) return configured
          if (typeof command.bind !== "string") return []
          return [{ key: command.bind, cmd: command.id }]
        }),
        ...(bindings ?? []).flatMap((id) => value.config.keybinds.get(id)),
      ],
    }
  })
}

// Compares data fields only; functions are new closures on every run and take the latest by assignment.
function sameData(previous: KeymapCommand, next: KeymapCommand) {
  const keys = Object.keys(next) as (keyof KeymapCommand)[]
  return (
    keys.length === Object.keys(previous).length &&
    keys.every((key) =>
      typeof next[key] === "function"
        ? typeof previous[key] === "function"
        : Object.hasOwn(previous, key) && sameValue(previous[key], next[key]),
    )
  )
}

// Layers write `slash` inline, so its objects and arrays compare by their fields.
function sameValue(previous: unknown, next: unknown): boolean {
  if (Object.is(previous, next)) return true
  if (typeof previous !== "object" || typeof next !== "object" || previous === null || next === null) return false
  if (Array.isArray(previous) !== Array.isArray(next)) return false
  const before = previous as Record<string, unknown>
  const after = next as Record<string, unknown>
  const keys = Object.keys(after)
  return (
    keys.length === Object.keys(before).length &&
    keys.every((key) => Object.hasOwn(before, key) && sameValue(before[key], after[key]))
  )
}

function groupCommands(commands: readonly KeymapCommand[] = []) {
  return commands.reduce(
    (result, command) => {
      if (command.id !== undefined) {
        if (!command.id) throw new Error("Keymap command IDs cannot be empty")
        if (typeof command.bind === "string" && !command.bind)
          throw new Error("Keymap command bindings cannot be empty")
        result.named.push({ ...command, id: command.id })
        return result
      }
      if (command.palette) throw new Error("Palette commands require an ID")
      if (command.slash) throw new Error("Slash commands require an ID")
      if (typeof command.bind !== "string") throw new Error("Inline keymap commands require bind")
      if (!command.bind) throw new Error("Keymap command bindings cannot be empty")
      result.inline.push({ ...command, id: undefined, bind: command.bind })
      return result
    },
    {
      named: [] as Array<KeymapCommand & { readonly id: string }>,
      inline: [] as Array<KeymapCommand & { readonly id?: undefined; readonly bind: string }>,
    },
  )
}

function useShortcuts() {
  const value = useValue()
  const shortcuts = useKeymapSelector((keymap) => {
    const commands = keymap.getCommands({ visibility: "registered" }).map((command) => command.name)
    const bindings = keymap.getCommandBindings({ visibility: "registered", commands })
    return new Map(
      commands.map((id) => {
        const current = bindings.get(id) ?? []
        return [
          id,
          {
            first: formatKeySequence(current[0]?.sequence, formatOptions(value.config)),
            all: formatCommandBindings(current, formatOptions(value.config)),
            list: current
              .map((binding) => formatKeySequence(binding.sequence, formatOptions(value.config)))
              .filter((shortcut): shortcut is string => shortcut !== undefined),
          },
        ]
      }),
    )
  })
  return {
    get(id: string) {
      return shortcuts().get(id)?.first
    },
    all(id: string) {
      return shortcuts().get(id)?.all
    },
    list(id: string) {
      return shortcuts().get(id)?.list ?? []
    },
  }
}

function useShortcut(id: string) {
  const shortcuts = useShortcuts()
  return () => shortcuts.get(id)
}

function useLeaderActive() {
  const pending = usePendingSequence()
  return () => pending()[0]?.tokenName === "leader"
}

function useCommands(): Accessor<readonly KeymapCommand[]> {
  const value = useValue()
  return useKeymapSelector((keymap) =>
    keymap
      .getCommandEntries({
        visibility: "reachable",
      })
      .map((entry) => {
        const command = entry.command.opencode ?? {
          id: entry.command.name,
          title: typeof entry.command.title === "string" ? entry.command.title : undefined,
          description: typeof entry.command.desc === "string" ? entry.command.desc : undefined,
          group: typeof entry.command.category === "string" ? entry.command.category : undefined,
          enabled:
            typeof entry.command.enabled === "boolean" || typeof entry.command.enabled === "function"
              ? (entry.command.enabled as boolean | (() => boolean))
              : undefined,
          palette: entry.command.namespace === "palette" ? true : undefined,
          slash: entry.command.slash,
          suggested:
            typeof entry.command.suggested === "boolean" || typeof entry.command.suggested === "function"
              ? (entry.command.suggested as boolean | (() => boolean))
              : undefined,
        }
        return {
          ...command,
          run: (input?: string) => {
            value.dispatch(entry.command.name, input)
          },
        }
      }),
  )
}

function usePendingSequence() {
  useValue()
  return useKeymapSelector((keymap) => keymap.getPendingSequence())
}

function useActiveKeys() {
  useValue()
  return useKeymapSelector((keymap) => keymap.getActiveKeys({ includeMetadata: true }))
}

function useState() {
  const value = useValue()
  const commands = useCommands()
  const pending = usePendingSequence()
  const active = useActiveKeys()
  return {
    commands,
    pending: (): readonly KeymapPending[] =>
      pending().map((item) => ({
        key: formatKeySequence([item], formatOptions(value.config)) ?? "",
        ...(item.tokenName ? { token: item.tokenName } : {}),
      })),
    active: (): readonly KeymapActive[] =>
      active().map((item) => ({
        key:
          formatKeySequence(
            [{ stroke: item.stroke, display: item.display, tokenName: item.tokenName }],
            formatOptions(value.config),
          ) ?? "",
        ...(typeof item.commandAttrs?.title === "string" ? { title: item.commandAttrs.title } : {}),
        ...(typeof item.bindingAttrs?.desc === "string"
          ? { description: item.bindingAttrs.desc }
          : typeof item.commandAttrs?.desc === "string"
            ? { description: item.commandAttrs.desc }
            : {}),
        ...(typeof item.commandAttrs?.category === "string"
          ? { group: item.commandAttrs.category }
          : typeof item.bindingAttrs?.group === "string"
            ? { group: item.bindingAttrs.group }
            : {}),
        continues: item.continues,
      })),
  }
}

function useValue() {
  const value = useContext(Context)
  if (!value) throw new Error("Keymap.Provider is missing")
  return value
}

export const Keymap = {
  Provider,
  use,
  createLayer,
  validateCommands: (commands?: readonly KeymapCommand[]) => void groupCommands(commands),
  useShortcuts,
  useShortcut,
  useLeaderActive,
  useCommands,
  usePendingSequence,
  useActiveKeys,
  useState,
} as const

function createMode(keymap: OpenTuiKeymap) {
  const [stack, setStack] = createSignal<
    { readonly id: symbol; readonly mode: string; readonly enabled: Accessor<boolean> }[]
  >([])
  const current = createMemo(() => stack().findLast((item) => item.enabled())?.mode ?? MODE.base)
  // Publish mode changes before another command can be dispatched in the same callback.
  createComputed(() => keymap.setData(MODE.key, current()))
  const unregister = keymap.registerLayerFields({
    mode(value, context) {
      context.require(MODE.key, value)
    },
  })
  let disposed = false

  return {
    current,
    push(mode: string, enabled: Accessor<boolean>) {
      if (disposed) return () => {}
      const id = Symbol(mode)
      // Inactive scopes retain their stack position beneath any newer modes.
      setStack((items) => [...items, { id, mode, enabled }])
      return () => {
        setStack((items) => items.filter((item) => item.id !== id))
      }
    },
    dispose() {
      if (disposed) return
      disposed = true
      setStack([])
      unregister()
      keymap.setData(MODE.key, undefined)
    },
  }
}

function formatOptions(config: KeymapConfig) {
  const leader = config.keybinds.get("leader")?.[0]?.key
  return {
    tokenDisplay: {
      leader: leader ? (typeof leader === "string" ? leader : stringifyKeyStroke(leader)) : TuiKeybind.LeaderDefault,
    },
    keyNameAliases: {
      up: "↑",
      down: "↓",
      left: "←",
      right: "→",
      pageup: "pgup",
      pagedown: "pgdn",
      delete: "del",
    },
    modifierAliases: {
      meta: "alt",
    },
  } as const
}
