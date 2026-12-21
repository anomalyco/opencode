// Static wasm-bindgen `./snippets/**/*.js` ES module inliner for `scripts/web-page.mjs`.
// Pure Node >= 18 ESM with zero external dependencies; reuses `web-minify.mjs`'s token scanner.
import { posix } from "node:path"
import { CONTINUES_EXPR, CTX, NO_ASI_AFTER, scanJs } from "./web-minify.mjs"

const SNIPPET_VERSION_RE = /\?v=[0-9a-f]{12}$/
const SNIPPET_PREFIX = "__wbg_snip_"
const MEMBER_START = new Set(["{", ";", ",", "}", "static", "get", "set"])

const isCloserTok = (tok) =>
  tok.text === ")" || tok.text === "]" || tok.text === "}" || (tok.kind === "tpl" && tok.text.charCodeAt(0) === 125)
const continuesExpr = (tok) => CONTINUES_EXPR.has(tok.text) || (tok.kind === "tpl" && tok.text.charCodeAt(0) === 96)
const isMethodName = (prev) =>
  prev !== null && (prev.kind === "ident" || prev.kind === "private" || prev.kind === "str" || prev.kind === "num" || prev.text === "]")
const makeFrame = (ternary, props = {}) => ({
  isClass: false,
  isObj: false,
  isFn: false,
  isFnParams: false,
  isAsyncFn: false,
  isAsyncArrow: false,
  wasAsyncBracket: false,
  ternary,
  ...props,
})

function isExprPos(code, idx, parent) {
  if (!parent || (!parent.isObj && !parent.isClass)) return true
  const before = code[idx - 1]
  if (!before || MEMBER_START.has(before.text)) return false
  return !(code[idx].ws === 2 && !NO_ASI_AFTER.has(before.text))
}

function tokenize(src) {
  const code = []
  let lastEnd = 0
  let lastText = ""
  let lastKind = ""
  let pendingNl = false
  let ok = false
  try {
    ok = scanJs(src, (kind, text, start, end, ws, depth, afterDot, openCtx) => {
      lastEnd = end
      lastText = text
      lastKind = kind
      if (kind === "comment") {
        if (ws === 2 || openCtx === 1) pendingNl = true
        return
      }
      if (kind === "linecomment") {
        pendingNl = true
        return
      }
      code.push({ kind, text, start, end, ws: pendingNl ? 2 : ws, depth, afterDot, openCtx })
      pendingNl = false
    })
  } catch {
    return null
  }
  return ok ? { code, lastEnd, lastText, lastKind } : null
}

function applyEdits(src, edits, end = src.length) {
  if (edits.length === 0) return src.slice(0, end)
  const parts = []
  let cursor = 0
  for (const edit of edits) {
    parts.push(src.slice(cursor, edit.start), edit.text)
    cursor = edit.end
  }
  parts.push(src.slice(cursor, end))
  return parts.join("")
}

function parseSnippetSpec(strTok) {
  const raw = strTok.text.slice(1, -1)
  if (raw.includes("\\")) return { exact: null, blocked: null }
  const clean = raw.replace(SNIPPET_VERSION_RE, "")
  const base = clean.split(/[?#]/, 1)[0]
  if (!base.startsWith("./snippets/")) return { exact: null, blocked: null }
  const normalized = posix.normalize(base)
  const blocked = normalized.startsWith("snippets/") && normalized.endsWith(".js") ? normalized : null
  if (clean.includes("?") || clean.includes("#") || !clean.endsWith(".js")) return { exact: null, blocked }
  const rel = clean.slice(2)
  const valid = rel.split("/").every((seg) => seg && seg !== "." && seg !== "..")
  return { exact: valid ? rel : null, blocked: valid ? rel : blocked }
}

// Rejects any snippet containing `import` / `import.meta`, top-level `await` (including inside
// top-level blocks, class fields, and sync functions/methods), or top-level `return`.
function hasOnlySafeScopes(code) {
  const frames = []
  const scopes = [false] // top-of-stack: whether the enclosing function/arrow scope is `async`
  const arrows = [] // active expression-bodied arrows: { depth, ternary }
  const classDepths = []
  let ternary = 0
  let pendingFn = null // { isAsync }
  let pendingAsyncMethod = 0 // 0 = none, 1 = saw `async` / `*`, 2 = saw method name / `]`
  let pendingAsyncArrowIdent = false
  let prevArrowAsync = false
  let lastParen = null
  let prev = null

  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    const next = code[i + 1]
    const prevWasNl = tok.ws === 2
    if (prev && prevWasNl) {
      pendingAsyncArrowIdent = false
      if (prev.text === "async") pendingAsyncMethod = 0
    }

    const closer = isCloserTok(tok)
    while (arrows.length > 0) {
      const top = arrows[arrows.length - 1]
      const endByTok = tok.text === "," || tok.text === ";" || (tok.text === ":" && ternary === top.ternary)
      const endByAsi = !closer && prev !== null && prevWasNl && !NO_ASI_AFTER.has(prev.text) && !continuesExpr(tok)
      if (tok.depth < top.depth || (tok.depth === top.depth && (endByTok || endByAsi))) {
        arrows.pop()
        scopes.pop()
        continue
      }
      break
    }

    if (prev?.text === "=>" && tok.text !== "{") {
      arrows.push({ depth: tok.depth, ternary })
      scopes.push(prevArrowAsync)
      prevArrowAsync = false
    }

    const parent = frames[frames.length - 1]
    const inMemberHost = parent !== undefined && (parent.isObj || parent.isClass)

    if (tok.kind === "ident" && !tok.afterDot) {
      if (tok.text === "import") return false
      const isPropOrMethod = inMemberHost && (next?.text === ":" || (next?.text === "(" && !isExprPos(code, i, parent)))
      if (tok.text === "await" && !isPropOrMethod && !scopes[scopes.length - 1]) return false
      if (tok.text === "return" && !isPropOrMethod && scopes.length === 1) return false
    }

    if (tok.text === "?") ternary++
    else if (tok.text === ":" && ternary > 0) ternary--

    if (tok.text === "(") {
      const isAsyncArrow =
        prev?.kind === "ident" && prev.text === "async" && !prev.afterDot && !prevWasNl && isExprPos(code, i - 1, parent)
      const isFnParams = pendingFn !== null || pendingAsyncMethod === 2 || (inMemberHost && isMethodName(prev))
      frames.push(makeFrame(ternary, { isFnParams, isAsyncFn: pendingFn ? pendingFn.isAsync : pendingAsyncMethod === 2, isAsyncArrow }))
      ternary = 0
      pendingFn = null
      pendingAsyncMethod = 0
      pendingAsyncArrowIdent = false
      lastParen = null
      prev = tok
      continue
    }

    if (tok.text === "[") {
      frames.push(makeFrame(ternary, { wasAsyncBracket: pendingAsyncMethod === 1 }))
      ternary = 0
      pendingAsyncMethod = 0
      lastParen = null
      prev = tok
      continue
    }

    if (tok.text === "{") {
      const isClass = classDepths.length > 0 && classDepths[classDepths.length - 1] === tok.depth
      if (isClass) classDepths.pop()
      const isArrowBody = prev?.text === "=>"
      const isFnBody = isArrowBody || (prev?.text === ")" && lastParen?.isFnParams === true)
      if (isFnBody) scopes.push(isArrowBody ? prevArrowAsync : lastParen.isAsyncFn)
      frames.push(makeFrame(ternary, { isClass, isObj: !isClass && !isFnBody && tok.openCtx === CTX.BRACE_OBJ, isFn: isFnBody }))
      ternary = 0
      prevArrowAsync = false
      pendingFn = null
      pendingAsyncMethod = 0
      pendingAsyncArrowIdent = false
      lastParen = null
      prev = tok
      continue
    }

    if (tok.kind === "tpl") {
      if (tok.text.charCodeAt(0) === 125) ternary = frames.pop()?.ternary ?? 0
      if (tok.text.endsWith("${")) {
        frames.push(makeFrame(ternary))
        ternary = 0
      }
      lastParen = null
      prev = tok
      continue
    }

    if (closer) {
      const closed = frames.pop()
      ternary = closed ? closed.ternary : 0
      if (closed?.isFn) scopes.pop()
      while (classDepths.length > 0 && classDepths[classDepths.length - 1] > tok.depth) classDepths.pop()
      lastParen = tok.text === ")" && closed ? closed : null
      pendingAsyncMethod = tok.text === "]" && closed?.wasAsyncBracket === true ? 2 : 0
      pendingAsyncArrowIdent = false
      prev = tok
      continue
    }

    if (tok.text === "=>") {
      prevArrowAsync = !prevWasNl && (pendingAsyncArrowIdent || (prev?.text === ")" && lastParen?.isAsyncArrow === true))
      pendingAsyncArrowIdent = false
      pendingAsyncMethod = 0
      lastParen = null
      prev = tok
      continue
    }

    const prevWasAsync = prev?.kind === "ident" && prev.text === "async" && !prev.afterDot && !prevWasNl
    if (tok.text === ";") {
      while (classDepths.length > 0 && classDepths[classDepths.length - 1] === tok.depth) classDepths.pop()
      pendingFn = null
      pendingAsyncMethod = 0
      pendingAsyncArrowIdent = false
    } else if (tok.kind === "ident" && !tok.afterDot && tok.text === "class" && pendingAsyncMethod !== 1) {
      classDepths.push(tok.depth)
      pendingFn = null
      pendingAsyncMethod = 0
    } else if (tok.kind === "ident" && !tok.afterDot && tok.text === "function" && pendingAsyncMethod !== 1 && (!inMemberHost || isExprPos(code, i, parent))) {
      pendingFn = { isAsync: prevWasAsync }
      pendingAsyncMethod = 0
    } else if (tok.kind === "ident" && !tok.afterDot && tok.text === "async" && pendingAsyncMethod !== 1) {
      pendingAsyncMethod =
        inMemberHost && !isExprPos(code, i, parent) && next?.text !== "(" && next?.text !== ":" && next?.text !== "," && next?.text !== "}" && next?.ws !== 2 ? 1 : 0
      pendingAsyncArrowIdent = false
    } else if (tok.text === "*" && (pendingAsyncMethod === 1 || pendingFn !== null)) {
      // keep generator prefix across `async *method()` and `function* gen()`
    } else if (pendingAsyncMethod === 1 && (tok.kind === "ident" || tok.kind === "private" || tok.kind === "str" || tok.kind === "num")) {
      pendingAsyncMethod = 2
      pendingAsyncArrowIdent = prevWasAsync && tok.kind === "ident"
    } else if (tok.kind === "ident" && !tok.afterDot && prevWasAsync) {
      pendingAsyncArrowIdent = true
      pendingAsyncMethod = 0
    } else if (pendingFn === null) {
      pendingAsyncArrowIdent = false
      pendingAsyncMethod = 0
    }

    lastParen = null
    prev = tok
  }
  return true
}

// Rewrites an ES module snippet into a local-binding IIFE expression and its export set, or null
// on any unsupported construct (`export default`, `export *`, `export ... from`, destructuring
// `export`, duplicate exports, `import`, top-level `await`/`return`, or malformed syntax).
function transformSnippet(src) {
  const parsed = tokenize(src)
  if (!parsed || !hasOnlySafeScopes(parsed.code)) return null
  const { code, lastEnd, lastText, lastKind } = parsed
  const exports = new Map() // exportedName -> { local, live }
  const edits = []
  const addExport = (exported, local, live) => {
    if (exported === "__proto__" || local === "__proto__" || exports.has(exported)) return false
    exports.set(exported, { local, live })
    return true
  }
  const removeKeyword = (kw, nextTok) => {
    const gap = src.slice(kw.end, nextTok.start)
    edits.push({ start: kw.start, end: gap.includes("//") || gap.includes("/*") ? kw.end : nextTok.start, text: "" })
  }

  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    if (tok.depth !== 0 || tok.kind !== "ident" || tok.text !== "export" || tok.afterDot) continue
    const next = code[i + 1]
    if (!next) return null

    if (next.kind === "ident" && (next.text === "function" || next.text === "class" || next.text === "async")) {
      let p = i + 2
      if (next.text === "async") {
        if (code[p]?.kind !== "ident" || code[p].text !== "function" || code[p].ws === 2) return null
        p++
      }
      if ((next.text === "function" || next.text === "async") && code[p]?.text === "*") p++
      const name = code[p]
      if (!name || name.kind !== "ident" || !addExport(name.text, name.text, false)) return null
      removeKeyword(tok, next)
      i = p
      continue
    }

    if (next.kind === "ident" && (next.text === "const" || next.text === "let" || next.text === "var")) {
      const live = next.text !== "const"
      let p = i + 2
      while (true) {
        const name = code[p]
        if (!name || name.kind !== "ident" || !addExport(name.text, name.text, live)) return null // rejects destructuring
        p++
        if (code[p]?.text === "=") {
          p++
          const initStart = p
          while (p < code.length) {
            const cur = code[p]
            if (cur.depth === 0) {
              if (cur.text === ";" || cur.text === ",") break
              if (!isCloserTok(cur) && p > initStart && cur.ws === 2 && !NO_ASI_AFTER.has(code[p - 1].text) && !continuesExpr(cur)) break
            }
            p++
          }
          if (p === initStart) return null
        } else if (!live) {
          return null
        }
        if (code[p]?.depth === 0 && code[p].text === ",") {
          if (++p >= code.length) return null
          continue
        }
        break
      }
      removeKeyword(tok, next)
      i = p - 1
      continue
    }

    if (next.text === "{") {
      let p = i + 2
      while (p < code.length && code[p].text !== "}") {
        const local = code[p]
        if (local.kind !== "ident") return null
        p++
        let exported = local
        if (code[p]?.kind === "ident" && code[p].text === "as") {
          exported = code[p + 1]
          if (!exported || exported.kind !== "ident") return null
          p += 2
        }
        if (!addExport(exported.text, local.text, true)) return null
        if (code[p]?.text === ",") { p++; continue }
        if (code[p]?.text !== "}") return null
      }
      if (code[p]?.text !== "}") return null
      if (code[p + 1]?.kind === "ident" && code[p + 1].text === "from") return null
      const hasSemi = code[p + 1]?.text === ";"
      edits.push({ start: tok.start, end: (hasSemi ? code[p + 1] : code[p]).end, text: "" })
      i = hasSemi ? p + 1 : p
      continue
    }

    return null // rejects `export default`, `export *`, etc.
  }

  const body = applyEdits(src, edits, lastEnd).trimEnd()
  const props = [...exports.entries()].map(([exported, entry]) =>
    entry.live ? `get ${exported}(){return ${entry.local}}` : exported === entry.local ? exported : `${exported}:${entry.local}`,
  )
  const sep = !body ? "" : lastKind === "linecomment" ? "\n" : body.endsWith(";") || lastText === ";" ? "" : ";"
  return { code: `(()=>{${body}${sep}return{${props.join(",")}}})()`, exports: new Set(exports.keys()) }
}

const hasImportAttr = (code, afterIdx) => {
  const after = code[afterIdx]
  return after?.kind === "ident" && (after.text === "with" || after.text === "assert") && after.ws !== 2 && code[afterIdx + 1]?.text === "{"
}

function collectSnippetImports(code) {
  let nextId = 0
  const imports = []
  const blocked = new Set()
  const matchedSpecIndices = new Set()

  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    if (tok.kind === "ident" && tok.text.startsWith(SNIPPET_PREFIX)) {
      const n = Number(tok.text.slice(SNIPPET_PREFIX.length))
      if (Number.isInteger(n) && n >= nextId) nextId = n + 1
    }
    if (tok.depth !== 0 || tok.kind !== "ident" || tok.text !== "import" || tok.afterDot) continue
    const next = code[i + 1]
    if (!next || next.text === "(" || next.text === ".") continue

    if (next.text === "{") {
      let p = i + 2
      const specifiers = []
      let valid = true
      while (p < code.length && code[p].text !== "}") {
        const imported = code[p]
        if (imported.kind !== "ident" || imported.text === "__proto__") { valid = false; break }
        p++
        let local = imported
        if (code[p]?.kind === "ident" && code[p].text === "as") {
          local = code[p + 1]
          if (!local || local.kind !== "ident") { valid = false; break }
          p += 2
        }
        specifiers.push({ imported: imported.text, local: local.text })
        if (code[p]?.text === ",") { p++; continue }
        if (code[p]?.text !== "}") { valid = false; break }
      }
      if (!valid || code[p]?.text !== "}" || code[p + 1]?.kind !== "ident" || code[p + 1].text !== "from" || code[p + 2]?.kind !== "str") continue
      const specIdx = p + 2
      const spec = parseSnippetSpec(code[specIdx])
      if (!spec.exact || hasImportAttr(code, specIdx + 1)) { if (spec.blocked) blocked.add(spec.blocked); continue }
      matchedSpecIndices.add(specIdx)
      const after = code[specIdx + 1]
      imports.push({ kind: "named", rel: spec.exact, specifiers, start: tok.start, end: after?.text === ";" ? after.end : code[specIdx].end })
      continue
    }

    if (
      next.text === "*" &&
      code[i + 2]?.kind === "ident" && code[i + 2].text === "as" &&
      code[i + 3]?.kind === "ident" &&
      code[i + 4]?.kind === "ident" && code[i + 4].text === "from" &&
      code[i + 5]?.kind === "str"
    ) {
      const specIdx = i + 5
      const spec = parseSnippetSpec(code[specIdx])
      if (!spec.exact || hasImportAttr(code, specIdx + 1)) { if (spec.blocked) blocked.add(spec.blocked); continue }
      matchedSpecIndices.add(specIdx)
      const after = code[specIdx + 1]
      imports.push({ kind: "ns", rel: spec.exact, local: code[i + 3].text, start: tok.start, end: after?.text === ";" ? after.end : code[specIdx].end })
    }
  }

  // Block any snippet still referenced elsewhere in `app.js` (dynamic `import()`, default/side-effect
  // imports, `export ... from`, or string URLs) so module identity is never split.
  for (let i = 0; i < code.length; i++) {
    if (matchedSpecIndices.has(i) || code[i].kind !== "str") continue
    const spec = parseSnippetSpec(code[i])
    if (spec.blocked) blocked.add(spec.blocked)
  }

  return { nextId, imports, blocked }
}

// Inlines static `./snippets/...js` named and namespace imports in `appJs` into lexically isolated
// IIFEs, bailing out cleanly to external files for any unsupported or cross-referenced snippet.
export function inlineSnippets(appJs, snippetJs) {
  if (snippetJs.size === 0) return { code: appJs, inlined: new Set() }
  const parsed = tokenize(appJs)
  if (!parsed) return { code: appJs, inlined: new Set() }
  const collected = collectSnippetImports(parsed.code)
  const { imports, blocked } = collected
  let nextId = collected.nextId

  const transformed = new Map()
  const referenced = new Set()
  for (const imp of imports) {
    referenced.add(imp.rel)
    if (blocked.has(imp.rel)) continue
    let entry = transformed.get(imp.rel)
    if (entry === undefined) {
      const content = snippetJs.get(imp.rel)
      entry = content === undefined ? null : transformSnippet(content)
      transformed.set(imp.rel, entry)
    }
    if (!entry || (imp.kind === "named" && imp.specifiers.some((s) => !entry.exports.has(s.imported)))) {
      blocked.add(imp.rel)
    }
  }

  // Keep any snippet referenced by an un-inlined or bailed-out snippet on disk as well.
  const pending = [...snippetJs.keys()].filter((rel) => blocked.has(rel) || !referenced.has(rel))
  const scannedExternal = new Set(pending)
  while (pending.length > 0) {
    const ext = pending.pop()
    const parsedExt = tokenize(snippetJs.get(ext))
    if (!parsedExt) continue
    const baseDir = posix.dirname(ext)
    for (const tok of parsedExt.code) {
      if (tok.kind !== "str") continue
      const inner = tok.text.slice(1, -1)
      if (inner.includes("\\")) continue
      const raw = inner.split(/[?#]/, 1)[0]
      if (!raw.startsWith("./") && !raw.startsWith("../")) continue
      const target = posix.normalize(posix.join(baseDir, raw))
      if (snippetJs.has(target) && !blocked.has(target)) {
        blocked.add(target)
        if (!scannedExternal.has(target)) {
          scannedExternal.add(target)
          pending.push(target)
        }
      }
    }
  }

  const inlined = new Set()
  const boundVar = new Map()
  const edits = []
  for (const imp of imports) {
    if (blocked.has(imp.rel)) continue
    let varName = boundVar.get(imp.rel)
    let text = ""
    if (!varName) {
      varName = `${SNIPPET_PREFIX}${nextId++}`
      boundVar.set(imp.rel, varName)
      text = `const ${varName}=${transformed.get(imp.rel).code};`
      inlined.add(imp.rel)
    }
    if (imp.kind === "ns") {
      text += `const ${imp.local}=${varName};`
    } else if (imp.specifiers.length > 0) {
      const bindings = imp.specifiers.map((s) => (s.imported === s.local ? s.local : `${s.imported}:${s.local}`)).join(",")
      text += `const{${bindings}}=${varName};`
    }
    edits.push({ start: imp.start, end: imp.end, text })
  }

  return { code: applyEdits(appJs, edits), inlined }
}
