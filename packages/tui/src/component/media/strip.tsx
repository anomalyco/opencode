import { createMemo, For, Show } from "solid-js"
import { useTheme } from "../../context/theme"
import type { MediaItem } from "./model"
import { createMediaClick, MediaTile } from "./tile"

/**
 * `next`, reusing the item in `previous` with the same id and file for each, or `previous` itself when nothing changed,
 * so a strip keeps its mounted tiles when its items are collected again.
 */
export function keepMediaItems(previous: readonly MediaItem[], next: readonly MediaItem[]) {
  const ids = new Map(previous.map((item) => [item.id, item]))
  const items = next.map((item) => {
    const old = ids.get(item.id)
    return old &&
      (old.path ? old.path === item.path : old.uri === item.uri) &&
      old.location?.directory === item.location?.directory &&
      old.location?.workspaceID === item.location?.workspaceID
      ? old
      : item
  })
  return items.length === previous.length && items.every((item, index) => item === previous[index]) ? previous : items
}

/** The widths of the tiles a strip shows in `width` cells: all that fit, beside "+N more" while some are hidden. */
export function stripTiles(items: readonly MediaItem[], width: number, height: number) {
  // Square images and 16:9 videos, with cells twice as tall as wide, each followed by a one-cell gap.
  const widths = items.map((item) => Math.round(height * (item.kind === "video" ? 32 / 9 : 2)))
  let used = -1
  const ends = widths.map((tile) => (used += tile + 1))
  if (used <= width) return widths
  const reserve = `+${items.length} more`.length + 3
  const hidden = ends.findIndex((end) => end + reserve > width)
  // At least one shows; a lone tile that does not fit shrinks to the space beside the "+N more" tile.
  const count = Math.max(1, hidden)
  const room = Math.max(4, width - (count < items.length ? reserve : 0))
  return widths.slice(0, count).map((tile) => Math.min(room, tile))
}

/** A row of media tiles. "+N more" opens the first hidden item. `onOpen` receives the opened item's index in `items`. */
export function MediaStrip(props: {
  items: readonly MediaItem[]
  width: number
  height: number
  onOpen: (index: number) => void
}) {
  const theme = useTheme()
  const tiles = createMemo(() => stripTiles(props.items, props.width, props.height))
  const count = () => tiles().length
  const moreClick = createMediaClick(() => props.onOpen(count()))
  const more = () => `+${props.items.length - count()} more`

  return (
    <box flexDirection="row" flexShrink={0} gap={1}>
      <For each={props.items.slice(0, count())}>
        {(item, index) => (
          <MediaTile item={item} width={tiles()[index()]!} height={props.height} onOpen={() => props.onOpen(index())} />
        )}
      </For>
      <Show when={count() < props.items.length}>
        <box
          width={more().length + 2}
          height={props.height}
          alignItems="center"
          justifyContent="center"
          backgroundColor={theme.background.raised.base}
          {...moreClick}
        >
          <text fg={theme.text.muted} wrapMode="none" selectable={false}>
            {more()}
          </text>
        </box>
      </Show>
    </box>
  )
}
