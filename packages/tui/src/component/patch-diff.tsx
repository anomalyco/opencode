/** @jsxImportSource @opentui/solid */
import {
  BoxRenderable,
  CodeRenderable,
  DiffRenderable,
  getTreeSitterClient,
  parseColor,
  type ColorInput,
  type DiffGutterOptions,
  type OnHighlightCallback,
  type Renderable,
  type RGBA,
  type ScrollBoxRenderable,
  type SimpleHighlight,
  type SyntaxStyle,
} from "@opentui/core"
import type { JSX } from "@opentui/solid"
import { useRenderer } from "@opentui/solid"
import { batch, createEffect, createMemo, createSignal, For, on, onCleanup, Show, splitProps } from "solid-js"
import { tint } from "../theme/color"
import { splitAddedPatch, splitPatchHunks, type AddedPatchChunk } from "../util/diff"
import { intraLineRanges, type Emphasis, type IntraLinePatch, type IntraLinePane } from "../util/intra-line"

export interface PatchDiffRef {
  readonly hunks: () => readonly (DiffRenderable | BoxRenderable)[]
}

// Smaller patches render fine as a single DiffRenderable; only split files large enough to stall the TUI.
const VIRTUAL_MIN_LINES = 3000
const VIRTUAL_CHUNK_LINES = 128
// Parsing is linear but a streamed megabyte patch gains nothing from intra-line emphasis.
const MAX_INTRA_LINE_PATCH = 500_000
// Move the line wash far enough toward the bright sign colour that edited characters read as a second layer.
const INTRA_EMPHASIS = 0.35

type Props = Omit<JSX.IntrinsicElements["diff"], "diff" | "lineNumberBg" | "ref"> & {
  diff: string
  hunkFg: ColorInput
  lineNumberBg: ColorInput
  ref?: (value: PatchDiffRef) => void
  scroll?: () => ScrollBoxRenderable | undefined
  /** Extra gutter columns before the line numbers, painted in each row's color. */
  gutterPadding?: number
  /** Emphasize the characters that changed inside paired lines. Defaults to "word". */
  emphasis?: "word" | "char" | "none"
}

export function PatchDiff(props: Props) {
  const [local, diffProps] = splitProps(props, [
    "diff",
    "hunkFg",
    "lineNumberBg",
    "ref",
    "scroll",
    "gutterPadding",
    "emphasis",
  ])
  const hunks = createMemo(() => splitPatchHunks(local.diff))
  const chunks = createMemo(() => {
    if (!local.scroll) return
    const result = splitAddedPatch(local.diff, VIRTUAL_CHUNK_LINES)
    return result && lineCount(result) > VIRTUAL_MIN_LINES ? result : undefined
  })
  // Hunks, virtual chunks and split sides each have their own gutter; give them all one width so the code lines up.
  const gutter = createMemo((): DiffGutterOptions => {
    const items = chunks()
    const paddingLeft = 1 + (local.gutterPadding ?? 0)
    if (items) return { paddingLeft, minDigits: String(lineCount(items)).length }
    const last = [...local.diff.matchAll(/^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/gm)].flatMap((match) => [
      Number(match[1]) + Number(match[2] ?? 1) - 1,
      Number(match[3]) + Number(match[4] ?? 1) - 1,
    ])
    return { paddingLeft, minDigits: String(Math.max(1, ...last)).length }
  })
  const nodes = new Map<number, DiffRenderable>()
  const emphasis = () => local.emphasis ?? "word"
  // Tint the line wash toward the bright sign colour so edited characters stand out without a new theme token.
  const colors = createMemo(() => ({
    added: tint(
      parseColor(diffProps.addedBg ?? "#1a4d1a"),
      parseColor(diffProps.addedSignColor ?? "#22c55e"),
      INTRA_EMPHASIS,
    ),
    removed: tint(
      parseColor(diffProps.removedBg ?? "#4d1a1a"),
      parseColor(diffProps.removedSignColor ?? "#ef4444"),
      INTRA_EMPHASIS,
    ),
  }))
  const attachPane = (code: CodeRenderable, node: DiffRenderable, pane: "unified" | "left" | "right") => {
    if (!originals.has(code)) originals.set(code, code.onHighlight)
    const original = originals.get(code)
    code.onHighlight = async (highlights, context) => {
      const base = original ? ((await original(highlights, context)) ?? highlights) : highlights
      const mode = emphasis()
      if (mode === "none" || node.diff.length > MAX_INTRA_LINE_PATCH || !/(^|\n)-/.test(node.diff)) return base
      ensureStyles(code, colors())
      const ranges = rangesFor(node.diff, mode)
      const selected = pane === "left" ? ranges.left : pane === "right" ? ranges.right : ranges.unified
      const extra = intraHighlights(code.content, selected)
      return extra.length === 0 ? base : [...base, ...extra]
    }
  }
  // A view switch replaces the CodeRenderables inside each DiffRenderable without re-running its ref.
  const attach = (node: DiffRenderable, attempt = 0) => {
    if (node.isDestroyed) return
    const codes = findCodes(node)
    if (codes.length === 0) {
      // A split rebuild can land after the ref or view change that asked for this attach.
      if (attempt < 2) setTimeout(() => attach(node, attempt + 1), 0)
      return
    }
    if (node.view === "split") {
      if (codes[0]) attachPane(codes[0], node, "left")
      if (codes[1]) attachPane(codes[1], node, "right")
      return
    }
    if (codes[0]) attachPane(codes[0], node, "unified")
  }
  let virtualRoot: BoxRenderable | undefined
  local.ref?.({
    hunks: () => {
      if (chunks()) return virtualRoot && !virtualRoot.isDestroyed ? [virtualRoot] : []
      return [...nodes.entries()]
        .sort(([left], [right]) => left - right)
        .map(([, node]) => node)
        .filter((node) => !node.isDestroyed)
    },
  })
  const register = (index: number, node: DiffRenderable) => {
    nodes.set(index, node)
    onCleanup(() => nodes.delete(index))
    attach(node)
    queueMicrotask(() => attach(node))
  }
  createEffect(
    on(
      () => diffProps.view,
      () =>
        queueMicrotask(() => {
          for (const node of nodes.values()) attach(node)
        }),
      { defer: true },
    ),
  )

  return (
    <Show
      when={chunks()}
      fallback={
        <For each={hunks()}>
          {(hunk, index) => (
            <>
              <Show when={index() > 0}>
                <box width="100%" height={1} backgroundColor={local.lineNumberBg}>
                  <text fg={local.hunkFg} bg={local.lineNumberBg}>
                    {` ${hunk.header ?? ""}`}
                  </text>
                </box>
              </Show>
              <diff
                {...diffProps}
                ref={(node: DiffRenderable) => register(index(), node)}
                diff={hunk.patch}
                minHeight={hunk.rows}
                lineNumberBg={local.lineNumberBg}
                gutter={gutter()}
              />
            </>
          )}
        </For>
      }
    >
      {(items) => (
        <VirtualAddedPatch
          chunks={items()}
          scroll={local.scroll!}
          diffProps={diffProps}
          lineNumberBg={local.lineNumberBg}
          gutter={gutter()}
          register={register}
          registerRoot={(root) => (virtualRoot = root)}
        />
      )}
    </Show>
  )
}

// Chunks render without wrapping so each one is exactly `rows` tall. Offscreen chunks become fixed-height
// placeholders, and the chunks overlapping the viewport (plus one on each side) follow from the scroll offset.
function VirtualAddedPatch(props: {
  chunks: readonly AddedPatchChunk[]
  scroll: () => ScrollBoxRenderable | undefined
  diffProps: Omit<JSX.IntrinsicElements["diff"], "diff" | "lineNumberBg" | "ref">
  lineNumberBg: ColorInput
  gutter: DiffGutterOptions
  register: (index: number, node: DiffRenderable) => void
  registerRoot: (root: BoxRenderable) => void
}) {
  const renderer = useRenderer()
  const [first, setFirst] = createSignal(0)
  const [last, setLast] = createSignal(0)
  // A chunk is not valid source on its own (a slice of a JSON object parses as an error), so highlight
  // the whole file once and give each chunk its slice of the result.
  const contents = createMemo(() => props.chunks.map((chunk) => chunk.lines.map((line) => line.slice(1)).join("\n")))
  const offsets = createMemo(() =>
    contents().map((_, index, all) => all.slice(0, index).reduce((sum, content) => sum + content.length + 1, 0)),
  )
  const fileHighlights = createMemo(() => {
    const filetype = props.diffProps.filetype
    if (!filetype) return
    return (
      getTreeSitterClient()
        .highlightOnce(contents().join("\n"), filetype)
        .then((result) => result.highlights)
        // Rejects when the renderer tears down the client mid-parse; chunks then keep their own highlights.
        .catch(() => undefined)
    )
  })
  const chunkHighlights =
    (index: number): OnHighlightCallback =>
    async () => {
      const all = await fileHighlights()
      if (!all) return
      const start = offsets()[index]
      const end = start + contents()[index].length
      return all.flatMap((highlight): SimpleHighlight[] =>
        highlight[0] < end && highlight[1] > start
          ? [[Math.max(highlight[0], start) - start, Math.min(highlight[1], end) - start, highlight[2], highlight[3]]]
          : [],
      )
    }

  return (
    <box
      width="100%"
      ref={(root: BoxRenderable) => {
        props.registerRoot(root)
        root.onLifecyclePass = () => {
          const scroll = props.scroll()
          if (!scroll) return
          // ScrollBox's scroll position is not a Solid signal; observe it during the render pass.
          const top = scroll.scrollTop - (root.y - scroll.content.y)
          batch(() => {
            setFirst(Math.floor(top / VIRTUAL_CHUNK_LINES))
            setLast(Math.floor((top + scroll.viewport.height) / VIRTUAL_CHUNK_LINES))
          })
        }
        renderer.registerLifecyclePass(root)
        onCleanup(() => renderer.unregisterLifecyclePass(root))
      }}
    >
      <For each={props.chunks}>
        {(chunk, index) => (
          <Show when={index() >= first() - 1 && index() <= last() + 1} fallback={<box height={chunk.rows} />}>
            <diff
              {...props.diffProps}
              ref={(node: DiffRenderable) => {
                props.register(index(), node)
                // DiffRenderable creates its CodeRenderable after ref runs; setting onHighlight re-highlights.
                queueMicrotask(() => {
                  const code = findCode(node)
                  if (code) code.onHighlight = chunkHighlights(index())
                })
              }}
              diff={chunk.patch}
              wrapMode="none"
              height={chunk.rows}
              lineNumberBg={props.lineNumberBg}
              gutter={props.gutter}
            />
          </Show>
        )}
      </For>
    </box>
  )
}

function findCodes(node: Renderable, found: CodeRenderable[] = []) {
  for (const child of node.getChildren()) {
    if (child instanceof CodeRenderable) found.push(child)
    else findCodes(child, found)
  }
  return found
}

function findCode(node: Renderable) {
  return findCodes(node)[0]
}

const ADDED_STYLE = "diff.intra.line.added"
const REMOVED_STYLE = "diff.intra.line.removed"

// The theme's SyntaxStyle is shared by every diff, so a registration is reused until the tinted colours change.
const styles = new WeakMap<SyntaxStyle, string>()
const originals = new WeakMap<CodeRenderable, OnHighlightCallback | undefined>()

// Split and unified panes share one patch, and a streamed patch is highlighted repeatedly while it grows.
const cache = new Map<string, IntraLinePatch>()

function rangesFor(patch: string, emphasis: Emphasis) {
  const key = `${emphasis}:${patch}`
  const hit = cache.get(key)
  if (hit) return hit
  const ranges = intraLineRanges(patch, emphasis)
  if (patch.length <= MAX_INTRA_LINE_PATCH) {
    cache.set(key, ranges)
    const oldest = cache.keys().next()
    if (cache.size > 8 && !oldest.done) cache.delete(oldest.value)
  }
  return ranges
}

function ensureStyles(code: CodeRenderable, colors: { added: RGBA; removed: RGBA }) {
  const style = code.syntaxStyle
  const key = `${colorKey(colors.added)}|${colorKey(colors.removed)}`
  if (styles.get(style) === key) return
  style.registerStyle(ADDED_STYLE, { bg: colors.added })
  style.registerStyle(REMOVED_STYLE, { bg: colors.removed })
  styles.set(style, key)
}

function colorKey(color: RGBA) {
  return `${color.r.toFixed(4)},${color.g.toFixed(4)},${color.b.toFixed(4)}`
}

// Ranges address the pane's logical lines. Find each line in the rendered content by order, which tolerates the
// empty alignment rows a wrapped split view inserts.
function intraHighlights(content: string, pane: IntraLinePane): SimpleHighlight[] {
  if (pane.ranges.length === 0) return []

  const lines = content.split("\n")
  const offsets: number[] = []
  let total = 0
  for (const line of lines) {
    offsets.push(total)
    total += line.length + 1
  }

  const highlights: SimpleHighlight[] = []
  let cursor = 0
  let current = -1
  let index = -1
  for (const range of pane.ranges) {
    if (range.line !== current) {
      const expected = pane.lines[range.line]
      if (expected === undefined) break
      index = lines.indexOf(expected, cursor)
      if (index === -1) break
      cursor = index + 1
      current = range.line
    }
    const line = lines[index] ?? ""
    if (range.end > line.length) continue
    highlights.push([
      offsets[index] + range.start,
      offsets[index] + range.end,
      range.side === "added" ? ADDED_STYLE : REMOVED_STYLE,
    ])
  }
  return highlights
}

function lineCount(chunks: readonly AddedPatchChunk[]) {
  return chunks.reduce((count, chunk) => count + chunk.rows, 0)
}
