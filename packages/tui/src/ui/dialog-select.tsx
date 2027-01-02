import { CliRenderEvents, InputRenderable, RGBA, ScrollBoxRenderable, TextAttributes } from "@opentui/core"
import { Keymap, type KeymapCommand } from "../context/keymap"
import { useTheme } from "../context/theme"
import { entries, filter, flatMap, groupBy, pipe } from "remeda"
import { batch, createEffect, createMemo, For, Show, type JSX, on, onCleanup, onMount } from "solid-js"
import { createStore } from "solid-js/store"
import { useRenderer } from "@opentui/solid"
import { useTerminalDimensions } from "../util/terminal-dimensions"
import * as fuzzysort from "fuzzysort"
import { isDeepEqual } from "remeda"
import {
  DIALOG_INSET,
  DIALOG_LIST_INSET,
  DialogBleed,
  DialogFooter,
  DialogHeader,
  DialogLayout,
  dialogTopGap,
  dialogWidth,
  useDialog,
  type DialogContext,
} from "./dialog"
import { Locale } from "../util/locale"
import { stringWidth } from "../util/string-width"
import { getScrollAcceleration } from "../util/scroll"
import { useConfig, useCursorStyle, useNewDesigns } from "../config"
import { moveSelection, reconcileSelection } from "./select-controller"

export interface DialogSelectProps<T> {
  title: string
  titleView?: JSX.Element
  /** Muted line below the title, under the "new-designs" experiment. Not shown with `searchInTitle`. */
  description?: string
  /** Blank rows above the footer under the "new-designs" experiment. Defaults to 1. */
  footerGap?: number
  /** Fill the parent's height, keeping the footer at the bottom. */
  grow?: boolean
  placeholder?: string
  /** Content rendered above the list below the header, such as a filter dropdown. */
  toolbar?: JSX.Element
  /** Height of `toolbar` in rows, including the blank row below it. */
  toolbarHeight?: number
  footer?: JSX.Element
  emptyView?: JSX.Element
  noMatchView?: JSX.Element
  options: DialogSelectOption<T>[]
  flat?: boolean
  filterThreshold?: number
  ref?: (ref: DialogSelectRef<T>) => void
  onMove?: (option: DialogSelectOption<T>) => void
  onFilter?: (query: string) => void
  onSelect?: (option: DialogSelectOption<T>) => void
  onCancel?: () => void
  skipFilter?: boolean
  search?: (query: string) => readonly DialogSelectOption<T>[]
  renderFilter?: boolean
  locked?: boolean
  preserveSelection?: boolean
  actions?: DialogSelectAction<T>[]
  footerHints?: {
    title: string
    label: string
    /** Footer placement while the "new-designs" experiment is off. */
    side?: "left" | "right"
    /** Footer group under the "new-designs" experiment. Defaults to `secondary`. */
    group?: "primary" | "secondary"
  }[]
  bindings?: readonly KeymapCommand[]
  current?: T
  focusTarget?: T
  focusCurrent?: boolean
  sectionNavigation?: boolean
  /** Under the "new-designs" experiment, puts the search input in the header row in place of the title. */
  searchInTitle?: boolean
  /** Placeholder for the search input while it replaces the title, e.g. "Search models". */
  titlePlaceholder?: string
  /** Under the "new-designs" experiment, show a selected row's description in the detail area when it clips on the row. */
  clippedDescriptionDetail?: boolean
}

type DialogSelectActionBase<T> = {
  command: string
  /** A function title follows the selected option, e.g. "favorite" / "unfavorite". */
  title: string | ((option: DialogSelectOption<T> | undefined) => string)
  bind?: string
  /** Footer placement while the "new-designs" experiment is off. */
  side?: "left" | "right"
  /**
   * Footer group under the "new-designs" experiment. Defaults to `primary` for actions on the selected
   * option and `secondary` for dialog-level actions (`selection: "none"`).
   */
  group?: "primary" | "secondary"
  hidden?: boolean
  disabled?: boolean | ((option: DialogSelectOption<T> | undefined) => boolean)
}

type DialogSelectAction<T> =
  | (DialogSelectActionBase<T> & {
      selection?: "required"
      onTrigger: (option: DialogSelectOption<T>) => void
    })
  | (DialogSelectActionBase<T> & {
      selection: "none"
      onTrigger: () => void
    })

export interface DialogSelectOption<T = any> {
  title: string
  titleView?: JSX.Element
  value: T
  description?: string
  searchText?: string
  /** Replaces the description while the list is searched. */
  searchDescription?: string
  searchFooter?: JSX.Element | string
  details?: string[]
  footer?: JSX.Element | string
  footerColor?: RGBA
  /** Cells the footer extends into the row's right padding, e.g. 2 for a `DialogSelectChoice` so its value lines up with plain footers. */
  footerOverhang?: number
  titleWidth?: number
  truncateTitle?: boolean | "left"
  category?: string
  disabled?: boolean
  /** Marks the row as current besides the dialog's `current` value, for a list with more than one. */
  current?: boolean
  bg?: RGBA
  fg?: RGBA
  gutter?: (color: RGBA) => JSX.Element
  margin?: JSX.Element
  /**
   * Shown below the list while this option is selected, under the "new-designs" experiment. A string is shown in muted
   * text. A function is called each time the option becomes selected, because a rendered element cannot be shown again
   * once it is removed.
   */
  detail?: string | (() => JSX.Element)
  onSelect?: (ctx: DialogContext) => void
}

const DEFAULT_TITLE_WIDTH = 61

export function dialogSelectContentWidth(dialogWidth: number) {
  // Scroll padding, row padding, the gutter, title padding, and the separating gap.
  return dialogWidth - DIALOG_LIST_INSET * 2 - 4
}

export type DialogSelectRef<T> = {
  filter: string
  filtered: DialogSelectOption<T>[]
  selected: DialogSelectOption<T> | undefined
  setFilter(value: string): void
  moveTo(value: T): void
}

export function DialogSelect<T>(props: DialogSelectProps<T>) {
  type Action = NonNullable<DialogSelectProps<T>["actions"]>[number]
  type FooterHint = NonNullable<DialogSelectProps<T>["footerHints"]>[number]
  type VisibleAction = (Action & { label: string }) | FooterHint

  const dialog = useDialog()
  const theme = useTheme().surface("dialog")
  const config = useConfig().data
  const cursorStyle = useCursorStyle()
  const newDesigns = useNewDesigns()
  const scrollAcceleration = createMemo(() => getScrollAcceleration(config))
  const renderer = useRenderer()

  const [store, setStore] = createStore({
    selected: 0,
    filter: "",
  })
  let selection: { value: T; category?: string } | undefined
  let resetSelection = false
  let pendingScroll: (() => void) | undefined

  function scrollAfterLayout(center: boolean, value: T) {
    if (pendingScroll) renderer.off(CliRenderEvents.FRAME, pendingScroll)
    pendingScroll = () => {
      pendingScroll = undefined
      if (!isDeepEqual(selected()?.value, value)) return
      scrollToSelection(center)
    }
    renderer.once(CliRenderEvents.FRAME, pendingScroll)
    renderer.requestRender()
  }

  createEffect(
    on(
      [() => props.focusTarget ?? props.current, () => (props.focusTarget === undefined ? undefined : flat())],
      ([current]) => {
        if (props.search || props.focusCurrent === false) return
        if (props.focusTarget !== undefined && (props.preserveSelection || store.filter.length > 0)) return
        if (current !== undefined) {
          const currentIndex = flat().findIndex((opt) => isDeepEqual(opt.value, current))
          if (currentIndex >= 0) {
            setStore("selected", currentIndex)
            selection = flat()[currentIndex]
            scrollAfterLayout(true, current)
          }
        }
      },
    ),
  )

  let input: InputRenderable | undefined

  const actions = createMemo(() => props.actions ?? [])
  const shownActions = createMemo(() => actions().filter((item) => !item.hidden))
  const shortcuts = Keymap.useShortcuts()

  const actionLabels = createMemo(() => {
    const labels = new Map<string, string>()

    for (const action of shownActions()) {
      const label = shortcuts.all(action.command)
      if (label) labels.set(action.command, label)
    }

    return labels
  })
  const visibleActions = createMemo(() => [
    ...shownActions()
      .map((item) => ({ ...item, label: actionLabels().get(item.command) ?? "" }))
      .filter((item) => item.label),
    ...(props.footerHints ?? []),
  ])

  const filtered = createMemo(() => {
    if (props.search) return props.search(store.filter).filter((x) => x.disabled !== true)
    if (props.skipFilter || props.renderFilter === false) return props.options.filter((x) => x.disabled !== true)
    const needle = store.filter.toLowerCase()
    const options = pipe(
      props.options,
      filter((x) => x.disabled !== true),
    )
    if (!needle) return options

    // prioritize title matches (weight: 2) over category and supplemental search text matches (weight: 1).
    // users typically search by the item name, and not its category.
    const result = fuzzysort
      .go(needle, options, {
        keys: ["title", "category", "searchText"],
        scoreFn: (r) => r[0].score * 2 + r[1].score + r[2].score,
        threshold: props.filterThreshold,
      })
      .map((x) => x.obj)

    return result
  })

  const flatten = createMemo(() => props.search !== undefined || (props.flat && store.filter.length > 0))

  const grouped = createMemo<[string, DialogSelectOption<T>[]][]>(() => {
    if (flatten()) return filtered().length ? [["", filtered()]] : []
    const result = pipe(
      filtered(),
      groupBy((x) => x.category ?? ""),
      // mapValues((x) => x.sort((a, b) => a.title.localeCompare(b.title))),
      entries(),
    )
    return result
  })

  // Headers and rows are rendered as one list so a row is kept, not mounted again, when the filter changes or the
  // list switches between grouped and flat. Lists such as the model picker can hold thousands of rows.
  const headers = new Map<string, { header: string }>()
  const listed = createMemo(() =>
    grouped().flatMap(([category, options]): (DialogSelectOption<T> | { header: string })[] => {
      if (!category) return options
      const header = headers.get(category) ?? { header: category }
      headers.set(category, header)
      return [header, ...options]
    }),
  )

  const flat = createMemo(() => {
    return pipe(
      grouped(),
      flatMap(([_, options]) => options),
    )
  })

  const rows = createMemo(() => {
    const headers = grouped().reduce((acc, [category], i) => {
      if (!category) return acc
      return acc + (i > 0 ? 2 : 1)
    }, 0)
    return flat().reduce((acc, option) => acc + 1 + (option.details?.length ?? 0), headers)
  })

  const dimensions = useTerminalDimensions()
  const toolbarHeight = () => props.toolbarHeight ?? 0
  const limit = createMemo(() => Math.max(0, Math.floor(dimensions().height / 2) - 6 - toolbarHeight()))
  const panelWidth = createMemo(() => Math.min(dialogWidth(dialog.size), Math.max(0, dimensions().width - 2)))
  const rowTextWidth = createMemo(() => panelWidth() - DIALOG_LIST_INSET * 2)
  const detailsWidth = createMemo(() =>
    dialogSelectContentWidth(Math.min(dialogWidth(dialog.size), dimensions().width)),
  )
  const height = createMemo(() => Math.min(rows(), limit()))

  const selected = createMemo(() => flat()[store.selected])
  const optionDescription = (option: DialogSelectOption<T>) =>
    flatten()
      ? option.searchDescription || option.description || undefined
      : option.description !== (option.category ?? "")
        ? option.description
        : undefined
  const optionFooter = (option: DialogSelectOption<T>) =>
    flatten() ? (option.searchFooter ?? option.category ?? option.footer) : option.footer
  const searchInTitle = () => newDesigns() && props.searchInTitle === true && props.renderFilter !== false
  const detailMaxRows = createMemo(() => {
    const top = Math.ceil(dialogTopGap(dimensions().height, dialog.centered))
    const header = searchInTitle()
      ? 1
      : 1 + (newDesigns() && props.description ? 1 : 0) + (props.renderFilter !== false ? 2 : 0)
    const footer = props.footer || visibleActions().length > 0 ? (dialog.tight ? 2 : (props.footerGap ?? 1) + 2) : 0
    const chrome = (dialog.tight ? 0 : 3) + header + footer + 1 + toolbarHeight()
    return dimensions().height - top - chrome - Math.max(0, height())
  })
  const canShowClippedDetail = createMemo(
    () => props.clippedDescriptionDetail === true && rowTextWidth() >= 10 && limit() > 0 && detailMaxRows() > 0,
  )
  const optionClippedDetail = (option: DialogSelectOption<T>) => {
    if (!canShowClippedDetail() || option.detail !== undefined || option.titleView !== undefined) return undefined
    const description = optionDescription(option)
    if (!description) return undefined
    const footer = optionFooter(option)
    const trailing =
      typeof footer === "string" && footer.length > 0
        ? Math.max(0, stringWidth(footer) - (option.footerOverhang ?? 0)) + 1
        : 0
    if (stringWidth(formatRowTitle(option)) + 1 + stringWidth(description) <= rowTextWidth() - trailing)
      return undefined
    return description
  }
  const hasDetail = createMemo(() =>
    flat().some((option) => option.detail !== undefined || optionClippedDetail(option) !== undefined),
  )
  const detailView = () => {
    const detail = selected()?.detail
    return typeof detail === "function" ? detail : undefined
  }
  const detailText = () => {
    const option = selected()
    if (!option) return undefined
    if (typeof option.detail === "string") return option.detail
    const clipped = optionClippedDetail(option)
    return clipped ? clampDetail(clipped, rowTextWidth(), detailMaxRows()) : undefined
  }

  createEffect(
    on(
      () => props.options,
      () => {
        if (props.search) return
        if (
          !props.preserveSelection &&
          ((props.focusTarget ?? props.current) === undefined || props.focusCurrent === false)
        ) {
          const count = flat().length
          if (count === 0) return
          const next = reconcileSelection(store.selected, count)
          if (next !== store.selected) setStore("selected", next)
          return
        }
        if (resetSelection && store.filter.length > 0) {
          const option = flat()[0]
          if (!option) return
          setStore("selected", 0)
          selection = option
          return
        }
        if (!selection) {
          if (props.focusCurrent !== false && (props.focusTarget ?? props.current) !== undefined) {
            const index = flat().findIndex((option) => isDeepEqual(option.value, props.focusTarget ?? props.current))
            if (index >= 0) {
              setStore("selected", index)
              selection = flat()[index]
              return
            }
          }
          const option = selected()
          if (!option) return
          selection = option
          return
        }
        const previous = selection
        const index = flat().findIndex((option) => isDeepEqual(option.value, previous.value))
        if (index >= 0) {
          const option = flat()[index]
          const moved = index !== store.selected || option.category !== previous.category
          setStore("selected", index)
          selection = option
          if (!moved) return
          if (
            !props.preserveSelection &&
            ((props.focusTarget ?? props.current) === undefined ||
              props.focusCurrent === false ||
              store.filter.length > 0)
          )
            return
          scrollAfterLayout(false, option.value)
          return
        }
        const next = reconcileSelection(store.selected, flat().length)
        if (flat().length === 0) return
        setStore("selected", next)
        selection = flat()[next]
      },
    ),
  )
  createEffect(
    on(
      [
        flat,
        () => store.filter,
        () => (props.focusCurrent === false ? undefined : (props.focusTarget ?? props.current)),
      ],
      ([options, query, current], previous) => {
        if (!props.search) return
        const queryChanged = previous !== undefined && query !== previous[1]
        const currentChanged = current !== undefined && (previous === undefined || !isDeepEqual(current, previous[2]))
        selection = intent()
        const intended = selection
        const index = intended ? options.findIndex((option) => isDeepEqual(option.value, intended.value)) : -1
        const next = index >= 0 ? index : reconcileSelection(store.selected, options.length)
        const option = options[next]
        if (!option) return
        setStore("selected", next)
        selection = option
        scrollAfterLayout(queryChanged || currentChanged, option.value)

        function intent() {
          if (queryChanged && query) return options[0]
          if ((queryChanged || currentChanged) && current !== undefined) return { value: current }
          if (queryChanged) return options[reconcileSelection(store.selected, options.length)]
          return selection
        }
      },
    ),
  )
  onCleanup(() => {
    if (!pendingScroll) return
    renderer.off(CliRenderEvents.FRAME, pendingScroll)
    pendingScroll = undefined
  })

  createEffect(
    on([() => store.filter, () => props.focusTarget ?? props.current], ([filter, current]) => {
      if (props.search) return
      if (filter.length > 0) resetSelection = true
      if (filter.length > 0) {
        const option = flat()[0]
        if (!option) return
        moveTo(0, true, false)
        scrollAfterLayout(true, option.value)
        return
      }
      if (current === undefined || props.focusCurrent === false) return
      const currentIndex = flat().findIndex((opt) => isDeepEqual(opt.value, current))
      if (currentIndex < 0) return
      moveTo(currentIndex, true)
      scrollAfterLayout(true, current)
    }),
  )

  function move(direction: number) {
    if (props.locked) return
    if (flat().length === 0) return
    moveTo(moveSelection(store.selected, { count: flat().length, delta: direction, policy: "wrap" }), true)
  }

  function moveSection(direction: 1 | -1) {
    if (props.locked) return
    const sections = grouped().filter(([_, options]) => options.length > 0)
    if (sections.length === 0) return
    const current = sections.findIndex(([category]) => category === selected()?.category)
    const section = sections[(current + direction + sections.length) % sections.length]
    moveTo(flat().indexOf(section[1][0]), true)
  }

  function moveTo(next: number, center = false, preserve = true) {
    setStore("selected", next)
    const option = selected()
    if (option) {
      selection = option
      resetSelection = !preserve
    }
    const groups = grouped()
    if (option) props.onMove?.(option)
    // If onMove rebuilt the rows, their positions aren't available until layout.
    if (groups !== grouped()) {
      const current = selected()
      if (current) scrollAfterLayout(center, current.value)
      return
    }
    scrollToSelection(center)
  }

  function scrollToSelection(center: boolean) {
    if (!scroll) return
    let remaining = store.selected
    let index = 0
    // Locate the row by position because a unique renderable ID cannot currently be ensured.
    for (const [category, options] of grouped()) {
      if (category) index++
      if (remaining < options.length) {
        index += remaining
        break
      }
      index += options.length
      remaining -= options.length
    }
    const target = scroll.getChildren()[index]
    if (!target) return
    const y = target.y - scroll.y
    if (center) {
      const centerOffset = Math.floor(scroll.height / 2)
      scroll.scrollBy(y - centerOffset)
    } else {
      if (y >= scroll.height) {
        scroll.scrollBy(y - scroll.height + 1)
      }
      if (y < 0) {
        scroll.scrollBy(y)
        if (isDeepEqual(flat()[0].value, selected()?.value)) {
          scroll.scrollTo(0)
        }
      }
    }
  }

  function submit() {
    if (props.locked) return
    const option = selected()
    if (!option) return
    option.onSelect?.(dialog)
    props.onSelect?.(option)
  }

  Keymap.createLayer(() => {
    const visible = shownActions()

    return {
      mode: "modal",
      commands: [
        {
          id: "dialog.select.prev",
          title: "Previous item",
          group: "Dialog",
          run() {
            move(-1)
          },
        },
        {
          id: "dialog.select.next",
          title: "Next item",
          group: "Dialog",
          run() {
            move(1)
          },
        },
        {
          id: "dialog.select.page_up",
          title: "Page up",
          group: "Dialog",
          run() {
            move(-10)
          },
        },
        {
          id: "dialog.select.page_down",
          title: "Page down",
          group: "Dialog",
          run() {
            move(10)
          },
        },
        {
          id: "dialog.select.home",
          title: "First item",
          group: "Dialog",
          run() {
            if (props.locked) return
            moveTo(0)
          },
        },
        {
          id: "dialog.select.end",
          title: "Last item",
          group: "Dialog",
          run() {
            if (props.locked) return
            moveTo(flat().length - 1)
          },
        },
        {
          id: "dialog.select.submit",
          title: "Select item",
          group: "Dialog",
          run: submit,
        },
        ...visible.map((item) => ({
          id: item.command,
          // Resolved without a selection so moving through the list does not rebuild the layer.
          title: typeof item.title === "function" ? item.title(undefined) : item.title,
          group: "Dialog",
          bind: item.bind,
          run: () => trigger(item),
        })),
        ...(props.bindings ?? []),
        ...(props.onCancel
          ? [
              {
                bind: "escape",
                title: "Back",
                group: "Dialog",
                run: () => {
                  if (renderer.getSelection()) {
                    renderer.clearSelection()
                    return
                  }
                  props.onCancel?.()
                },
              },
            ]
          : []),
        ...(props.sectionNavigation
          ? [
              {
                bind: "alt+up",
                title: "Previous section",
                group: "Dialog",
                run: () => moveSection(-1),
              },
              {
                bind: "alt+down",
                title: "Next section",
                group: "Dialog",
                run: () => moveSection(1),
              },
            ]
          : []),
      ],
    }
  })

  let scroll: ScrollBoxRenderable | undefined
  const ref: DialogSelectRef<T> = {
    get filter() {
      return store.filter
    },
    get filtered() {
      return filtered()
    },
    get selected() {
      return selected()
    },
    setFilter(value) {
      if (input) {
        input.value = value
        return
      }
      if (value === store.filter) return
      batch(() => {
        setStore("filter", value)
        props.onFilter?.(value)
      })
    },
    moveTo(value) {
      const index = flat().findIndex((option) => isDeepEqual(option.value, value))
      if (index >= 0) moveTo(index, true)
    },
  }
  onMount(() => props.ref?.(ref))

  const footerActions = createMemo(() =>
    visibleActions().map((item) => {
      if (!isActionItem(item))
        return { side: item.side, group: item.group ?? "secondary", action: { title: item.title, key: item.label } }
      return {
        side: item.side,
        group: item.group ?? (item.selection === "none" ? "secondary" : "primary"),
        action: {
          title: actionTitle(item),
          key: item.label,
          disabled: isActionDisabled(item),
          onTrigger: () => trigger(item),
        },
      }
    }),
  )
  const footerGroup = (match: (item: ReturnType<typeof footerActions>[number]) => boolean) =>
    footerActions()
      .filter(match)
      .map((item) => item.action)

  function trigger(item: Action | undefined) {
    if (props.locked || !item || isActionDisabled(item)) return
    if (item.selection === "none") {
      item.onTrigger()
      return
    }
    const option = selected()
    if (!option) return
    item.onTrigger(option)
  }

  function actionTitle(item: Action) {
    return typeof item.title === "function" ? item.title(selected()) : item.title
  }

  function isActionItem(item: VisibleAction): item is Action & { label: string } {
    return "onTrigger" in item
  }

  function isActionDisabled(item: Action) {
    const option = selected()
    if (item.selection !== "none" && !option) return true
    return typeof item.disabled === "function" ? item.disabled(option) : item.disabled
  }

  const searchCursorColor = () => (newDesigns() ? theme.text.base : theme.text.formfield.focused)

  const searchInput = () => (
    <input
      flexGrow={1}
      onInput={(e) => {
        if (props.locked) return
        batch(() => {
          setStore("filter", e)
          props.onFilter?.(e)
        })
      }}
      focusedBackgroundColor={theme.background.formfield.focused}
      cursorColor={searchCursorColor()}
      cursorStyle={cursorStyle()}
      focusedTextColor={newDesigns() ? theme.text.formfield.base : theme.text.formfield.focused}
      ref={(r) => {
        input = r
        input.traits = { status: "FILTER" }
        setTimeout(() => {
          if (!input) return
          if (r.isDestroyed) return
          r.focus()
        }, 1)
      }}
      placeholder={(searchInTitle() ? props.titlePlaceholder : undefined) ?? props.placeholder ?? "Search"}
      placeholderColor={theme.text.muted}
    />
  )

  return (
    <DialogLayout
      footerGap={props.footerGap}
      grow={props.grow}
      header={
        // Rows reserve a gutter, so the header and footer line up with the list's inset rather than the layout's.
        <box paddingLeft={DIALOG_LIST_INSET - DIALOG_INSET} paddingRight={DIALOG_LIST_INSET - DIALOG_INSET}>
          <Show
            when={searchInTitle()}
            fallback={
              <>
                <DialogHeader
                  title={props.title}
                  titleView={props.titleView}
                  description={props.description}
                  onClose={props.onCancel}
                />
                <Show when={props.renderFilter !== false}>
                  <box paddingTop={1}>{searchInput()}</box>
                </Show>
              </>
            }
          >
            <DialogHeader titleView={searchInput()} gap={2} onClose={props.onCancel} />
          </Show>
        </box>
      }
      // Without actions or content there is no footer, so the list ends one blank row above the dialog edge.
      footer={
        props.footer || visibleActions().length > 0
          ? {
              inset: DIALOG_LIST_INSET - DIALOG_INSET,
              actions: {
                secondary: footerGroup((item) => item.group === "secondary"),
                primary: footerGroup((item) => item.group === "primary"),
              },
              get children() {
                return props.footer
              },
            }
          : undefined
      }
      legacyFooter={
        <Show when={props.footer || visibleActions().length} fallback={<box flexShrink={0} />}>
          <DialogFooter
            inset={DIALOG_LIST_INSET - DIALOG_INSET}
            actions={{
              secondary: footerGroup((item) => item.side !== "right"),
              primary: footerGroup((item) => item.side === "right"),
            }}
          >
            {props.footer}
          </DialogFooter>
        </Show>
      }
    >
      <Show when={toolbarHeight() > 0}>
        <box marginLeft={-DIALOG_INSET} marginRight={-DIALOG_INSET} marginBottom={1}>
          {props.toolbar}
        </box>
      </Show>
      <DialogBleed>
        <Show
          when={grouped().length > 0}
          fallback={
            <Show
              when={props.renderFilter !== false && store.filter.length > 0}
              fallback={
                props.emptyView ?? (
                  <box paddingLeft={DIALOG_LIST_INSET} paddingRight={DIALOG_LIST_INSET}>
                    <text fg={theme.text.muted}>No items available</text>
                  </box>
                )
              }
            >
              {props.noMatchView ?? (
                <box paddingLeft={DIALOG_LIST_INSET} paddingRight={DIALOG_LIST_INSET}>
                  <text fg={theme.text.muted}>No results found</text>
                </box>
              )}
            </Show>
          }
        >
          {/* The 1-cell inset keeps the row highlight off the panel edge; rows add the rest of DIALOG_LIST_INSET. */}
          <scrollbox
            // Under new designs rows run edge to edge: a 1-cell gutter holds the selection bar on the left.
            paddingLeft={newDesigns() ? 0 : 1}
            paddingRight={newDesigns() ? 0 : 1}
            scrollbarOptions={{ visible: false }}
            scrollAcceleration={scrollAcceleration()}
            ref={(r: ScrollBoxRenderable) => {
              scroll = r
            }}
            maxHeight={height()}
          >
            <For each={listed()}>
              {(entry) => {
                if ("header" in entry)
                  return <DialogSelectCategory title={entry.header} first={listed()[0] === entry} />
                const option = entry
                const active = createMemo(() => !props.locked && isDeepEqual(option.value, selected()?.value))
                const current = createMemo(() => option.current || isDeepEqual(option.value, props.current))
                return (
                  <box
                    flexDirection="column"
                    position="relative"
                    onMouseMove={() => {
                      if (props.locked) return
                      const index = flat().findIndex((x) => isDeepEqual(x.value, option.value))
                      if (index === -1 || index === store.selected) return
                      moveTo(index)
                    }}
                    onMouseUp={() => {
                      if (props.locked) return
                      option.onSelect?.(dialog)
                      props.onSelect?.(option)
                    }}
                    onMouseDown={() => {
                      if (props.locked) return
                      const index = flat().findIndex((x) => isDeepEqual(x.value, option.value))
                      if (index === -1) return
                      moveTo(index)
                    }}
                  >
                    <DialogSelectRow
                      title={option.title}
                      titleView={option.titleView}
                      footer={optionFooter(option)}
                      footerColor={option.footerColor}
                      footerOverhang={option.footerOverhang}
                      titleWidth={option.titleWidth}
                      truncateTitle={option.truncateTitle}
                      description={optionDescription(option)}
                      active={active()}
                      current={current()}
                      activeBackground={option.bg}
                      activeColor={option.fg}
                      gutter={option.gutter}
                      margin={option.margin}
                    />
                    <DialogSelectDetails details={option.details} width={detailsWidth()} />
                  </box>
                )
              }}
            </For>
          </scrollbox>
          {/* Reserved whenever any option has a detail, so the dialog does not resize as the selection moves. */}
          <Show when={newDesigns() && hasDetail()}>
            <box paddingTop={1} paddingLeft={DIALOG_LIST_INSET} paddingRight={DIALOG_LIST_INSET} flexShrink={0}>
              <Show
                when={detailView()}
                keyed
                fallback={
                  <text fg={theme.surface("dialog.footer").text.muted} wrapMode="word">
                    {detailText() || " "}
                  </text>
                }
              >
                {(render) => render()}
              </Show>
            </box>
          </Show>
        </Show>
      </DialogBleed>
    </DialogLayout>
  )
}

/**
 * Trailing value of a row that can be changed, under the "new-designs" experiment. The selected row shows how:
 * `‹ dark ›` cycles with ←/→, `opencode ↵` opens a picker. Other rows pad the value to the same width so it does
 * not shift as the selection moves. Pass it with `footerOverhang: 2` so the value itself ends where plain footers do.
 */
export function DialogSelectChoice(props: { value: string; active: boolean; open?: boolean }) {
  const theme = useTheme().surface("dialog")
  const text = () => {
    if (!props.active) return `  ${props.value}  `
    return props.open ? `  ${props.value} ↵` : `‹ ${props.value} ›`
  }
  return <span style={{ fg: props.active ? theme.text.action.primary.focused : theme.text.muted }}>{text()}</span>
}

function DialogSelectCategory(props: { title: string; first: boolean }) {
  const theme = useTheme().surface("dialog")
  const newDesigns = useNewDesigns()
  return (
    <box paddingTop={props.first ? 0 : 1} paddingLeft={DIALOG_LIST_INSET - (newDesigns() ? 0 : 1)}>
      <text fg={newDesigns() ? theme.text.muted : theme.hue.accent[200]} attributes={TextAttributes.BOLD}>
        {props.title}
      </text>
    </box>
  )
}

function DialogSelectRow(props: {
  title: string
  titleView?: JSX.Element
  description?: string
  active: boolean
  current: boolean
  footer?: JSX.Element | string
  footerColor?: RGBA
  footerOverhang?: number
  titleWidth?: number
  truncateTitle?: boolean | "left"
  gutter?: (color: RGBA) => JSX.Element
  margin?: JSX.Element
  activeBackground?: RGBA
  activeColor?: RGBA
}) {
  const theme = useTheme().surface("dialog")
  const newDesigns = useNewDesigns()
  const text = createMemo(() => {
    if (props.active) return props.activeColor ?? theme.text.action.primary.focused
    if (props.current && !newDesigns()) return theme.text.formfield.selected
    return theme.text.base
  })
  // Secondary text (description and footer).
  const secondary = () => {
    if (!newDesigns()) return props.active ? text() : theme.text.muted
    return props.active ? theme.text.action.secondary.focused : theme.text.muted
  }

  const row = () => (
    // A marker or gutter takes its cell plus the row gap out of the left padding,
    // so titles line up with unmarked rows: scroll pad (1) + marker (1) + gap (1).
    <box
      flexDirection="row"
      flexGrow={newDesigns() ? 1 : undefined}
      paddingLeft={props.current || props.gutter ? DIALOG_LIST_INSET - 3 : DIALOG_LIST_INSET - 1}
      paddingRight={DIALOG_LIST_INSET - (newDesigns() ? 0 : 1)}
      gap={1}
      backgroundColor={
        props.active ? (props.activeBackground ?? theme.background.action.primary.focused) : RGBA.fromInts(0, 0, 0, 0)
      }
    >
      <Show when={!props.current && props.margin}>
        <box position="absolute" left={DIALOG_LIST_INSET - 3} flexShrink={0}>
          {props.margin}
        </box>
      </Show>
      <Show when={props.current && !props.gutter}>
        <text flexShrink={0} fg={newDesigns() ? theme.text.formfield.selected : text()}>
          {newDesigns() ? "▪" : "●"}
        </text>
      </Show>
      <Show when={props.gutter}>
        {/* The gutter takes the current marker's cell, so it takes the marker's color too. */}
        <box flexShrink={0}>
          {props.gutter?.(props.current && !props.active ? theme.text.formfield.selected : text())}
        </box>
      </Show>
      <text
        flexGrow={1}
        fg={text()}
        attributes={props.active && !newDesigns() ? TextAttributes.BOLD : undefined}
        overflow="hidden"
        wrapMode="none"
      >
        {props.titleView ?? formatRowTitle(props)}
        <Show when={props.description}>
          <span style={{ fg: secondary() }}>{" " + props.description}</span>
        </Show>
      </text>
      <Show when={props.footer}>
        <box flexShrink={0} marginRight={props.footerOverhang ? -props.footerOverhang : undefined}>
          <text fg={props.active || !props.footerColor ? secondary() : props.footerColor}>{props.footer}</text>
        </box>
      </Show>
    </box>
  )

  return (
    <Show when={newDesigns()} fallback={row()}>
      <box flexDirection="row">
        {/* A row with its own background, like a destructive confirmation, draws its bar in that color. */}
        <text width={1} flexShrink={0} fg={props.activeBackground ?? theme.text.formfield.focused}>
          {props.active ? "┃" : " "}
        </text>
        {row()}
      </box>
    </Show>
  )
}

function formatRowTitle(option: Pick<DialogSelectOption, "title" | "titleWidth" | "truncateTitle">) {
  if (option.truncateTitle === false) return option.title
  const width = option.titleWidth ?? DEFAULT_TITLE_WIDTH
  return option.truncateTitle === "left"
    ? Locale.truncateLeft(option.title, width)
    : Locale.truncate(option.title, width)
}

function clampDetail(text: string, width: number, maxLines: number) {
  const lines: string[] = []
  let rest = text
  while (rest.length > 0) {
    if (stringWidth(rest) <= width) return lines.length === 0 ? text : [...lines, rest].join("\n")
    if (lines.length === maxLines - 1) return [...lines, Locale.truncateWidth(rest, width)].join("\n")
    const fit = Locale.takeWidth(rest, width)
    const space = rest[fit.length] === " " ? fit.length : fit.lastIndexOf(" ")
    const split = space > 0 ? space : fit.length || 1
    lines.push(rest.slice(0, split).trimEnd())
    rest = rest.slice(split).trimStart()
  }
  return text
}

function DialogSelectDetails(props: { details?: string[]; width: number }) {
  const theme = useTheme().surface("dialog")
  const newDesigns = useNewDesigns()
  return (
    <For each={props.details}>
      {(detail) => (
        <box
          paddingLeft={DIALOG_LIST_INSET - (newDesigns() ? 0 : 1)}
          paddingRight={DIALOG_LIST_INSET - (newDesigns() ? 0 : 1)}
        >
          <text fg={theme.text.muted} wrapMode="none">
            {Locale.truncateMiddle(detail, Math.max(1, props.width))}
          </text>
        </box>
      )}
    </For>
  )
}
