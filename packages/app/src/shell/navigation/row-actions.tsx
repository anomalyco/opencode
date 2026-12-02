import { For, Show } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { useLanguage } from "@/runtime/i18n/language"
import { MAX_ROW_ACTIONS, ROW_ACTIONS, type NavigationKey, type RowAction, type SessionRow } from "./model"

/** At most `MAX_ROW_ACTIONS`, in `ROW_ACTIONS` order: turning one more on leaves `list` as it is. */
export function toggleRowAction(list: RowAction[], action: RowAction, on: boolean) {
  if (list.includes(action) === on) return list

  if (!on) return list.filter((item) => item !== action)

  if (list.length >= MAX_ROW_ACTIONS) return list

  return ROW_ACTIONS.filter((item) => item === action || list.includes(item))
}

const ICONS = {
  archive: "archive",
  pin: "pin",
  markRead: "check",
  hideUntilReply: "outline-eye-slash",
} as const

/**
 * A row's inline buttons, in `ROW_ACTIONS` order, over a fade that grows with the number of buttons. Each button
 * undoes itself where that makes sense: Restore on an archived session, Unpin on a pinned one, Mark unread on a read
 * one. Hide until reply is left out on rows already out of the list (archived or surfaced). Every write goes back to
 * the caller.
 */
export function NavigationRowActionButtons(props: {
  row: SessionRow
  actions: RowAction[]
  onArchive: (key: NavigationKey, archived: boolean) => void
  onPin: (key: NavigationKey, pinned: boolean) => void
  onMarkRead: (key: NavigationKey, read: boolean) => void
  onHide: (key: NavigationKey) => void
}) {
  const language = useLanguage()

  // Archived, or hidden in the Archived section: Archive restores, and Hide until reply has nothing to do.
  const archived = () => props.row.session.archived || props.row.archived

  const away = () => archived() || props.row.surfaced

  const unread = () => props.row.session.status === "unread" || props.row.session.status === "failed"

  const items = () =>
    ROW_ACTIONS.filter((action) => props.actions.includes(action))
      .filter((action) => action !== "hideUntilReply" || !away())
      .map((action) => {
        if (action === "archive") {
          const restore = archived()

          return {
            action,
            label: language.t(restore ? "navigation.rowAction.undo.archive" : "navigation.rowAction.archive"),
            run: () => props.onArchive(props.row.key, !restore),
          }
        }

        if (action === "pin") {
          const pinned = props.row.pinned

          return {
            action,
            label: language.t(pinned ? "navigation.rowAction.undo.pin" : "navigation.rowAction.pin"),
            run: () => props.onPin(props.row.key, !pinned),
          }
        }

        if (action === "markRead") {
          const read = !unread()

          return {
            action,
            label: language.t(read ? "navigation.rowAction.undo.markRead" : "navigation.rowAction.markRead"),
            run: () => props.onMarkRead(props.row.key, !read),
          }
        }

        return {
          action,
          label: language.t("navigation.rowAction.hideUntilReply"),
          run: () => props.onHide(props.row.key),
        }
      })

  return (
    <Show when={items().length > 0}>
      <div data-slot="navigation-row-actions" data-count={items().length}>
        <For each={items()}>
          {(item) => (
            <IconButton
              data-slot="navigation-row-action"
              data-action={`navigation-row-${item.action}`}
              variant="ghost-muted"
              size="small"
              tabIndex={-1}
              icon={<Icon name={ICONS[item.action]} />}
              aria-label={item.label}
              title={item.label}
              onPointerDown={(event) => event.stopPropagation()}
              onClick={(event) => {
                event.stopPropagation()
                item.run()
              }}
            />
          )}
        </For>
      </div>
    </Show>
  )
}
