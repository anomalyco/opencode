import { layoutMath, scriptText } from "./layout"
import { parseLatex } from "./parser"
import { LatexParseError, type AccentKind, type MathLayout, type MathNode, type MatrixEnvironment } from "./types"

const graphemeSegmenter = new Intl.Segmenter(undefined, { granularity: "grapheme" })

/** Lays out `source` as inline math on one row: fractions as `a/b`, roots as `√x`, matrices as `(a, b; c, d)`. */
export function renderInlineLatex(source: string): MathLayout {
  if (source.trim() === "") throw new LatexParseError("Inline math is empty", 0)
  const layout = layoutMath(linear(parseLatex(source, { strict: true })), {
    displayMode: false,
    inline: true,
  })
  if (layout.height !== 1 || layout.width === 0) throw new LatexParseError("Inline math needs one non-empty row", 0)
  return layout
}

/** The text of inline math, or undefined when `source` does not parse, so the caller shows it as typed. */
export function inlineLatexText(source: string): string | undefined {
  try {
    return renderInlineLatex(source).toString()
  } catch (error) {
    if (error instanceof LatexParseError || error instanceof RangeError) return undefined
    throw error
  }
}

/** `node` with nothing that takes more than one row. */
export function linear(node: MathNode): MathNode {
  switch (node.type) {
    case "row":
      return { type: "row", body: node.body.map(linear) }
    case "fraction":
      return node.bar
        ? { type: "row", body: [group(linear(node.numerator)), symbol("/"), group(linear(node.denominator))] }
        : { type: "row", body: [linear(node.numerator), { type: "space", width: 1 }, linear(node.denominator)] }
    case "root":
      return { type: "row", body: [radical(node.index && linear(node.index)), group(linear(node.body))] }
    case "scripts":
      return scripts(
        linear(node.base),
        node.superscript && linear(node.superscript),
        node.subscript && linear(node.subscript),
      )
    case "overunder":
      return scripts(linear(node.base), node.over && linear(node.over), node.under && linear(node.under))
    case "delimited":
      return { ...node, body: linear(node.body) }
    case "matrix":
      return matrix(node.rows, node.environment)
    case "brace":
      return linear(node.body)
    case "accent":
      return (
        marked(node.body, mark(node.accent, node.body)) ?? {
          type: "row",
          body: [group(linear(node.body)), symbol(spacing(node.accent))],
        }
      )
    case "variant":
    case "color":
      return { ...node, body: linear(node.body) }
    case "boxed":
      return linear(node.body)
    case "operator":
      return { ...node, limits: false }
    case "symbol":
    case "text":
    case "space":
      return node
  }
}

function scripts(base: MathNode, superscript: MathNode | undefined, subscript: MathNode | undefined): MathNode {
  const compact = (node: MathNode | undefined, isSuperscript: boolean) =>
    !node || scriptText(node, isSuperscript, true) !== undefined
  if (compact(superscript, true) && compact(subscript, false)) {
    return {
      type: "scripts",
      base,
      ...(superscript ? { superscript } : {}),
      ...(subscript ? { subscript } : {}),
    }
  }
  const body: MathNode[] = [base]
  for (const [value, script] of [
    ["_", subscript],
    ["^", superscript],
  ] as const) {
    // Punctuation, so no space comes between an operator and its scripts.
    if (script) body.push({ type: "symbol", value, role: "punctuation" }, group(script))
  }
  return { type: "row", body }
}

function radical(index: MathNode | undefined): MathNode {
  if (!index) return symbol("√")
  const text = scriptText(index, true, true)
  if (text === "³") return symbol("∛")
  if (text === "⁴") return symbol("∜")
  if (text !== undefined) return symbol(`${text}√`)
  return { type: "row", body: [group(index), symbol("√")] }
}

function matrix(rows: MathNode[][], environment: MatrixEnvironment): MathNode {
  const aligned = ["aligned", "align", "gathered", "gather"].includes(environment)
  const body: MathNode[] = []
  rows.forEach((row, index) => {
    if (index > 0) body.push({ type: "symbol", value: ";", role: "punctuation" }, { type: "space", width: 1 })
    row.forEach((cell, column) => {
      if (column > 0 && !aligned)
        body.push({ type: "symbol", value: ",", role: "punctuation" }, { type: "space", width: 1 })
      const value = linear(cell)
      // Aligned cells are one row split at `&`: their atoms space across the split.
      if (value.type === "row" && aligned) body.push(...value.body)
      else body.push(value)
    })
  })
  const delimiters: Partial<Record<MatrixEnvironment, [string, string]>> = {
    pmatrix: ["(", ")"],
    bmatrix: ["[", "]"],
    Bmatrix: ["{", "}"],
    vmatrix: ["│", "│"],
    Vmatrix: ["║", "║"],
    cases: ["{", ""],
  }
  const pair = delimiters[environment]
  const content: MathNode = { type: "row", body }
  return pair ? { type: "delimited", left: pair[0], body: content, right: pair[1] } : content
}

/** `node` in parentheses when it is several atoms, so `/`, `^` and `√` take all of it. */
function group(node: MathNode): MathNode {
  const several =
    node.type === "row"
      ? node.body.filter((child) => child.type !== "space").length > 1
      : (node.type === "variant" || node.type === "color") && node.body.type === "row"
  return several ? { type: "delimited", left: "(", body: node, right: ")" } : node
}

function symbol(value: string): MathNode {
  return { type: "symbol", value, role: "ordinary" }
}

function marked(node: MathNode, combining: string): MathNode | undefined {
  const marks = (text: string) =>
    Array.from(graphemeSegmenter.segment(text), ({ segment }) => segment + combining).join("")
  switch (node.type) {
    case "symbol":
    case "text":
      return { ...node, value: marks(node.value) }
    case "row": {
      const body = node.body.map((child) => marked(child, combining))
      return body.every((child) => child !== undefined) ? { type: "row", body: body as MathNode[] } : undefined
    }
    case "variant":
    case "color": {
      const body = marked(node.body, combining)
      return body && { ...node, body }
    }
    default:
      return undefined
  }
}

/** The combining mark of `accent`: a macron over one grapheme, an overline over several. */
function mark(accent: AccentKind, body: MathNode) {
  switch (accent) {
    case "hat":
    case "widehat":
      return "\u0302"
    case "bar":
      return body.type === "symbol" && [...graphemeSegmenter.segment(body.value)].length === 1 ? "\u0304" : "\u0305"
    case "overline":
      return "\u0305"
    case "underline":
      return "\u0332"
    case "vec":
      return "\u20d7"
    case "tilde":
      return "\u0303"
    case "dot":
      return "\u0307"
    case "ddot":
      return "\u0308"
  }
}

function spacing(accent: AccentKind) {
  switch (accent) {
    case "hat":
    case "widehat":
      return "^"
    case "bar":
    case "overline":
      return "‾"
    case "underline":
      return "_"
    case "vec":
      return "→"
    case "tilde":
      return "~"
    case "dot":
      return "˙"
    case "ddot":
      return "¨"
  }
}
