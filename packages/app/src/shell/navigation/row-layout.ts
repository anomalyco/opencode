import {
  DEFAULT_CUSTOM_LAYOUT,
  DEFAULT_ROW_LAYOUT,
  FORM_ITEMS,
  LANES,
  ROW_ITEMS,
  type FormItem,
  type ItemForm,
  type Lane,
  type NavigationSettings,
  type RowItem,
  type RowLayout,
} from "./model"

type RowLayoutSettings = Pick<NavigationSettings, "rowDetails" | "rowLayout">

/** Moves `item` into `lane` at `index` (clamped), or at its end. Title never goes to Hidden. */
export function moveItem(layout: RowLayout, item: RowItem, lane: Lane, index?: number) {
  if (item === "title" && lane === "hidden") return layout

  const strip = (list: RowItem[]) => list.filter((entry) => entry !== item)

  const target = strip(layout[lane])

  const at = index === undefined ? target.length : Math.max(0, Math.min(index, target.length))

  const next: RowLayout = {
    line1: strip(layout.line1),
    line2: strip(layout.line2),
    line3: strip(layout.line3),
    hidden: strip(layout.hidden),
    forms: { ...layout.forms },
  }

  next[lane] = [...target.slice(0, at), item, ...target.slice(at)]

  return sameLayout(next, layout) ? layout : next
}

export function moveBefore(layout: RowLayout, item: RowItem, lane: Lane, before: RowItem | undefined) {
  if (before === item) return layout

  const index = before === undefined ? -1 : layout[lane].filter((entry) => entry !== item).indexOf(before)

  return moveItem(layout, item, lane, index === -1 ? undefined : index)
}

export function nudgeItem(layout: RowLayout, item: RowItem, offset: -1 | 1) {
  const lane = laneOf(layout, item)

  const to = layout[lane].indexOf(item) + offset

  if (to < 0 || to >= layout[lane].length) return layout

  return moveItem(layout, item, lane, to)
}

export function hideItem(layout: RowLayout, item: RowItem) {
  return moveItem(layout, item, "hidden")
}

export function laneOf(layout: RowLayout, item: RowItem): Lane {
  return LANES.find((lane) => layout[lane].includes(item)) ?? "hidden"
}

export function setForm(layout: RowLayout, item: FormItem, form: ItemForm): RowLayout {
  if (layout.forms[item] === form) return layout

  return { ...layout, forms: { ...layout.forms, [item]: form } }
}

export function resetLayout() {
  return structuredClone(DEFAULT_CUSTOM_LAYOUT)
}

/** Drops repeated items (first wins), appends missing ones to Hidden and moves a hidden Title to the end of Line 1. */
/** Layouts saved before Line 3 existed have none. */
/** A layout as settings stored it: saved before Line 3, or before Worktree or the project name had a form. */
type StoredLayout = Omit<RowLayout, "line3" | "forms"> & {
  line3?: RowItem[]
  forms: Omit<RowLayout["forms"], "worktree" | "projectName"> & { worktree?: ItemForm; projectName?: ItemForm }
}

const complete = (layout: StoredLayout): layout is RowLayout =>
  layout.line3 !== undefined && layout.forms.worktree !== undefined && layout.forms.projectName !== undefined

export function normalizeLayout(layout: StoredLayout | undefined): RowLayout {
  if (!layout) return resetLayout()

  // The settings schema already dropped values outside `ROW_ITEMS` and `ITEM_FORMS`; repeats and gaps remain.
  const seen = new Set<RowItem>()

  const lane = (items: RowItem[]) =>
    items.filter((item) => {
      if (seen.has(item)) return false
      seen.add(item)

      return true
    })

  const line1 = lane(layout.line1)

  const line2 = lane(layout.line2)

  const line3 = lane(layout.line3 ?? [])

  const hidden = [...lane(layout.hidden), ...ROW_ITEMS.filter((item) => !seen.has(item))]

  const titleHidden = hidden.includes("title")

  const next: RowLayout = {
    line1: titleHidden ? [...line1, "title"] : line1,
    line2,
    line3,
    hidden: titleHidden ? hidden.filter((item) => item !== "title") : hidden,
    forms: { ...DEFAULT_ROW_LAYOUT.forms, ...layout.forms },
  }

  return complete(layout) && sameLayout(next, layout) ? layout : next
}

export function layoutLines(layout: RowLayout) {
  return [layout.line1, layout.line2, layout.line3].filter((line) => line.length > 0)
}

export function shownLayout(settings: RowLayoutSettings): RowLayout | undefined {
  if (settings.rowDetails === "compact") return undefined

  if (settings.rowDetails === "detailed") return DEFAULT_ROW_LAYOUT

  return settings.rowLayout ?? DEFAULT_CUSTOM_LAYOUT
}

// A stored layout is a store proxy, which `structuredClone` rejects.
export function editLayout(settings: RowLayoutSettings, change: (layout: RowLayout) => RowLayout) {
  const layout = (settings.rowDetails === "custom" && settings.rowLayout) || DEFAULT_CUSTOM_LAYOUT

  return {
    rowDetails: "custom",
    rowLayout: change({
      line1: [...layout.line1],
      line2: [...layout.line2],
      line3: [...layout.line3],
      hidden: [...layout.hidden],
      forms: { ...layout.forms },
    }),
  } satisfies Partial<NavigationSettings>
}

export function sameLayout(a: RowLayout, b: RowLayout) {
  return (
    LANES.every(
      (lane) => a[lane].length === b[lane].length && a[lane].every((item, index) => b[lane][index] === item),
    ) && FORM_ITEMS.every((item) => a.forms[item] === b.forms[item])
  )
}
