// Static wasm-bindgen `./snippets/**/*.js` ES module inliner and import version stamper for
// `scripts/web-page.mjs`. Pure Node >= 18 ESM with zero external dependencies.
import { posix } from "node:path"
import { Script } from "node:vm"
import { CONTINUES_EXPR, CTX, NO_ASI_AFTER, scanJs } from "./web-minify.mjs"

const SNIPPET_VERSION_RE = /\?v=[0-9a-f]{12}$/
const SNIPPET_PREFIX = "__wbg_snip_"
const MEMBER_START = new Set(["{", ";", ",", "}", "static", "get", "set"])
const ASSIGN_OPS = new Set("= += -= *= /= %= **= <<= >>= >>>= &= |= ^= &&= ||= ??=".split(" "))
const REGEX_KW = new Set(
  "await case debugger default delete do else extends in instanceof new of return throw typeof void yield".split(" "),
)
const NON_REF_KEYWORDS = new Set([
  "as", "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger",
  "default", "delete", "do", "else", "export", "extends", "false", "finally", "for", "from",
  "function", "get", "if", "import", "in", "instanceof", "let", "new", "null", "of", "return",
  "set", "static", "super", "switch", "this", "throw", "true", "try", "typeof", "var", "void",
  "while", "with", "yield",
])

const isOpenerTok = (tok) =>
  tok.text === "(" || tok.text === "[" || tok.text === "{" || (tok.kind === "tpl" && tok.text.endsWith("${"))
const isCloserTok = (tok) =>
  tok.text === ")" || tok.text === "]" || tok.text === "}" || (tok.kind === "tpl" && tok.text.charCodeAt(0) === 125)
const continuesExpr = (tok) => CONTINUES_EXPR.has(tok.text) || (tok.kind === "tpl" && tok.text.charCodeAt(0) === 96)
const isMethodName = (prev) =>
  prev !== null && (prev.kind === "ident" || prev.kind === "private" || prev.kind === "str" || prev.kind === "num" || prev.text === "]")
const isDeclKw = (tok) => tok?.kind === "ident" && !tok.afterDot && (tok.text === "const" || tok.text === "let" || tok.text === "var")
const makeFrame = (ternary, props = {}) => ({
  isClass: false, isObj: false, isFn: false, isFnParams: false, isAsyncFn: false,
  isAsyncArrow: false, wasAsyncBracket: false, ternary, ...props,
})

function isExprPos(code, idx, parent) {
  if (!parent || (!parent.isObj && !parent.isClass)) return true
  const before = code[idx - 1]
  if (!before || MEMBER_START.has(before.text)) return false
  return !(code[idx].ws === 2 && !NO_ASI_AFTER.has(before.text))
}

function endsExpr(tok) {
  if (!tok) return false
  if (tok.kind === "num" || tok.kind === "str" || tok.kind === "regex" || tok.kind === "private") return true
  if (tok.kind === "tpl") return tok.text.endsWith("`")
  if (tok.kind === "ident") return tok.afterDot || !REGEX_KW.has(tok.text)
  return tok.text === ")" || tok.text === "]" || tok.text === "}" || tok.text === "++" || tok.text === "--"
}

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
  if (raw.includes("\\")) return { exact: null, blocked: null }
  const clean = raw.replace(SNIPPET_VERSION_RE, "")
  const base = clean.split(/[?#]/, 1)[0]
  if (!base.startsWith("./")) return { exact: null, blocked: null }
  const normalized = posix.normalize(base)
  const blocked = normalized.startsWith("snippets/") && normalized.endsWith(".js") ? normalized : null
  if (!base.startsWith("./snippets/") || clean.includes("?") || clean.includes("#") || !clean.endsWith(".js")) {
    return { exact: null, blocked }
  }
  const rel = clean.slice(2)
  const valid = rel.split("/").every((seg) => seg && seg !== "." && seg !== "..")
  return { exact: valid ? rel : null, blocked: valid ? rel : blocked }
}

const parseSnippetSpec = (tok) => parseSnippetSpecRaw(tok.kind === "str" ? tok.text.slice(1, -1) : templateChunk(tok))

function blockTemplateRefs(code, tokIdx, snippetJs, blocked, baseDir = null) {
  const tok = code[tokIdx]
  const chunk = templateChunk(tok)
  const hasHead = tok.text.startsWith("`")
  const hasTail = tok.text.endsWith("`")
  if (hasHead && hasTail) {
    if (baseDir === null) {
      const spec = parseSnippetSpecRaw(chunk)
      if (spec.blocked) blocked.add(spec.blocked)
      if (chunk.includes("snippets/")) {
        for (const rel of snippetJs.keys()) if (chunk.includes(rel)) blocked.add(rel)
      }
      return
    }
    const raw = chunk.split(/[?#]/, 1)[0]
    if (!raw.includes("\\") && (raw.startsWith("./") || raw.startsWith("../"))) {
      const target = posix.normalize(posix.join(baseDir, raw))
      if (snippetJs.has(target)) blocked.add(target)
    }
    return
  }
  if (baseDir === null && hasHead && chunk === "./" && code[tokIdx - 1]?.text === "(" && code[tokIdx - 2]?.text === "import" && !code[tokIdx - 2].afterDot) {
    for (const rel of snippetJs.keys()) blocked.add(rel)
    return
  }
  if (baseDir !== null && hasHead && (chunk.startsWith("./") || chunk.startsWith("../"))) {
    const joined = posix.normalize(posix.join(baseDir, chunk))
    const prefix = chunk.endsWith("/") && !joined.endsWith("/") ? `${joined}/` : joined
    for (const rel of snippetJs.keys()) if (rel.startsWith(prefix)) blocked.add(rel)
  }
  const idx = chunk.indexOf("snippets/")
  if (idx === -1) return
  const frag = chunk.slice(idx).split(/[?#]/, 1)[0]
  for (const rel of snippetJs.keys()) {
    if (rel.startsWith(frag) || frag.includes(rel)) blocked.add(rel)
  }
}

// Skips an expression starting at `p` until `,`, `;`, an unmatched closer at `baseDepth`, or
// an ASI newline at `baseDepth` (unless `stopOnInOf` also stops at `in`/`of`).
function skipExpr(code, match, p, baseDepth, stopOnInOf = false) {
  const start = p
  while (p < code.length) {
    const cur = code[p]
    if (cur.depth === baseDepth) {
      if (cur.text === "," || cur.text === ";") break
      if (stopOnInOf && cur.kind === "ident" && (cur.text === "in" || cur.text === "of")) break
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

// Collects binding identifiers from a destructuring/identifier pattern starting at `p` up to `end`.
function collectPattern(code, match, p, end, out, declIdx = null) {
  if (p >= end) return p
  if (code[p].text === "...") p++
  if (p >= end) return p
  const tok = code[p]
  if (tok.kind === "ident") {
    out.add(tok.text)
    if (declIdx) declIdx.add(p)
    return p + 1
  }
  if (tok.text === "[") {
    const close = match[p]
    if (close === -1 || close >= end) return end
    let q = p + 1
    while (q < close) {
      if (code[q].text === ",") { q++; continue }
      q = collectPattern(code, match, q, close, out, declIdx)
      if (q < close && code[q].text === "=") q = skipExpr(code, match, q + 1, tok.depth + 1)
      if (q < close && code[q].text === ",") q++
      else if (q < close) q++
    }
    return close + 1
  }
  if (tok.text === "{") {
    const close = match[p]
    if (close === -1 || close >= end) return end
    let q = p + 1
    while (q < close) {
      if (code[q].text === ",") { q++; continue }
      if (code[q].text === "...") {
        q = collectPattern(code, match, q + 1, close, out, declIdx)
      } else if (code[q].text === "[") {
        const kc = match[q]
        if (kc === -1 || kc >= close) break
        q = kc + 1
        if (q < close && code[q].text === ":") q = collectPattern(code, match, q + 1, close, out, declIdx)
      } else if ((code[q].kind === "ident" || code[q].kind === "str" || code[q].kind === "num") && code[q + 1]?.text === ":") {
        q = collectPattern(code, match, q + 2, close, out, declIdx)
      } else if (code[q].kind === "ident") {
        out.add(code[q].text)
        if (declIdx) declIdx.add(q)
        q++
      } else {
        q++
      }
      if (q < close && code[q].text === "=") q = skipExpr(code, match, q + 1, tok.depth + 1)
      if (q < close && code[q].text === ",") q++
    }
    return close + 1
  }
  return p + 1
}

function collectVarList(code, match, p, baseDepth, out, declIdx = null) {
  while (p < code.length) {
    p = collectPattern(code, match, p, code.length, out, declIdx)
    if (code[p]?.depth === baseDepth && code[p].text === "=") {
      p = skipExpr(code, match, p + 1, baseDepth, true)
    }
    if (code[p]?.depth === baseDepth && code[p].text === ",") { p++; continue }
    break
  }
  return p
}

function collectParams(code, match, openIdx, out, declIdx = null) {
  const close = match[openIdx]
  if (close === -1) return
  let p = openIdx + 1
  const depth = code[openIdx].depth + 1
  while (p < close) {
    if (code[p].text === ",") { p++; continue }
    p = collectPattern(code, match, p, close, out, declIdx)
    if (p < close && code[p].text === "=") p = skipExpr(code, match, p + 1, depth)
    if (p < close && code[p].text === ",") p++
  }
}

// Pre-scans top-level declarations (const/let/var/function/class) inside `code` (including `export`
// declarations) and records `name -> kind` (only simple top-level names in `topKinds`).
function collectScopeDecls(code, match, start, end, blockDepth, out, topKinds = null, includeHoisted = false, parenHead = null) {
  const skipFn = new Set(["if", "while", "for", "with", "switch", "catch"])
  if (includeHoisted && !parenHead) {
    parenHead = new Int32Array(code.length).fill(-1)
    for (let i = 0; i < code.length; i++) if (code[i].text === "(" && match[i] !== -1) parenHead[match[i]] = i
  }
  for (let i = start; i < end; i++) {
    const tok = code[i]
    const prev = i > 0 ? code[i - 1] : null
    if (includeHoisted && tok.text === "{" && match[i] !== -1 && i > start) {
      const openP = prev?.text === ")" ? parenHead[i - 1] : -1
      const beforeP = openP > 0 ? code[openP - 1] : null
      const isCtrl = beforeP && (skipFn.has(beforeP.text) || (beforeP.text === "await" && openP > 1 && code[openP - 2]?.text === "for"))
      const isNestedFn = prev?.text === "=>" || (openP !== -1 && !isCtrl && prev.ws !== 2 && tok.openCtx !== CTX.BRACE_OBJ)
      if (isNestedFn) { i = match[i]; continue }
    }
    if (tok.kind !== "ident" || tok.afterDot) continue
    if (tok.depth === blockDepth) {
      if (tok.text === "const" || tok.text === "let" || tok.text === "var") {
        const names = new Set()
        i = collectVarList(code, match, i + 1, blockDepth, names) - 1
        for (const n of names) out.add(n)
        if (topKinds) for (const n of names) if (!topKinds.has(n)) topKinds.set(n, tok.text)
      } else if (tok.text === "function") {
        let p = i + 1
        if (code[p]?.text === "*") p++
        const canDeclFn = prev === null || prev.text === "export" || prev.text === "async" || prev.text === "default" || prev.text === "{" || prev.text === "}" || prev.text === ";" || (tok.ws === 2 && !NO_ASI_AFTER.has(prev.text))
        if (code[p]?.kind === "ident" && canDeclFn) {
          out.add(code[p].text)
          if (topKinds && !topKinds.has(code[p].text)) topKinds.set(code[p].text, "function")
        }
      } else if (tok.text === "class" && code[i + 1]?.kind === "ident" && (prev === null || prev.text === "export" || prev.text === "default" || prev.text === "{" || prev.text === "}" || prev.text === ";" || (tok.ws === 2 && !NO_ASI_AFTER.has(prev.text)))) {
        out.add(code[i + 1].text)
        if (topKinds && !topKinds.has(code[i + 1].text)) topKinds.set(code[i + 1].text, "class")
      }
    } else if (includeHoisted && tok.text === "var" && tok.depth > blockDepth) {
      collectVarList(code, match, i + 1, tok.depth, out)
    }
  }
}

// Validates scopes (no `import`, no top-level/sync `await`, no top-level `return`), collects
// declaration indices, `freeIdents`, and `declKinds` for top-level bindings.
function analyzeSnippet(code, match, parenHead, topDecls) {
  const frames = []
  const scopes = [false] // whether the enclosing function/arrow scope is `async`
  const arrows = [] // active expression-bodied arrows: { depth, ternary, hasBound }
  const boundScopes = [new Set(topDecls)]
  const classDepths = []
  const declIdx = new Set()
  const freeIdents = new Set()
  let ternary = 0
  let pendingFn = null // { isAsync }
  let pendingAsyncMethod = 0 // 0 = none, 1 = saw `async`/`*`, 2 = saw method name/`]`
  let pendingAsyncArrowIdent = false
  let pendingArrowParam = null
  const forCatchStack = [] // { depth, names, awaitingBody, singleStmt }
  let prevArrowAsync = false
  let lastParen = null
  let prev = null

  const isBound = (name) => {
    for (let s = boundScopes.length - 1; s >= 0; s--) if (boundScopes[s].has(name)) return true
    return false
  }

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
        if (top.hasBound) boundScopes.pop()
        continue
      }
      break
    }

    if (prev?.text === "=>" && tok.text !== "{") {
      const hasBound = pendingArrowParam !== null && pendingArrowParam.size > 0
      arrows.push({ depth: tok.depth, ternary, hasBound })
      scopes.push(prevArrowAsync)
      if (hasBound) boundScopes.push(pendingArrowParam)
      pendingArrowParam = null
      prevArrowAsync = false
    }

    while (forCatchStack.length > 0) {
      const top = forCatchStack[forCatchStack.length - 1]
      if (top.singleStmt && tok.depth === top.depth && !closer && prevWasNl && prev && !NO_ASI_AFTER.has(prev.text) && !continuesExpr(tok)) {
        boundScopes.pop()
        forCatchStack.pop()
        continue
      }
      break
    }
    if (forCatchStack.length > 0 && tok.text !== "{") {
      const top = forCatchStack[forCatchStack.length - 1]
      if (top.awaitingBody && tok.depth === top.depth) {
        top.awaitingBody = false
        top.singleStmt = true
        boundScopes.push(top.names)
      }
    }

    const parent = frames[frames.length - 1]
    const inMemberHost = parent !== undefined && (parent.isObj || parent.isClass)

    if (tok.kind === "ident" && !tok.afterDot) {
      if (tok.text === "import") return null
      const isClassField = parent?.isClass && (next?.text === "=" || next?.text === ";" || next?.text === "}") && !isExprPos(code, i, parent)
      if (isClassField) declIdx.add(i)
      const isPropOrMethod = isClassField || (inMemberHost && (next?.text === ":" || (next?.text === "(" && !isExprPos(code, i, parent))))
      if (tok.text === "await" && !isPropOrMethod && !scopes[scopes.length - 1]) return null
      if (tok.text === "return" && !isPropOrMethod && scopes.length === 1) return null

      const isLabel =
        prev?.text === "break" || prev?.text === "continue" ||
        (!inMemberHost && next?.text === ":" && ternary === 0)
      const isSingleArrowParam = next?.text === "=>" && next.ws !== 2
      const isExportAlias = prev?.text === "as" && frames.length === 1
      if (!NON_REF_KEYWORDS.has(tok.text) && !isPropOrMethod && !isLabel && !isSingleArrowParam && !isExportAlias && !declIdx.has(i)) {
        if (!isBound(tok.text)) freeIdents.add(tok.text)
      }
    }

    if (tok.text === "?") ternary++
    else if (tok.text === ":" && ternary > 0) ternary--

    if (tok.text === "(") {
      const prevWasAsync = prev?.kind === "ident" && prev.text === "async" && !prev.afterDot && !prevWasNl
      const isAsyncArrow = prevWasAsync && isExprPos(code, i - 1, parent)
      const isFnParams = pendingFn !== null || pendingAsyncMethod === 2 || (inMemberHost && isMethodName(prev))
      const isCatch = prev?.kind === "ident" && prev.text === "catch" && !prev.afterDot
      const isFor = prev?.kind === "ident" && !prev.afterDot && (prev.text === "for" || (prev.text === "await" && code[i - 2]?.text === "for"))
      const close = match[i]
      const isArrowParams = close !== -1 && code[close + 1]?.text === "=>" && code[close + 1].ws !== 2
      let paramNames = null
      if (isFnParams || isArrowParams || isCatch) {
        paramNames = new Set()
        collectParams(code, match, i, paramNames, declIdx)
      } else if (isFor && close !== -1) {
        paramNames = new Set()
        let p = i + 1
        if (code[p]?.kind === "ident" && code[p].text === "await") p++
        if (isDeclKw(code[p])) collectVarList(code, match, p + 1, tok.depth + 1, paramNames, declIdx)
        if (paramNames.size === 0) paramNames = null
      }
      if (paramNames && paramNames.size > 0) boundScopes.push(paramNames)
      frames.push(makeFrame(ternary, {
        isFnParams, isAsyncFn: pendingFn ? pendingFn.isAsync : pendingAsyncMethod === 2, isAsyncArrow,
        isForCatch: isCatch || isFor, paramNames, hasBound: paramNames !== null && paramNames.size > 0,
      }))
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
      const isObj = !isClass && !isFnBody && tok.openCtx === CTX.BRACE_OBJ
      if (isFnBody) scopes.push(isArrowBody ? prevArrowAsync : lastParen.isAsyncFn)
      const close = match[i]
      let blockBound = null
      if (!isObj && !isClass) {
        blockBound = new Set()
        if (isArrowBody && pendingArrowParam) {
          for (const n of pendingArrowParam) blockBound.add(n)
          pendingArrowParam = null
        } else if (isFnBody && lastParen?.paramNames) {
          for (const n of lastParen.paramNames) blockBound.add(n)
        }
        if (forCatchStack.length > 0) {
          const top = forCatchStack[forCatchStack.length - 1]
          if (top.awaitingBody && top.depth === tok.depth) {
            for (const n of top.names) blockBound.add(n)
            forCatchStack.pop()
          }
        }
        if (close !== -1) collectScopeDecls(code, match, i + 1, close, tok.depth + 1, blockBound, null, isFnBody, parenHead)
        if (blockBound.size > 0) boundScopes.push(blockBound)
        else blockBound = null
      }
      frames.push(makeFrame(ternary, { isClass, isObj, isFn: isFnBody, hasBound: blockBound !== null }))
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
      if (tok.text.endsWith("${")) { frames.push(makeFrame(ternary)); ternary = 0 }
      lastParen = null
      prev = tok
      continue
    }

    if (closer) {
      const closed = frames.pop()
      ternary = closed ? closed.ternary : 0
      if (closed?.isFn) scopes.pop()
      if (closed?.hasBound) boundScopes.pop()
      while (forCatchStack.length > 0 && forCatchStack[forCatchStack.length - 1].singleStmt && tok.depth < forCatchStack[forCatchStack.length - 1].depth) {
        boundScopes.pop()
        forCatchStack.pop()
      }
      while (classDepths.length > 0 && classDepths[classDepths.length - 1] > tok.depth) classDepths.pop()
      lastParen = tok.text === ")" && closed ? closed : null
      if (tok.text === ")" && closed?.isForCatch && closed.paramNames) {
        forCatchStack.push({ depth: tok.depth, names: closed.paramNames, awaitingBody: true, singleStmt: false })
      }
      pendingAsyncMethod = tok.text === "]" && closed?.wasAsyncBracket === true ? 2 : 0
      pendingAsyncArrowIdent = false
      prev = tok
      continue
    }

    if (tok.text === "=>") {
      prevArrowAsync = !prevWasNl && (pendingAsyncArrowIdent || (prev?.text === ")" && lastParen?.isAsyncArrow === true))
      pendingArrowParam =
        prev?.text === ")" && lastParen?.paramNames
          ? lastParen.paramNames
          : prev?.kind === "ident" ? new Set([prev.text]) : null
      pendingAsyncArrowIdent = false
      pendingAsyncMethod = 0
      lastParen = null
      prev = tok
      continue
    }

    const prevWasAsync = prev?.kind === "ident" && prev.text === "async" && !prev.afterDot && !prevWasNl
    if (tok.text === ";") {
      while (classDepths.length > 0 && classDepths[classDepths.length - 1] === tok.depth) classDepths.pop()
      while (forCatchStack.length > 0 && forCatchStack[forCatchStack.length - 1].singleStmt && tok.depth <= forCatchStack[forCatchStack.length - 1].depth) {
        boundScopes.pop()
        forCatchStack.pop()
      }
      pendingFn = null
      pendingAsyncMethod = 0
      pendingAsyncArrowIdent = false
    } else if (tok.kind === "ident" && !tok.afterDot && (tok.text === "const" || tok.text === "let" || tok.text === "var")) {
      const tmp = new Set()
      collectVarList(code, match, i + 1, tok.depth, tmp, declIdx)
    } else if (tok.kind === "ident" && !tok.afterDot && tok.text === "class" && pendingAsyncMethod !== 1) {
      classDepths.push(tok.depth)
      if (next?.kind === "ident") {
        declIdx.add(i + 1)
        if (boundScopes.length > 0) boundScopes[boundScopes.length - 1].add(next.text)
      }
      pendingFn = null
      pendingAsyncMethod = 0
    } else if (tok.kind === "ident" && !tok.afterDot && tok.text === "function" && pendingAsyncMethod !== 1 && (!inMemberHost || isExprPos(code, i, parent))) {
      pendingFn = { isAsync: prevWasAsync }
      const ni = next?.text === "*" ? i + 2 : i + 1
      if (code[ni]?.kind === "ident") {
        declIdx.add(ni)
        if (boundScopes.length > 0) boundScopes[boundScopes.length - 1].add(code[ni].text)
      }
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
  return { freeIdents, declIdx }
}

// Returns true if any identifier in `names` (exported function/class bindings) is reassigned.
function hasReassignment(code, match, declIdx, names) {
  if (names.size === 0) return false
  const assignDepths = [] // booleans for enclosing `[` / `{` that are assignment targets
  const openStack = []
  let prevWasBlockClose = false
  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    const prev = i > 0 ? code[i - 1] : null
    const next = code[i + 1]
    if (tok.text === "[" || tok.text === "{") {
      const close = match[i]
      const after = close !== -1 ? code[close + 1] : null
      const inTarget = assignDepths.length > 0 && assignDepths[assignDepths.length - 1] && prev?.text !== "="
      const isPatternStart = tok.text === "[" ? (prevWasBlockClose || !endsExpr(prev)) : tok.openCtx === CTX.BRACE_OBJ
      const isTarget = inTarget || (isPatternStart && !isDeclKw(prev) && (after?.text === "=" || after?.text === "in" || after?.text === "of"))
      assignDepths.push(isTarget)
      openStack.push({ text: tok.text, isBlock: tok.text === "{" && tok.openCtx === CTX.BRACE_BLOCK })
      prevWasBlockClose = false
      continue
    }
    if (tok.text === "(" || (tok.kind === "tpl" && tok.text.endsWith("${"))) {
      assignDepths.push(false)
      openStack.push({ text: tok.text, isBlock: false })
      if (tok.kind === "tpl" && tok.text.charCodeAt(0) === 125) { assignDepths.splice(-2, 1); openStack.splice(-2, 1) }
      prevWasBlockClose = false
      continue
    }
    if (isCloserTok(tok)) {
      assignDepths.pop()
      prevWasBlockClose = openStack.pop()?.isBlock === true
      continue
    }
    prevWasBlockClose = false
    if (tok.kind !== "ident" || tok.afterDot || declIdx.has(i) || !names.has(tok.text)) continue
    if (prev?.text === "++" || prev?.text === "--") return true
    if (next && (next.text === "++" || next.text === "--") && next.ws !== 2) return true
    if (next && ASSIGN_OPS.has(next.text)) return true
    if (prev?.text === "(" && next && (next.text === "in" || next.text === "of")) return true
    const topTarget = assignDepths.length > 0 && assignDepths[assignDepths.length - 1]
    if (topTarget && prev?.text !== "=" && !(openStack[openStack.length - 1].text === "{" && next?.text === ":")) return true
  }
  return false
}

// Rewrites an ES module snippet into a local-binding IIFE expression, or returns null on any
// unsupported construct (`#!`, `import`, top-level `await`/`return`, `export default`/`*`/`from`,
// `export let`/`var`, destructuring/duplicate/undeclared/`__proto__` exports, reassigned exported
// `function`/`class`, or malformed syntax).
function transformSnippet(src, filename) {
  if (src.startsWith("#!")) return null
  const parsed = tokenize(src)
  if (!parsed) return null
  const { code, lastEnd, lastKind } = parsed
  const match = buildMatchClose(code)
  const parenHead = new Int32Array(code.length).fill(-1)
  for (let i = 0; i < code.length; i++) if (code[i].text === "(" && match[i] !== -1) parenHead[match[i]] = i
  const topDecls = new Set()
  const topKinds = new Map()
  collectScopeDecls(code, match, 0, code.length, 0, topDecls, topKinds, true, parenHead)
  const analysis = analyzeSnippet(code, match, parenHead, topDecls)
  if (!analysis) return null

  const exports = new Map() // exportedName -> localName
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
        if (!name || name.kind !== "ident" || !addExport(name.text, name.text)) return null // rejects destructuring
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
      // Replace with `;` so ASI boundaries before/after a removed export list stay valid.
      edits.push({ start: tok.start, end: (hasSemi ? code[p + 1] : code[p]).end, text: ";" })
      i = hasSemi ? p + 1 : p
      continue
    }

    return null // rejects `export let`, `export var`, `export default`, `export *`, etc.
  }

  if (hasReassignment(code, match, analysis.declIdx, mutableExports)) return null
  const body = applyEdits(src, edits, lastEnd).trimEnd()
  const props = [...exports.entries()].map(([exported, local]) => (exported === local ? local : `${exported}:${local}`))
  const lastEditEnd = edits.length > 0 ? edits[edits.length - 1].end : -1
  const endsWithLineComment = lastKind === "linecomment" && lastEnd > lastEditEnd
  const sep = !body ? "" : endsWithLineComment ? "\n;" : body.endsWith(";") || body.endsWith("{") ? "" : ";"
  const iife = `(()=>{${body}${sep}return{${props.join(",")}}})()`
  try {
    new Script(`"use strict";${iife}`, { filename })
  } catch {
    return null
  }
  return { code: iife, exports: new Set(exports.keys()), freeIdents: analysis.freeIdents }
}

const hasImportAttr = (code, afterIdx) => {
  const after = code[afterIdx]
  return after?.kind === "ident" && (after.text === "with" || after.text === "assert") && after.ws !== 2 && code[afterIdx + 1]?.text === "{"
}

function finishModuleSpec(code, match, specIdx) {
  let endIdx = specIdx
  let hasAttr = false
  if (hasImportAttr(code, specIdx + 1)) {
    const close = match[specIdx + 2]
    if (close === -1) return null
    endIdx = close
    hasAttr = true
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
      if (code[q].kind !== "ident" || code[q].text === "as" || code[q + 1]?.text === "as") continue
      locals.push(code[q].text)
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
// module specifiers so import-shaped text inside ordinary strings or comments is never rewritten.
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
    if (tok.text === "import" && code[i + 1]?.text === "(" && code[i + 2]?.kind === "str" && (code[i + 3]?.text === ")" || code[i + 3]?.text === ",")) {
      stamp(i + 2)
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
  const appTopDecls = new Set()
  collectScopeDecls(code, match, 0, code.length, 0, appTopDecls, null, true)

  for (let i = 0; i < code.length; i++) {
    const tok = code[i]
    if (tok.kind === "ident" && tok.text.startsWith(SNIPPET_PREFIX)) {
      const n = Number(tok.text.slice(SNIPPET_PREFIX.length))
      if (Number.isInteger(n) && n >= nextId) nextId = n + 1
    }
    if (tok.depth !== 0) continue
    if (tok.kind === "ident" && tok.text === "import" && !tok.afterDot && code[i + 1]?.text !== "(" && code[i + 1]?.text !== ".") {
      const decl = parseImportDecl(code, match, i)
      if (!decl) { seenNonImport = true; lastExternalOrder = Infinity; continue }
      for (const local of decl.locals) {
        appTopDecls.add(local)
        if (local.startsWith(SNIPPET_PREFIX)) {
          const n = Number(local.slice(SNIPPET_PREFIX.length))
          if (Number.isInteger(n) && n >= nextId) nextId = n + 1
        }
      }
      const order = declOrder++
      const spec = parseSnippetSpec(code[decl.specIdx])
      if (seenNonImport || !decl.inlinable || decl.hasAttr || !spec.exact) {
        lastExternalOrder = seenNonImport ? Infinity : Math.max(lastExternalOrder, order)
        if (spec.blocked) blocked.add(spec.blocked)
      } else {
        matchedSpecIndices.add(decl.specIdx)
        imports.push({
          ...decl.inlinable,
          rel: spec.exact,
          order,
          start: tok.start,
          end: code[decl.endIdx].end,
        })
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

  // Block any snippet referenced elsewhere in `app.js` (dynamic `import()`, template literals,
  // default/side-effect imports, `export ... from`, or string URLs) so module identity is never split.
  for (let i = 0; i < code.length; i++) {
    if (matchedSpecIndices.has(i)) continue
    if (code[i].kind === "str") {
      const spec = parseSnippetSpec(code[i])
      if (spec.blocked) blocked.add(spec.blocked)
      else if (code[i].text.includes("snippets")) {
        const inner = code[i].text.slice(1, -1)
        if (inner.includes("\\")) for (const rel of snippetJs.keys()) blocked.add(rel)
      }
    } else if (code[i].kind === "tpl") {
      blockTemplateRefs(code, i, snippetJs, blocked)
    }
  }

  return { nextId, imports, blocked, lastExternalOrder, appTopDecls }
}

// Inlines contiguous trailing static `./snippets/...js` named and namespace imports at the top of
// `appJs` (after any retained external import and before the first non-import statement) into
// lexically isolated IIFEs, bailing out cleanly on any unsupported, shadowed, or ordered-before-external snippet.
export function inlineSnippets(appJs, snippetJs) {
  if (snippetJs.size === 0) return { code: appJs, inlined: new Set() }
  const parsed = tokenize(appJs)
  if (!parsed) return { code: appJs, inlined: new Set() }
  const match = buildMatchClose(parsed.code)
  const collected = collectSnippetImports(parsed.code, match, snippetJs)
  const { imports, blocked, appTopDecls } = collected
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
        for (const name of entry.freeIdents) {
          if (appTopDecls.has(name) || name.startsWith(SNIPPET_PREFIX)) { entry = null; break }
        }
      }
      transformed.set(imp.rel, entry)
    }
    if (!entry || (imp.kind === "named" && imp.specifiers.some((s) => !entry.exports.has(s.imported)))) {
      blocked.add(imp.rel)
    }
  }

  // Fixed point: preserve cross-snippet references from external/bailed-out snippets and exact
  // ESM evaluation order (no inlined snippet may precede a retained external import).
  const scannedExternal = new Set()
  let changed = true
  while (changed) {
    changed = false
    for (const rel of snippetJs.keys()) {
      if ((!blocked.has(rel) && referenced.has(rel)) || scannedExternal.has(rel)) continue
      scannedExternal.add(rel)
      const parsedExt = tokenize(snippetJs.get(rel))
      if (!parsedExt) continue
      const baseDir = posix.dirname(rel)
      for (let i = 0; i < parsedExt.code.length; i++) {
        const tok = parsedExt.code[i]
        const beforeSize = blocked.size
        if (tok.kind === "str") {
          const inner = tok.text.slice(1, -1)
          if (inner.includes("\\")) continue
          const raw = inner.split(/[?#]/, 1)[0]
          if (!raw.startsWith("./") && !raw.startsWith("../")) continue
          const target = posix.normalize(posix.join(baseDir, raw))
          if (snippetJs.has(target)) blocked.add(target)
        } else if (tok.kind === "tpl") {
          blockTemplateRefs(parsedExt.code, i, snippetJs, blocked, baseDir)
        }
        if (blocked.size !== beforeSize) changed = true
      }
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
