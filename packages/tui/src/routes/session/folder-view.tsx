import { MouseButton, TextAttributes, type BoxRenderable, type InputRenderable, type ScrollBoxRenderable } from "@opentui/core"
import type { FileSystemEntry } from "@opencode/client"
import {
  batch,
  createEffect,
  createMemo,
  createSignal,
  For,
  Match,
  onCleanup,
  onMount,
  Show,
  Switch,
} from "solid-js"
import { useCursorStyle } from "../../config"
import { useClient } from "../../context/client"
import { Keymap } from "../../context/keymap"
import { useTheme } from "../../context/theme"
import { useToast } from "../../ui/toast"
import { useDialog } from "../../ui/dialog"
import { tint } from "../../theme/color"
import { stringWidth } from "../../util/string-width"

const FOLDER_MODE = "folder"
const MAX_PREVIEW_BYTES = 256 * 1024
const FIND_LIMIT = 100
const MAX_INDENT_DEPTH = 8

type FolderRow = {
  readonly path: string
  readonly name: string
  readonly directory: boolean
  readonly depth: number
}

type Preview =
  | { readonly path: string; readonly status: "loading" }
  | { readonly path: string; readonly status: "ready"; readonly text: string; readonly truncated: boolean }
  | { readonly path: string; readonly status: "error"; readonly message: string }

const entryName = (entry: FileSystemEntry) => {
  const slash = entry.path.lastIndexOf("/")
  return slash === -1 ? entry.path : entry.path.slice(slash + 1)
}

// Directories first, then names; the listing keeps this order as the tree is built.
const sortEntries = (entries: readonly FileSystemEntry[]) =>
  [...entries].sort((a, b) => {
    if (a.type !== b.type) return a.type === "directory" ? -1 : 1
    return entryName(a).localeCompare(entryName(b))
  })

/**
 * The split view's folder pane: a lazy project tree beside the session, with a ranked find filter
 * and a text preview. Keys arrive through the pane's own input mode while it holds focus.
 */
export function FolderView(props: {
  readonly directory: string
  readonly width: number
  readonly focused: boolean
  readonly onFocus: () => void
  readonly onFocusRequest: (focus: () => void) => void
}) {
  const client = useClient()
  const theme = useTheme()
  const dialog = useDialog()
  const toast = useToast()
  const keymap = Keymap.use()
  const cursorStyle = useCursorStyle()
  const [entries, setEntries] = createSignal<Record<string, readonly FileSystemEntry[]>>({})
  const [loading, setLoading] = createSignal<Record<string, boolean>>({})
  const [expanded, setExpanded] = createSignal<ReadonlySet<string>>(new Set())
  const [selected, setSelected] = createSignal(0)
  const [filterOpen, setFilterOpen] = createSignal(false)
  const [filterText, setFilterText] = createSignal("")
  const [findResults, setFindResults] = createSignal<readonly FileSystemEntry[]>([])
  const [preview, setPreview] = createSignal<Preview | undefined>()
  const [rootError, setRootError] = createSignal<string>()
  let input: InputRenderable | undefined
  let scroll: ScrollBoxRenderable | undefined
  let node: BoxRenderable | undefined
  let disposed = false
  let findGeneration = 0
  let previewGeneration = 0
  let findTimer: ReturnType<typeof setTimeout> | undefined
  onCleanup(() => {
    disposed = true
    if (findTimer) clearTimeout(findTimer)
  })

  // Quieter than muted text: markers are affordances, not content.
  const faint = createMemo(() => tint(theme.text.muted, theme.background.raised.base, 0.45))
  // Rails are pure texture; keep them barely above the surface.
  const rail = createMemo(() => tint(theme.text.muted, theme.background.raised.base, 0.7))

  const loadDirectory = async (path: string) => {
    if (loading()[path]) return
    setLoading((previous) => ({ ...previous, [path]: true }))
    try {
      const response = await client.api.file.list({
        location: { directory: props.directory },
        path: path === "" ? undefined : path,
      })
      if (disposed) return
      setEntries((previous) => ({ ...previous, [path]: sortEntries(response.data) }))
      if (path === "") setRootError(undefined)
    } catch (error) {
      if (disposed) return
      const message = error instanceof Error ? error.message : "Unable to load folder"
      if (path === "") setRootError(message)
      else toast.show({ variant: "error", message: `Unable to load ${path}: ${message}` })
    } finally {
      if (!disposed) setLoading((previous) => Object.fromEntries(Object.entries(previous).filter(([key]) => key !== path)))
    }
  }

  createEffect(() => {
    batch(() => {
      setEntries({})
      setExpanded(new Set<string>())
      setSelected(0)
      setPreview(undefined)
      setRootError(undefined)
      setFilterOpen(false)
      setFilterText("")
      setFindResults([])
    })
    void loadDirectory("")
  })

  const folderName = createMemo(() => {
    const cleaned = props.directory.replace(/[\\/]+$/, "")
    const index = Math.max(cleaned.lastIndexOf("/"), cleaned.lastIndexOf("\\"))
    return cleaned.slice(index + 1) || cleaned
  })

  const treeRows = createMemo(() => {
    const rows: FolderRow[] = []
    const walk = (directory: string, depth: number) => {
      for (const entry of entries()[directory] ?? []) {
        rows.push({ path: entry.path, name: entryName(entry), directory: entry.type === "directory", depth })
        if (entry.type === "directory" && expanded().has(entry.path) && depth < MAX_INDENT_DEPTH)
          walk(entry.path, depth + 1)
      }
    }
    walk("", 0)
    return rows
  })

  const filtering = () => filterOpen() && filterText().trim() !== ""
  const rows = createMemo(() =>
    filtering()
      ? findResults().map((entry) => ({
          path: entry.path,
          name: entry.path,
          directory: entry.type === "directory",
          depth: 0,
        }))
      : treeRows(),
  )

  createEffect(() => {
    const query = filterText().trim()
    if (findTimer) clearTimeout(findTimer)
    const generation = ++findGeneration
    if (!query) {
      setFindResults([])
      return
    }
    findTimer = setTimeout(() => {
      void client.api.file
        .find({ location: { directory: props.directory }, query, limit: FIND_LIMIT })
        .then((response) => {
          if (disposed || generation !== findGeneration) return
          setFindResults(response.data)
        })
        .catch((error) => {
          if (disposed || generation !== findGeneration) return
          setFindResults([])
          toast.error(error)
        })
    }, 200).unref()
  })

  createEffect(() => {
    const count = rows().length
    setSelected((index) => (count === 0 ? 0 : Math.min(index, count - 1)))
  })

  const openPreview = (path: string) => {
    setPreview({ path, status: "loading" })
    const generation = ++previewGeneration
    void client.api.file
      .read({ location: { directory: props.directory }, path })
      .then((bytes) => {
        if (disposed || generation !== previewGeneration) return
        if (bytes.subarray(0, 8000).includes(0)) {
          setPreview({ path, status: "error", message: "Binary file, no preview" })
          return
        }
        const truncated = bytes.byteLength > MAX_PREVIEW_BYTES
        const text = new TextDecoder().decode(truncated ? bytes.subarray(0, MAX_PREVIEW_BYTES) : bytes)
        setPreview({ path, status: "ready", text, truncated })
      })
      .catch((error) => {
        if (disposed || generation !== previewGeneration) return
        setPreview({
          path,
          status: "error",
          message: error instanceof Error ? error.message : "Unable to read file",
        })
      })
  }

  const toggle = (row: FolderRow) => {
    if (!row.directory) {
      openPreview(row.path)
      return
    }
    const open = expanded().has(row.path)
    setExpanded(new Set(open ? [...expanded()].filter((path) => path !== row.path) : [...expanded(), row.path]))
    if (!open) void loadDirectory(row.path)
  }

  const activate = () => {
    const row = rows()[selected()]
    if (row) toggle(row)
  }

  const move = (delta: number) => {
    const current = preview()
    if (current && scroll && !scroll.isDestroyed) {
      scroll.scrollTo(Math.max(0, scroll.scrollTop + delta * 3))
      return
    }
    const count = rows().length
    if (count === 0) return
    setSelected((index) => Math.min(count - 1, Math.max(0, index + delta)))
  }

  const collapse = () => {
    const row = rows()[selected()]
    if (!row) return
    if (row.directory && expanded().has(row.path)) {
      toggle(row)
      return
    }
    const parent = row.path.slice(0, Math.max(0, row.path.lastIndexOf("/")))
    if (!parent) return
    const index = rows().findIndex((candidate) => candidate.path === parent)
    if (index !== -1) setSelected(index)
  }

  const expand = () => {
    const row = rows()[selected()]
    if (row?.directory && !expanded().has(row.path)) toggle(row)
  }

  const closeFilter = () => {
    batch(() => {
      setFilterOpen(false)
      setFilterText("")
      setFindResults([])
    })
    if (node && !node.isDestroyed) node.focus()
  }

  const back = () => {
    if (filterOpen()) {
      closeFilter()
      return
    }
    if (preview()) {
      setPreview(undefined)
      return
    }
  }

  const openFilter = () => {
    setFilterOpen(true)
  }

  createEffect(() => {
    if (!filterOpen()) return
    setTimeout(() => {
      if (input && !input.isDestroyed) input.focus()
    }, 1)
  })

  createEffect(() => {
    if (!scroll || scroll.isDestroyed) return
    const index = selected()
    const top = index
    if (top < scroll.scrollTop) {
      scroll.scrollTo(top)
      return
    }
    if (top + 1 > scroll.scrollTop + scroll.viewport.height) scroll.scrollTo(top + 1 - scroll.viewport.height)
  })

  const active = () => props.focused && dialog.stack.length === 0
  onCleanup(keymap.mode.push(FOLDER_MODE, active))
  Keymap.createLayer(() => ({
    mode: FOLDER_MODE,
    commands: [
      { bind: "up", title: "Previous entry", group: "Folder", run: () => move(-1) },
      { bind: "down", title: "Next entry", group: "Folder", run: () => move(1) },
      {
        bind: "k",
        title: "Previous entry",
        group: "Folder",
        enabled: () => !filterOpen() && preview() === undefined,
        run: () => move(-1),
      },
      {
        bind: "j",
        title: "Next entry",
        group: "Folder",
        enabled: () => !filterOpen() && preview() === undefined,
        run: () => move(1),
      },
      {
        bind: "return",
        title: "Open entry",
        group: "Folder",
        enabled: () => preview() === undefined,
        run: activate,
      },
      {
        bind: "left,h",
        title: "Collapse folder",
        group: "Folder",
        enabled: () => !filterOpen() && preview() === undefined,
        run: collapse,
      },
      {
        bind: "right,l",
        title: "Expand folder",
        group: "Folder",
        enabled: () => !filterOpen() && preview() === undefined,
        run: expand,
      },
      {
        bind: "/",
        title: "Filter files",
        group: "Folder",
        enabled: () => !filterOpen() && preview() === undefined,
        run: openFilter,
      },
      {
        bind: "escape",
        title: "Back",
        group: "Folder",
        enabled: () => filterOpen() || preview() !== undefined,
        run: back,
      },
    ],
  }))

  onMount(() => props.onFocusRequest(() => (node && !node.isDestroyed ? node.focus() : undefined)))

  const contentWidth = () => Math.max(1, props.width - 4)
  const hint = () => {
    if (filterOpen()) return "enter open · esc cancel"
    if (preview()) return "esc back"
    return props.width >= 40 ? "enter open · / filter" : "/ filter"
  }

  return (
    <box
      ref={(value: BoxRenderable) => (node = value)}
      width="100%"
      height="100%"
      minWidth={0}
      minHeight={0}
      flexShrink={0}
      flexDirection="column"
      backgroundColor={theme.background.raised.base}
    >
      <box flexShrink={0} height={1} paddingLeft={2} paddingRight={2}>
        <text fg={theme.text.base} attributes={TextAttributes.BOLD} wrapMode="none" truncate>
          {folderName()}
        </text>
      </box>
      <Show when={filterOpen()}>
        <box flexShrink={0} paddingLeft={2} paddingRight={2} paddingBottom={1}>
          <input
            ref={(value: InputRenderable) => (input = value)}
            width="100%"
            onInput={setFilterText}
            placeholder="Filter files..."
            placeholderColor={theme.text.muted}
            backgroundColor="transparent"
            focusedBackgroundColor="transparent"
            textColor={theme.text.base}
            focusedTextColor={theme.text.base}
            cursorColor={theme.text.base}
            cursorStyle={cursorStyle()}
          />
        </box>
      </Show>
      <scrollbox
        ref={(value: ScrollBoxRenderable) => (scroll = value)}
        flexGrow={1}
        minHeight={0}
        horizontalScrollbarOptions={{ visible: false }}
        verticalScrollbarOptions={{
          position: "absolute",
          right: 0,
          top: 0,
          width: 1,
          height: "100%",
          trackOptions: {
            backgroundColor: theme.background.raised.base,
            foregroundColor: theme.scrollbar.base,
          },
        }}
      >
        <Switch>
          <Match when={preview()}>
            {(item) => {
              const current = item()
              return (
                <box flexShrink={0} width="100%" flexDirection="column">
                  <text fg={theme.text.muted} wrapMode="none" truncate>
                    {current.path}
                    {current.status === "ready" && current.truncated ? " (truncated)" : ""}
                  </text>
                  <Show when={current.status === "loading"}>
                    <text fg={theme.text.muted}>Loading…</text>
                  </Show>
                  <Show when={current.status === "error" ? current.message : undefined}>
                    {(message) => (
                      <text fg={theme.text.feedback.error.base}>
                        {message()}
                      </text>
                    )}
                  </Show>
                  <Show when={current.status === "ready" ? current.text : undefined}>
                    {(text) => (
                      <text fg={theme.text.base} wrapMode="none">
                        {text()}
                      </text>
                    )}
                  </Show>
                </box>
              )
            }}
          </Match>
          <Match when={!filtering() && rootError() !== undefined}>
            <text fg={theme.text.feedback.error.base}>Unable to load folder</text>
          </Match>
          <Match when={filtering() && findResults().length === 0}>
            <text fg={theme.text.muted}>No matches</text>
          </Match>
          <Match when={!filtering() && entries()[""] === undefined}>
            <text fg={theme.text.muted}>Loading…</text>
          </Match>
          <Match when={rows().length === 0}>
            <text fg={theme.text.muted}>No files</text>
          </Match>
          <Match when>
            <box flexShrink={0} width="100%" flexDirection="column">
              <For each={rows()}>
                {(row, index) => {
                  const [hovered, setHovered] = createSignal(false)
                  const isSelected = () => index() === selected()
                  const foreground = () => {
                    if (isSelected()) return theme.text.action.primary.selected
                    if (row.directory) return theme.text.muted
                    return theme.text.base
                  }
                  const indent = "│ ".repeat(Math.min(row.depth, MAX_INDENT_DEPTH))
                  const marker = row.directory ? (expanded().has(row.path) ? "▾ " : "▸ ") : "  "
                  const nameWidth = contentWidth() - stringWidth(indent) - stringWidth(marker)
                  return (
                    <box
                      width="100%"
                      height={1}
                      flexShrink={0}
                      backgroundColor={hovered() ? theme.background.raised.high : undefined}
                      onMouseOver={() => setHovered(true)}
                      onMouseOut={() => setHovered(false)}
                      onMouseUp={(event) => {
                        if (event.button !== MouseButton.LEFT) return
                        event.stopPropagation()
                        props.onFocus()
                        if (isSelected()) toggle(row)
                        else setSelected(index())
                      }}
                    >
                      <box flexDirection="row" width="100%" height={1} paddingLeft={2} paddingRight={2}>
                        <text wrapMode="none" flexShrink={0}>
                          <span style={{ fg: rail() }}>{indent}</span>
                          <span style={{ fg: faint() }}>{marker}</span>
                        </text>
                        <text
                          fg={foreground()}
                          attributes={isSelected() ? TextAttributes.BOLD : undefined}
                          wrapMode="none"
                          truncate
                          width={Math.max(1, nameWidth)}
                        >
                          {row.name}
                        </text>
                      </box>
                    </box>
                  )
                }}
              </For>
            </box>
          </Match>
        </Switch>
      </scrollbox>
      <Show when={props.focused}>
        <box flexShrink={0} height={1} paddingLeft={2} paddingRight={2} justifyContent="flex-end">
          <text fg={theme.text.muted} wrapMode="none">
            {hint()}
          </text>
        </box>
      </Show>
    </box>
  )
}