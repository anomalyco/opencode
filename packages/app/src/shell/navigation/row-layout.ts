import {
  DEFAULT_ROW_LAYOUT,
  FORM_ITEMS,
  LANES,
  ROW_ITEMS,
  type RowItem,
  type RowLayout,
  type RowLayoutOps,
} from "./contract"

/**
 * The row layout editor's moves, as pure functions over `RowLayout`, ported from the v4 prototype. Every item sits in
 * exactly one lane; Title never goes to Hidden. Detailed rows always use the default layout, so any edit saves as Custom.
 */
export const moveItem: RowLayoutOps["moveItem"] = (layout, item, lane, index) => {
  if (item === "title" && lane === "hidden") return layout

  const strip = (list: RowItem[]) => list.filter((entry) => entry !== item)

  const target = strip(layout[lane])

  const at = index === undefined ? target.length : Math.max(0, Math.min(index, target.length))

  const next: RowLayout = {
    line1: strip(layout.line1),
    line2: strip(layout.line2),
    hidden: strip(layout.hidden),
    forms: { ...layout.forms },
  }

  next[lane] = [...target.slice(0, at), item, ...target.slice(at)]

  return sameLayout(next, layout) ? layout : next
}

export const moveBefore: RowLayoutOps["moveBefore"] = (layout, item, lane, before) => {
  if (before === item) return layout

  const index = before === undefined ? -1 : layout[lane].filter((entry) => entry !== item).indexOf(before)

  return moveItem(layout, item, lane, index === -1 ? undefined : index)
}

export const nudgeItem: RowLayoutOps["nudgeItem"] = (layout, item, offset) => {
  const lane = laneOf(layout, item)

  const to = layout[lane].indexOf(item) + offset

  if (to < 0 || to >= layout[lane].length) return layout

  return moveItem(layout, item, lane, to)
}

export const hideItem: RowLayoutOps["hideItem"] = (layout, item) => moveItem(layout, item, "hidden")

export const laneOf: RowLayoutOps["laneOf"] = (layout, item) =>
  LANES.find((lane) => layout[lane].includes(item)) ?? "hidden"

export const setForm: RowLayoutOps["setForm"] = (layout, item, form) => {
  if (layout.forms[item] === form) return layout

  return { ...layout, forms: { ...layout.forms, [item]: form } }
}

export const resetLayout: RowLayoutOps["resetLayout"] = () => structuredClone(DEFAULT_ROW_LAYOUT)

export const normalizeLayout: RowLayoutOps["normalizeLayout"] = (layout) => {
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

  const hidden = [...lane(layout.hidden), ...ROW_ITEMS.filter((item) => !seen.has(item))]

  const titleHidden = hidden.includes("title")

  const next: RowLayout = {
    line1: titleHidden ? [...line1, "title"] : line1,
    line2,
    hidden: titleHidden ? hidden.filter((item) => item !== "title") : hidden,
    forms: { ...DEFAULT_ROW_LAYOUT.forms, ...layout.forms },
  }

  return sameLayout(next, layout) ? layout : next
}

export const layoutLines: RowLayoutOps["layoutLines"] = (layout) =>
  [layout.line1, layout.line2].filter((line) => line.length > 0)

export const shownLayout: RowLayoutOps["shownLayout"] = (settings) => {
  if (settings.rowDetails === "compact") return undefined

  if (settings.rowDetails === "detailed") return DEFAULT_ROW_LAYOUT

  return settings.rowLayout ?? DEFAULT_ROW_LAYOUT
}

// A stored layout is a store proxy, which `structuredClone` rejects.
export const editLayout: RowLayoutOps["editLayout"] = (settings, change) => {
  const layout = shownLayout(settings) ?? DEFAULT_ROW_LAYOUT

  return {
    rowDetails: "custom",
    rowLayout: change({
      line1: [...layout.line1],
      line2: [...layout.line2],
      hidden: [...layout.hidden],
      forms: { ...layout.forms },
    }),
  }
}

export const sameLayout: RowLayoutOps["sameLayout"] = (a, b) =>
  LANES.every((lane) => a[lane].length === b[lane].length && a[lane].every((item, index) => b[lane][index] === item)) &&
  FORM_ITEMS.every((item) => a.forms[item] === b.forms[item])
