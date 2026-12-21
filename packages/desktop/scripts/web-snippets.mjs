// Static wasm-bindgen `./snippets/**/*.js` ES module inliner and token-aware import version
// stamper for `scripts/web-page.mjs`. Pure Node >= 18 ESM with zero external dependencies.
//
// Soundness rule: every safety check fails closed to leaving the snippet external. Syntax,
// strict-mode rules, top-level `return`, and non-async `await` are checked by the host JS engine's
// own `node:vm` `Script` parser; scope isolation compares snippet identifiers against direct
// top-level declarations only (no hand-rolled nested scope parser).
import { posix } from "node:path"
import { Script } from "node:vm"
import { CONTINUES_EXPR, CTX, NO_ASI_AFTER, scanJs } from "./web-minify.mjs"

const SNIPPET_VERSION_RE = /\?v=[0-9a-f]{12}$/
const SNIPPET_PREFIX = "__wbg_snip_"
const ASSIGN_OPS = new Set("= += -= *= /= %= **= <<= >>= >>>= &= |= ^= &&= ||= ??=".split(" "))
const REGEX_KW = new Set(
  "await case debugger default delete do else extends in instanceof new of return throw typeof void yield".split(" "),
)
const CTRL_KW = new Set(["if", "while", "for", "with", "switch", "catch"])

const isOpenerTok = (tok) =>
  tok.text === "(" || tok.text === "[" || tok.text === "{" || (tok.kind === "tpl" && tok.text.endsWith("${"))
const isCloserTok = (tok) =>
  tok.text === ")" || tok.text === "]" || tok.text === "}" || (tok.kind === "tpl" && tok.text.charCodeAt(0) === 125)
const isPlainTpl = (tok) => tok?.kind === "tpl" && tok.text.startsWith("`") && tok.text.endsWith("`")
const continuesExpr = (tok) => CONTINUES_EXPR.has(tok.text) || (tok.kind === "tpl" && tok.text.charCodeAt(0) === 96)

function templateChunk(tok) {
  const start = tok.text.charCodeAt(0) === 96 || tok.text.charCodeAt(0) === 125 ? 1 : 0
  const end = tok.text.endsWith("${") ? tok.text.length - 2 : tok.text.endsWith("`") ? tok.text.length - 1 : tok.text.length
  return tok.text.slice(start, end)
}

function tokenize(src) {
  const code = []
  let lastEnd = 0
  let lastKind = ""
  let pendingNl = false
  let ok = false
  try {
    ok = scanJs(src, (kind, text, start, end, ws, depth, afterDot, openCtx) => {
      lastEnd = end
      lastKind = kind
      if (kind === "comment") { if (ws === 2 || openCtx === 1) pendingNl = true; return }
      if (kind === "linecomment") { pendingNl = true; return }
      code.push({ kind, text, start, end, ws: pendingNl ? 2 : ws, depth, afterDot, openCtx })
      pendingNl = false
    })
  } catch {
    return null
  }
  return ok ? { code, lastEnd, lastKind } : null
}

function buildMatchClose(code) {
  const match = new Int32Array(code.length).fill(-1)
  const stack = []
  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    if (tok.kind === "tpl") {
      if (tok.text.charCodeAt(0) === 125 && stack.length > 0) match[stack.pop()] = i
      if (tok.text.endsWith("${")) stack.push(i)
    } else if (tok.text === "(" || tok.text === "[" || tok.text === "{") {
      stack.push(i)
    } else if ((tok.text === ")" || tok.text === "]" || tok.text === "}") && stack.length > 0) {
      match[stack.pop()] = i
    }
  }
  return match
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

function parseSnippetSpecRaw(raw) {
  if (raw.includes("\\")) return { exact: null, blocked: null, escaped: raw.includes("snippets") }
  const clean = raw.replace(SNIPPET_VERSION_RE, "")
  const base = clean.split(/[?#]/, 1)[0]
  if (!base.startsWith("./")) return { exact: null, blocked: null, escaped: false }
  const normalized = posix.normalize(base)
  const blocked = normalized.startsWith("snippets/") && normalized.endsWith(".js") ? normalized : null
  if (!base.startsWith("./snippets/") || clean.includes("?") || clean.includes("#") || !clean.endsWith(".js")) {
    return { exact: null, blocked, escaped: false }
  }
  const rel = clean.slice(2)
  const valid = rel.split("/").every((seg) => seg && seg !== "." && seg !== "..")
  return { exact: valid ? rel : null, blocked: valid ? rel : blocked, escaped: false }
}

const parseSnippetSpec = (tok) => parseSnippetSpecRaw(tok.kind === "str" ? tok.text.slice(1, -1) : templateChunk(tok))

function blockRawSnippetRef(raw, snippetJs, blocked, baseDir = null) {
  if (baseDir === null) {
    const spec = parseSnippetSpecRaw(raw)
    if (spec.escaped) return true
    if (spec.blocked) blocked.add(spec.blocked)
    const idx = raw.indexOf("snippets/")
    if (idx !== -1) {
      const frag = raw.slice(idx).split(/[?#]/, 1)[0]
      for (const rel of snippetJs.keys()) if (rel.startsWith(frag) || frag.includes(rel)) blocked.add(rel)
    }
    return false
  }
  if (raw.includes("\\")) return raw.includes("snippets")
  const base = raw.split(/[?#]/, 1)[0]
  if (base.startsWith("./") || base.startsWith("../")) {
    const target = posix.normalize(posix.join(baseDir, base))
    const prefix = base.endsWith("/") && !target.endsWith("/") ? `${target}/` : target
    if (snippetJs.has(target)) blocked.add(target)
    if (base.endsWith("/")) for (const rel of snippetJs.keys()) if (rel.startsWith(prefix)) blocked.add(rel)
  }
  const idx = base.indexOf("snippets/")
  if (idx !== -1) {
    const frag = base.slice(idx)
    for (const rel of snippetJs.keys()) if (rel.startsWith(frag) || frag.includes(rel)) blocked.add(rel)
  }
  return false
}

// Scans a token list for non-inlined string/template references and dynamic `import(...)` calls.
// Returns `true` if inlining must bail out completely (e.g., non-literal dynamic `import(expr)`).
function scanDynamicAndLiteralRefs(code, match, snippetJs, blocked, matchedSpecIndices = null, baseDir = null) {
  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    if (tok.kind === "ident" && tok.text === "import" && !tok.afterDot && code[i + 1]?.text === "(") {
      const arg = code[i + 2]
      const after = code[i + 3]
      const isLiteralArg = (arg?.kind === "str" || isPlainTpl(arg)) && (after?.text === ")" || after?.text === ",")
      if (!isLiteralArg) return true
      const raw = arg.kind === "str" ? arg.text.slice(1, -1) : templateChunk(arg)
      if (raw.includes("\\") || blockRawSnippetRef(raw, snippetJs, blocked, baseDir)) return true
      continue
    }
    if (matchedSpecIndices?.has(i)) continue
    if (tok.kind === "str") {
      if (blockRawSnippetRef(tok.text.slice(1, -1), snippetJs, blocked, baseDir)) return true
    } else if (tok.kind === "tpl") {
      if (blockRawSnippetRef(templateChunk(tok), snippetJs, blocked, baseDir)) return true
    }
  }
  return false
}

function skipExpr(code, match, p, baseDepth) {
  const start = p
  while (p < code.length) {
    const cur = code[p]
    if (cur.depth === baseDepth) {
      if (cur.text === "," || cur.text === ";") break
      if (isCloserTok(cur) && !isOpenerTok(cur)) break
      if (p > start && cur.ws === 2 && !NO_ASI_AFTER.has(code[p - 1].text) && !continuesExpr(cur)) break
    } else if (cur.depth < baseDepth) {
      break
    }
    const close = isOpenerTok(cur) ? match[p] : -1
    p = close > p ? close + 1 : p + 1
  }
  return p
}

// Collects binding identifiers from a pattern for `app.js` top-level `appForbidden` collection.
function collectPattern(code, match, p, end, out) {
  if (p >= end) return p
  if (code[p].text === "...") p++
  if (p >= end) return p
  const tok = code[p]
  if (tok.kind === "ident") { out.add(tok.text); return p + 1 }
  if (tok.text === "[" || tok.text === "{") {
    const close = match[p]
    if (close === -1 || close >= end) return end
    let q = p + 1
    while (q < close) {
      if (code[q].text === ",") { q++; continue }
      if (tok.text === "{" && code[q].text === "[") {
        const kc = match[q]
        if (kc === -1 || kc >= close) break
        q = kc + 1
        if (q < close && code[q].text === ":") q = collectPattern(code, match, q + 1, close, out)
      } else if (tok.text === "{" && (code[q].kind === "ident" || code[q].kind === "str" || code[q].kind === "num") && code[q + 1]?.text === ":") {
        q = collectPattern(code, match, q + 2, close, out)
      } else {
        q = collectPattern(code, match, q, close, out)
      }
      if (q < close && code[q].text === "=") q = skipExpr(code, match, q + 1, tok.depth + 1)
      if (q < close && code[q].text === ",") q++
    }
    return close + 1
  }
  return p + 1
}

function isStmtStart(code, i, allowExportDefault) {
  let prev = i > 0 ? code[i - 1] : null
  let cur = code[i]
  if (prev?.kind === "ident" && prev.text === "async" && !prev.afterDot && cur.text === "function") {
    cur = prev
    prev = i > 1 ? code[i - 2] : null
  }
  if (prev === null || prev.text === "export" || prev.text === "{" || prev.text === "}" || prev.text === ";") return true
  if (allowExportDefault && prev.kind === "ident" && prev.text === "default" && !prev.afterDot) return true
  return cur.ws === 2 && !NO_ASI_AFTER.has(prev.text)
}

// Collects ONLY direct top-level (`depth === 0`) simple `const`/`let`/`var`/`function`/`class`
// declarations (no parameters, no nested scopes, no catch clauses, no destructuring).
// Also returns the `start` offsets of top-level `function`/`class` identifier tokens.
function collectTopDeclared(code, match) {
  const kinds = new Map()
  const declOffsets = new Set()
  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    if (tok.depth !== 0 || tok.kind !== "ident" || tok.afterDot) continue
    if (tok.text === "const" || tok.text === "let" || tok.text === "var") {
      let p = i + 1
      while (p < code.length) {
        if (code[p].kind === "ident") {
          if (!kinds.has(code[p].text)) kinds.set(code[p].text, tok.text)
          p++
        } else {
          const close = isOpenerTok(code[p]) ? match[p] : -1
          p = close > p ? close + 1 : p + 1
        }
        if (code[p]?.depth === 0 && code[p].text === "=") p = skipExpr(code, match, p + 1, 0)
        if (code[p]?.depth === 0 && code[p].text === ",") { p++; continue }
        break
      }
      i = p - 1
    } else if (tok.text === "function" && isStmtStart(code, i, false)) {
      const ni = code[i + 1]?.text === "*" ? i + 2 : i + 1
      if (code[ni]?.kind === "ident") {
        if (!kinds.has(code[ni].text)) kinds.set(code[ni].text, "function")
        declOffsets.add(code[ni].start)
      }
    } else if (tok.text === "class" && isStmtStart(code, i, false) && code[i + 1]?.kind === "ident") {
      if (!kinds.has(code[i + 1].text)) kinds.set(code[i + 1].text, "class")
      declOffsets.add(code[i + 1].start)
    }
  }
  return { kinds, declOffsets }
}

// Collects all top-level bindings declared in `app.js` (including destructuring, `export default`,
// and `var` hoisted out of non-function blocks). Import locals are added by `collectSnippetImports`.
function collectAppTopDecls(code, match) {
  const out = new Set()
  const parenHead = new Int32Array(code.length).fill(-1)
  for (let i = 0; i < code.length; i++) if (code[i].text === "(" && match[i] !== -1) parenHead[match[i]] = i
  const readVarList = (p, depth) => {
    while (p < code.length) {
      p = collectPattern(code, match, p, code.length, out)
      if (code[p]?.depth === depth && code[p].text === "=") p = skipExpr(code, match, p + 1, depth)
      if (code[p]?.depth === depth && code[p].text === ",") { p++; continue }
      break
    }
    return p
  }
  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    const prev = i > 0 ? code[i - 1] : null
    if (tok.text === "{" && match[i] !== -1) {
      const openP = prev?.text === ")" ? parenHead[i - 1] : -1
      const beforeP = openP > 0 ? code[openP - 1] : null
      const isCtrl = beforeP && (CTRL_KW.has(beforeP.text) || (beforeP.text === "await" && openP > 1 && code[openP - 2]?.text === "for"))
      if (prev?.text === "=>" || (openP !== -1 && !isCtrl && prev.ws !== 2 && tok.openCtx !== CTX.BRACE_OBJ)) {
        i = match[i]
        continue
      }
    }
    if (tok.kind !== "ident" || tok.afterDot) continue
    if (tok.depth === 0 && (tok.text === "const" || tok.text === "let" || tok.text === "var")) {
      i = readVarList(i + 1, 0) - 1
    } else if (tok.depth > 0 && tok.text === "var") {
      i = readVarList(i + 1, tok.depth) - 1
    } else if (tok.depth === 0 && tok.text === "function" && isStmtStart(code, i, true)) {
      const ni = code[i + 1]?.text === "*" ? i + 2 : i + 1
      if (code[ni]?.kind === "ident") out.add(code[ni].text)
    } else if (tok.depth === 0 && tok.text === "class" && isStmtStart(code, i, true) && code[i + 1]?.kind === "ident") {
      out.add(code[i + 1].text)
    }
  }
  return out
}

// Walks `code` tracking only delimiter nesting and ternary depth so callers can skip unambiguous
// object-literal property keys (`{ k: ... }` / `, k: ...` inside `CTX.BRACE_OBJ` at ternary 0).
function walkTokens(code, fn) {
  const openStack = []
  const braceStack = []
  const ternaryStack = [0]
  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    const prev = i > 0 ? code[i - 1] : null
    const next = code[i + 1]
    if (tok.kind === "tpl" && tok.text.charCodeAt(0) === 125) {
      openStack.pop(); braceStack.pop()
      if (ternaryStack.length > 1) ternaryStack.pop()
    } else if (tok.text === ")" || tok.text === "]" || tok.text === "}") {
      openStack.pop(); braceStack.pop()
      if (ternaryStack.length > 1) ternaryStack.pop()
    }
    const isObjKey =
      tok.kind === "ident" &&
      !tok.afterDot &&
      braceStack[braceStack.length - 1] === CTX.BRACE_OBJ &&
      ternaryStack[ternaryStack.length - 1] === 0 &&
      (prev?.text === "{" || prev?.text === ",") &&
      next?.text === ":"
    fn(tok, i, prev, next, openStack, isObjKey)
    if (tok.text === "?") ternaryStack[ternaryStack.length - 1]++
    else if (tok.text === ":" && ternaryStack[ternaryStack.length - 1] > 0) ternaryStack[ternaryStack.length - 1]--
    if (tok.text === "(" || tok.text === "[" || tok.text === "{") {
      openStack.push(i)
      braceStack.push(tok.text === "{" ? tok.openCtx : -1)
      ternaryStack.push(0)
    } else if (tok.kind === "tpl" && tok.text.endsWith("${")) {
      openStack.push(i)
      braceStack.push(-1)
      ternaryStack.push(0)
    }
  }
}

function isInForInOfHeader(code, match, openIdx, i) {
  const prev = openIdx > 0 ? code[openIdx - 1] : null
  const isFor = prev?.kind === "ident" && !prev.afterDot && (prev.text === "for" || (prev.text === "await" && openIdx > 1 && code[openIdx - 2]?.text === "for"))
  if (!isFor) return false
  const close = match[openIdx]
  const depth = code[openIdx].depth + 1
  for (let p = i + 1; p < close; p++) {
    const t = code[p]
    if (t.depth === depth && t.kind === "ident" && (t.text === "in" || t.text === "of")) return true
    if (isOpenerTok(t) && match[p] > p) p = match[p]
  }
  return false
}

// Conservative check for any reassignment of exported `function`/`class` bindings (`names`),
// including `(x) = ...`, `if (true) [x] = ...`, destructuring, updates, and `for ... in`/`of`.
function hasReassignment(code, match, declIdx, names) {
  if (names.size === 0) return false
  let reassigned = false
  walkTokens(code, (tok, i, prev, next, openStack, isObjKey) => {
    if (reassigned || tok.kind !== "ident" || tok.afterDot || isObjKey || declIdx.has(i) || !names.has(tok.text)) return
    let l = i - 1
    let r = i + 1
    while (l >= 0 && r < code.length && code[l].text === "(" && match[l] === r) { l--; r++ }
    if (code[l]?.text === "++" || code[l]?.text === "--") { reassigned = true; return }
    if (code[r] && (code[r].text === "++" || code[r].text === "--" || ASSIGN_OPS.has(code[r].text))) { reassigned = true; return }
    for (let k = openStack.length - 1; k >= 0; k--) {
      const openIdx = openStack[k]
      const openTok = code[openIdx]
      if (openTok.text === "(" && isInForInOfHeader(code, match, openIdx, i)) { reassigned = true; return }
      if (openTok.text !== "[" && openTok.text !== "{") continue
      if (openTok.text === "[") {
        // Only treat `[` after a plain identifier, private field, or `]` as indexing (`arr[x] = 1`);
        // `[` after `)` (e.g. `if (true) [x] = [1]`) or `}` is conservatively treated as destructuring.
        const before = openIdx > 0 ? code[openIdx - 1] : null
        const isIndex = before && (before.kind === "private" || before.text === "]" || (before.kind === "ident" && (before.afterDot || !REGEX_KW.has(before.text))))
        if (isIndex) continue
      }
      let after = match[openIdx] + 1
      while (after < code.length && code[after].text === ")") after++
      if (code[after]?.text === "=") { reassigned = true; return }
    }
  })
  return reassigned
}

// Rewrites an ES module snippet into a local-binding IIFE expression, or returns null on any
// unsupported construct (`#!`, `import`, `eval`, `with`, non-async `await`, top-level `return`,
// `export let`/`var`/`default`/`*`/`from`, destructuring/duplicate/undeclared/`__proto__` exports,
// reassigned exported `function`/`class`, or strict-mode syntax errors).
function transformSnippet(src, filename) {
  if (src.startsWith("#!")) return null
  const parsed = tokenize(src)
  if (!parsed) return null
  const { code, lastEnd, lastKind } = parsed
  const match = buildMatchClose(code)
  const { kinds: topKinds } = collectTopDeclared(code, match)

  const exports = new Map()
  const mutableExports = new Set()
  const edits = []
  const addExport = (exported, local) => {
    if (exported === "__proto__" || local === "__proto__" || exports.has(exported)) return false
    exports.set(exported, local)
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
      if (!name || name.kind !== "ident" || !addExport(name.text, name.text)) return null
      mutableExports.add(name.text)
      removeKeyword(tok, next)
      i = p
      continue
    }
    if (next.kind === "ident" && next.text === "const") {
      let p = i + 2
      while (true) {
        const name = code[p]
        if (!name || name.kind !== "ident" || !addExport(name.text, name.text)) return null
        p++
        if (code[p]?.text !== "=") return null
        const initStart = p + 1
        p = skipExpr(code, match, initStart, 0)
        if (p === initStart) return null
        if (code[p]?.depth === 0 && code[p].text === ",") { if (++p >= code.length) return null; continue }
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
        const declKind = topKinds.get(local.text)
        if (declKind !== "const" && declKind !== "function" && declKind !== "class") return null
        if (declKind !== "const") mutableExports.add(local.text)
        if (!addExport(exported.text, local.text)) return null
        if (code[p]?.text === ",") { p++; continue }
        if (code[p]?.text !== "}") return null
      }
      if (code[p]?.text !== "}") return null
      if (code[p + 1]?.kind === "ident" && code[p + 1].text === "from") return null
      const hasSemi = code[p + 1]?.text === ";"
      edits.push({ start: tok.start, end: (hasSemi ? code[p + 1] : code[p]).end, text: ";" })
      i = hasSemi ? p + 1 : p
      continue
    }
    return null
  }

  const body = applyEdits(src, edits, lastEnd).trimEnd()
  const bodyParsed = tokenize(body)
  if (!bodyParsed) return null
  const bodyCode = bodyParsed.code
  const bodyMatch = buildMatchClose(bodyCode)
  const bodyTop = collectTopDeclared(bodyCode, bodyMatch)
  const declIdx = new Set()
  const referencedIdents = new Set()
  const awaitEdits = []
  let forbidden = false

  walkTokens(bodyCode, (tok, i, prev, _next, _openStack, isObjKey) => {
    if (forbidden || tok.kind !== "ident" || tok.afterDot) return
    if (tok.text === "import") { forbidden = true; return }
    if (isObjKey) return
    if (tok.text === "eval" || tok.text === "with") { forbidden = true; return }
    if (tok.text === "await" && prev?.text !== "for") {
      // Outside `async`, `await` is an identifier so `await(1)` / `await\n1` would parse in a
      // classic Script; rewriting to `await void ` turns every non-async `await` into a SyntaxError
      // while leaving every valid `async` `AwaitExpression` syntactically unchanged.
      awaitEdits.push({ start: tok.start, end: tok.end, text: "await void " })
      return
    }
    if (bodyTop.declOffsets.has(tok.start)) declIdx.add(i)
    if (!bodyTop.kinds.has(tok.text)) referencedIdents.add(tok.text)
  })
  if (forbidden || hasReassignment(bodyCode, bodyMatch, declIdx, mutableExports)) return null

  const props = [...exports.entries()].map(([exported, local]) => (exported === local ? local : `${exported}:${local}`))
  const lastEditEnd = edits.length > 0 ? edits[edits.length - 1].end : -1
  const endsWithLineComment = lastKind === "linecomment" && lastEnd > lastEditEnd
  const sep = !body ? "" : endsWithLineComment ? "\n;" : body.endsWith(";") || body.endsWith("{") ? "" : ";"
  const iife = `(()=>{${body}${sep}return{${props.join(",")}}})()`
  try {
    new Script(`"use strict";\n${applyEdits(body, awaitEdits)}`, { filename })
    new Script(`"use strict";\n${iife}`, { filename })
  } catch {
    return null
  }
  return { code: iife, exports: new Set(exports.keys()), referencedIdents }
}

const isImportAttrKw = (tok) => tok?.kind === "ident" && (tok.text === "with" || tok.text === "assert")

function finishModuleSpec(code, match, specIdx) {
  let endIdx = specIdx
  let hasAttr = false
  if (isImportAttrKw(code[specIdx + 1])) {
    hasAttr = true
    if (code[specIdx + 2]?.text === "{") {
      const close = match[specIdx + 2]
      if (close === -1) return null
      endIdx = close
    }
  }
  if (code[endIdx + 1]?.text === ";") endIdx++
  return { specIdx, endIdx, hasAttr }
}

function parseImportDecl(code, match, i) {
  const next = code[i + 1]
  if (!next || next.text === "(" || next.text === ".") return null
  if (next.kind === "str") {
    const tail = finishModuleSpec(code, match, i + 1)
    return tail ? { ...tail, kind: "side", locals: [] } : null
  }
  let p = i + 1
  while (p < code.length) {
    const cur = code[p]
    if (cur.depth === 0 && cur.kind === "ident" && cur.text === "from" && code[p + 1]?.kind === "str") break
    if (cur.depth === 0 && (cur.text === ";" || (cur.kind === "ident" && (cur.text === "import" || cur.text === "export")))) return null
    p++
  }
  if (p >= code.length || code[p + 1]?.kind !== "str") return null
  const tail = finishModuleSpec(code, match, p + 1)
  if (!tail) return null

  const locals = []
  let inlinable = null
  if (next.text === "{") {
    const close = match[i + 1]
    if (close !== -1 && close + 1 === p) {
      let q = i + 2
      const specifiers = []
      let valid = true
      while (q < close) {
        const imported = code[q]
        if (imported.kind !== "ident" || imported.text === "__proto__") { valid = false; break }
        q++
        let local = imported
        if (code[q]?.kind === "ident" && code[q].text === "as") {
          local = code[q + 1]
          if (!local || local.kind !== "ident") { valid = false; break }
          q += 2
        }
        specifiers.push({ imported: imported.text, local: local.text })
        locals.push(local.text)
        if (code[q]?.text === ",") { q++; continue }
        if (q !== close) { valid = false; break }
      }
      if (valid) inlinable = { kind: "named", specifiers }
    }
  } else if (next.text === "*" && code[i + 2]?.text === "as" && code[i + 3]?.kind === "ident" && i + 4 === p) {
    locals.push(code[i + 3].text)
    inlinable = { kind: "ns", local: code[i + 3].text }
  }
  if (!inlinable) {
    for (let q = i + 1; q < p; q++) {
      if (code[q].kind === "ident" && code[q].text !== "as" && code[q + 1]?.text !== "as") locals.push(code[q].text)
    }
  }
  return { ...tail, kind: inlinable ? inlinable.kind : "other", inlinable, locals }
}

function parseReexportDecl(code, match, i) {
  const next = code[i + 1]
  if (!next) return null
  let fromIdx = -1
  if (next.text === "{") {
    const close = match[i + 1]
    if (close !== -1 && code[close + 1]?.kind === "ident" && code[close + 1].text === "from") fromIdx = close + 1
  } else if (next.text === "*") {
    if (code[i + 2]?.kind === "ident" && code[i + 2].text === "from") fromIdx = i + 2
    else if (code[i + 2]?.text === "as" && code[i + 4]?.kind === "ident" && code[i + 4].text === "from") fromIdx = i + 4
  }
  if (fromIdx === -1 || code[fromIdx + 1]?.kind !== "str") return null
  return finishModuleSpec(code, match, fromIdx + 1)
}

// Strips or applies `?v=<build>` strictly on real `./snippets/...js` import/re-export/dynamic-import
// module specifiers (including no-substitution template literals in `import(\`...\`)`).
export function stampSnippetImports(src, build) {
  const parsed = tokenize(src)
  if (!parsed) return src
  const { code } = parsed
  const match = buildMatchClose(code)
  const edits = []
  const stamp = (specIdx) => {
    const tok = code[specIdx]
    const raw = tok.text.slice(1, -1)
    if (!raw.startsWith("./snippets/") || raw.includes("\\")) return
    const clean = raw.replace(SNIPPET_VERSION_RE, "")
    if (!clean.endsWith(".js") || clean.includes("?") || clean.includes("#")) return
    const quote = tok.text[0]
    const nextText = build ? `${quote}${clean}?v=${build}${quote}` : `${quote}${clean}${quote}`
    if (nextText !== tok.text) edits.push({ start: tok.start, end: tok.end, text: nextText })
  }
  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    if (tok.kind !== "ident" || tok.afterDot) continue
    if (tok.text === "import" && code[i + 1]?.text === "(") {
      const arg = code[i + 2]
      const after = code[i + 3]
      if ((arg?.kind === "str" || isPlainTpl(arg)) && (after?.text === ")" || after?.text === ",")) stamp(i + 2)
      continue
    }
    if (tok.depth !== 0) continue
    if (tok.text === "import") {
      const decl = parseImportDecl(code, match, i)
      if (decl) { stamp(decl.specIdx); i = decl.endIdx }
    } else if (tok.text === "export") {
      const decl = parseReexportDecl(code, match, i)
      if (decl) { stamp(decl.specIdx); i = decl.endIdx }
    }
  }
  return applyEdits(src, edits)
}

function collectSnippetImports(code, match, snippetJs) {
  let nextId = 0
  let declOrder = 0
  let lastExternalOrder = -1
  let seenNonImport = false
  const imports = []
  const blocked = new Set()
  const matchedSpecIndices = new Set()
  const appForbidden = collectAppTopDecls(code, match)
  const bumpId = (name) => {
    if (!name.startsWith(SNIPPET_PREFIX)) return
    const n = Number(name.slice(SNIPPET_PREFIX.length))
    if (Number.isInteger(n) && n >= nextId) nextId = n + 1
  }

  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    if (tok.kind === "ident") bumpId(tok.text)
    if (tok.depth !== 0) continue
    if (tok.kind === "ident" && tok.text === "import" && !tok.afterDot && code[i + 1]?.text !== "(" && code[i + 1]?.text !== ".") {
      const decl = parseImportDecl(code, match, i)
      if (!decl) { seenNonImport = true; lastExternalOrder = Infinity; continue }
      for (const local of decl.locals) { appForbidden.add(local); bumpId(local) }
      const order = declOrder++
      const spec = parseSnippetSpec(code[decl.specIdx])
      if (seenNonImport || !decl.inlinable || decl.hasAttr || !spec.exact) {
        lastExternalOrder = seenNonImport ? Infinity : Math.max(lastExternalOrder, order)
        if (spec.blocked) blocked.add(spec.blocked)
      } else {
        matchedSpecIndices.add(decl.specIdx)
        imports.push({ ...decl.inlinable, rel: spec.exact, order, start: tok.start, end: code[decl.endIdx].end })
      }
      i = decl.endIdx
      continue
    }
    if (tok.kind === "ident" && tok.text === "export" && !tok.afterDot) {
      const reexp = parseReexportDecl(code, match, i)
      if (reexp) {
        lastExternalOrder = Infinity
        const spec = parseSnippetSpec(code[reexp.specIdx])
        if (spec.blocked) blocked.add(spec.blocked)
      }
    }
    if (!seenNonImport && tok.kind === "str" && (tok.text === "'use strict'" || tok.text === '"use strict"')) {
      if (code[i + 1]?.text === ";") i++
      continue
    }
    seenNonImport = true
  }

  const bailAll = scanDynamicAndLiteralRefs(code, match, snippetJs, blocked, matchedSpecIndices)
  return { nextId, imports, blocked, lastExternalOrder, appForbidden, bailAll }
}

// Inlines contiguous trailing static `./snippets/...js` named and namespace imports at the top of
// `appJs` (after any retained external import and before the first non-import statement) into
// lexically isolated IIFEs, bailing out conservatively on any unsupported or ambiguous case.
export function inlineSnippets(appJs, snippetJs) {
  if (snippetJs.size === 0) return { code: appJs, inlined: new Set() }
  const parsed = tokenize(appJs)
  if (!parsed) return { code: appJs, inlined: new Set() }
  const match = buildMatchClose(parsed.code)
  const collected = collectSnippetImports(parsed.code, match, snippetJs)
  if (collected.bailAll) return { code: appJs, inlined: new Set() }
  const { imports, blocked, appForbidden } = collected
  let { nextId, lastExternalOrder } = collected

  const transformed = new Map()
  const referenced = new Set()
  for (const imp of imports) {
    referenced.add(imp.rel)
    if (blocked.has(imp.rel)) continue
    let entry = transformed.get(imp.rel)
    if (entry === undefined) {
      const content = snippetJs.get(imp.rel)
      entry = content === undefined ? null : transformSnippet(content, imp.rel)
      if (entry) {
        for (const name of entry.referencedIdents) {
          if (appForbidden.has(name) || name.startsWith(SNIPPET_PREFIX)) { entry = null; break }
        }
      }
      transformed.set(imp.rel, entry)
    }
    if (!entry || (imp.kind === "named" && imp.specifiers.some((s) => !entry.exports.has(s.imported)))) {
      blocked.add(imp.rel)
    }
  }

  // Fixed point: preserve references from remaining external snippets and exact ESM evaluation order.
  const scannedExternal = new Set()
  let changed = true
  while (changed) {
    changed = false
    for (const rel of snippetJs.keys()) {
      if ((!blocked.has(rel) && referenced.has(rel)) || scannedExternal.has(rel)) continue
      scannedExternal.add(rel)
      const parsedExt = tokenize(snippetJs.get(rel))
      if (!parsedExt) return { code: appJs, inlined: new Set() }
      const beforeSize = blocked.size
      if (scanDynamicAndLiteralRefs(parsedExt.code, buildMatchClose(parsedExt.code), snippetJs, blocked, null, posix.dirname(rel))) {
        return { code: appJs, inlined: new Set() }
      }
      if (blocked.size !== beforeSize) changed = true
    }
    for (const imp of imports) {
      if (blocked.has(imp.rel) && imp.order > lastExternalOrder) lastExternalOrder = imp.order
    }
    for (const imp of imports) {
      if (!blocked.has(imp.rel) && imp.order < lastExternalOrder) {
        blocked.add(imp.rel)
        changed = true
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
