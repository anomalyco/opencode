// Token-aware JS scanner and whitespace/comment minifier.
// Pure Node >= 18 ESM with zero external dependencies; shared by `web-page.mjs` and `web-snippets.mjs`.
export const CTX = {
  PAREN_EXPR: 0,
  PAREN_COND: 1,
  PAREN_FOR: 2,
  PAREN_FOR_SEMI: 3,
  BRACKET: 4,
  BRACE_BLOCK: 5,
  BRACE_OBJ: 6,
  BRACE_FN_EXPR: 7,
  TEMPLATE: 8,
}
const MOD = { NONE: 0, IMPORT: 1, EXPORT: 2, CLAUSE: 3, EXPECT_FROM: 4, FROM: 5, AS: 6 }
const REGEX_KEYWORDS = new Set(
  "await case debugger default delete do else extends in instanceof new return throw typeof void yield".split(" "),
)
const TWO_CHAR_OPS = new Set("== != <= >= << >> ** && || ?? += -= *= /= %= &= |= ^=".split(" "))
const THREE_CHAR_OPS = new Set("=== !== >>> <<= >>= **= &&= ||= ??=".split(" "))
export const NO_ASI_AFTER = new Set([
  "{", "(", "[", ",", ";", "=", "=>", "?", ":", ".", "?.", "...", "!", "~",
  "+", "-", "*", "**", "/", "%", "&", "|", "^",
  ...TWO_CHAR_OPS, ...THREE_CHAR_OPS, ">>>=",
])
const NO_ASI_BEFORE = new Set([")", "]", "}", ",", ";", ":", ".", "?."])
export const CONTINUES_EXPR = new Set([
  ".", "?.", "(", "[", "?", ":", "=", "in", "instanceof",
  "+", "-", "*", "**", "/", "%", "&", "|", "^", "<", ">",
  ...TWO_CHAR_OPS, ...THREE_CHAR_OPS, ">>>=",
])

const isLineTerm = (c) => c === 10 || c === 13 || c === 0x2028 || c === 0x2029
const isHorizSpace = (c) =>
  c === 32 || c === 9 || c === 11 || c === 12 || c === 0xa0 || c === 0xfeff || c === 0x1680 ||
  (c >= 0x2000 && c <= 0x200a) || c === 0x202f || c === 0x205f || c === 0x3000
const isDigit = (c) => c >= 48 && c <= 57
const isIdentStart = (c) =>
  (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c === 95 || c === 36 ||
  (c >= 128 && !isHorizSpace(c) && !isLineTerm(c))
const isIdentPart = (c) => isIdentStart(c) || isDigit(c)
const startsIdent = (src, i) =>
  isIdentStart(src.charCodeAt(i)) || (src.charCodeAt(i) === 92 && src.charCodeAt(i + 1) === 117)

function scanIdent(src, start) {
  let j = start
  while (j < src.length) {
    if (src.charCodeAt(j) === 92 && src.charCodeAt(j + 1) === 117) {
      if (src.charCodeAt(j + 2) === 123) {
        const close = src.indexOf("}", j + 3)
        j = close === -1 ? j + 2 : close + 1
      } else {
        j = Math.min(src.length, j + 6)
      }
      continue
    }
    if (!isIdentPart(src.charCodeAt(j))) break
    j++
  }
  return j
}

export function scanString(src, i, quote) {
  let j = i + 1
  while (j < src.length) {
    const c = src.charCodeAt(j)
    if (c === 92) {
      j += src.charCodeAt(j + 1) === 13 && src.charCodeAt(j + 2) === 10 ? 3 : 2
      continue
    }
    if (c === quote) return j + 1
    if (c === 10 || c === 13) return -1
    j++
  }
  return -1
}

function scanRegex(src, i) {
  let j = i + 1
  let inClass = false
  while (j < src.length) {
    const c = src.charCodeAt(j)
    if (c === 92) {
      if (j + 1 >= src.length || isLineTerm(src.charCodeAt(j + 1))) return -1
      j += 2
      continue
    }
    if (isLineTerm(c)) return -1
    if (c === 91) inClass = true
    else if (c === 93) inClass = false
    else if (c === 47 && !inClass) {
      j++
      while (j < src.length && isIdentPart(src.charCodeAt(j))) j++
      return j
    }
    j++
  }
  return -1
}

function scanNumber(src, i) {
  const c = src.charCodeAt(i)
  const n1 = src.charCodeAt(i + 1)
  const isRadix = c === 48 && (n1 === 120 || n1 === 88 || n1 === 98 || n1 === 66 || n1 === 111 || n1 === 79)
  let hasDot = c === 46
  let hasExp = false
  let j = isRadix ? i + 2 : i + 1
  while (j < src.length) {
    const nc = src.charCodeAt(j)
    if (nc === 46 && !hasDot && !isRadix && !hasExp && !isIdentStart(src.charCodeAt(j + 1))) {
      hasDot = true
      j++
      continue
    }
    if (!isIdentPart(nc)) break
    if (!isRadix && (nc === 101 || nc === 69)) {
      hasExp = true
      const sign = src.charCodeAt(j + 1)
      if ((sign === 43 || sign === 45) && isDigit(src.charCodeAt(j + 2))) {
        j += 3
        continue
      }
    }
    j++
  }
  return j
}

const closerMatches = (c, ctx) =>
  c === 41
    ? ctx === CTX.PAREN_EXPR || ctx === CTX.PAREN_COND || ctx === CTX.PAREN_FOR || ctx === CTX.PAREN_FOR_SEMI
    : c === 93
      ? ctx === CTX.BRACKET
      : ctx === CTX.BRACE_BLOCK || ctx === CTX.BRACE_OBJ || ctx === CTX.BRACE_FN_EXPR || ctx === CTX.TEMPLATE

// Single-pass token-aware JS scanner shared by `minifyJs` and `inlineSnippets`.
// Returns `false` if strings, templates, regexes (when expected), or delimiters are malformed.
export function scanJs(src, onToken) {
  const len = src.length
  const stack = []
  const ternaries = [0]
  const fnExprDepths = []
  let ok = true
  let ws = 0 // 0 = none, 1 = horizontal space, 2 = line terminator
  let hadNewline = false
  let canStartRegex = true
  let braceIsObj = false
  let afterDot = false
  let afterArrow = false
  let afterExportDefault = false
  let asyncExpr = false
  let asyncExportDefault = false
  let modState = MOD.NONE
  let prevWord = ""
  let i = 0

  const emitRaw = (kind, start, end, depth, wasAfterDot, openCtx) => {
    onToken(kind, src.slice(start, end), start, end, ws, depth, wasAfterDot, openCtx)
    ws = 0
  }

  const emit = (kind, start, end, regex, obj, openCtx = -1) => {
    emitRaw(kind, start, end, stack.length, afterDot, openCtx)
    hadNewline = false
    canStartRegex = regex
    braceIsObj = obj
    afterDot = false
    afterArrow = false
    afterExportDefault = false
    asyncExpr = false
    asyncExportDefault = false
    if (stack.length === 0) modState = MOD.NONE
    prevWord = ""
  }

  const scanTemplate = (start) => {
    let j = start + 1
    while (j < len) {
      const c = src.charCodeAt(j)
      if (c === 92) {
        j += 2
        continue
      }
      if (c === 96) {
        emit("tpl", start, j + 1, false, false)
        return j + 1
      }
      if (c === 36 && src.charCodeAt(j + 1) === 123) {
        emit("tpl", start, j + 2, true, true, CTX.TEMPLATE)
        stack.push(CTX.TEMPLATE)
        ternaries.push(0)
        return j + 2
      }
      j++
    }
    ok = false
    emitRaw("tpl", start, len, stack.length, afterDot, -1)
    return len
  }

  if (len >= 2 && src.charCodeAt(0) === 35 && src.charCodeAt(1) === 33) {
    let j = 2
    while (j < len && !isLineTerm(src.charCodeAt(j))) j++
    emitRaw("linecomment", 0, j, 0, false, -1)
    i = j
  }

  while (i < len) {
    const c = src.charCodeAt(i)
    if (isHorizSpace(c)) {
      if (ws === 0) ws = 1
      i++
      continue
    }
    if (isLineTerm(c)) {
      ws = 2
      hadNewline = true
      i += c === 13 && src.charCodeAt(i + 1) === 10 ? 2 : 1
      continue
    }

    if (c === 47) {
      const next = src.charCodeAt(i + 1)
      if (next === 47) {
        let j = i + 2
        while (j < len && !isLineTerm(src.charCodeAt(j))) j++
        if (src.startsWith("//# sourceMappingURL=", i) || src.startsWith("//# sourceURL=", i)) {
          let end = j
          while (end > i && isHorizSpace(src.charCodeAt(end - 1))) end--
          emitRaw("linecomment", i, end, stack.length, false, -1)
        }
        i = j
        continue
      }
      if (next === 42) {
        const keep =
          src.charCodeAt(i + 2) === 33 ||
          src.startsWith("/*# sourceMappingURL=", i) ||
          src.startsWith("/*# sourceURL=", i)
        let j = i + 2
        let hasNl = false
        let closed = false
        while (j < len) {
          if (src.charCodeAt(j) === 42 && src.charCodeAt(j + 1) === 47) {
            j += 2
            closed = true
            break
          }
          if (isLineTerm(src.charCodeAt(j))) hasNl = true
          j++
        }
        if (!closed) throw new SyntaxError("unterminated block comment")
        if (keep) {
          emitRaw("comment", i, j, stack.length, false, hasNl ? 1 : 0)
          if (hasNl) hadNewline = true
        } else if (hasNl) {
          ws = 2
          hadNewline = true
        } else if (ws === 0) {
          ws = 1
        }
        i = j
        continue
      }
      const regexEnd = canStartRegex ? scanRegex(src, i) : -1
      if (regexEnd !== -1) {
        emit("regex", i, regexEnd, false, false)
        i = regexEnd
        continue
      }
      if (canStartRegex) ok = false
      const opLen = next === 61 ? 2 : 1
      emit("punct", i, i + opLen, true, true)
      i += opLen
      continue
    }

    if (c === 34 || c === 39) {
      const j = scanString(src, i, c)
      if (j === -1) {
        emitRaw("str", i, len, stack.length, afterDot, -1)
        return false
      }
      const isModuleSpec = stack.length === 0 && (modState === MOD.IMPORT || modState === MOD.FROM)
      const isAsAlias = stack.length === 0 && modState === MOD.AS
      emit("str", i, j, isModuleSpec, false)
      if (isAsAlias) modState = MOD.EXPECT_FROM
      i = j
      continue
    }
    if (c === 96) {
      i = scanTemplate(i)
      continue
    }
    if (isDigit(c) || (c === 46 && isDigit(src.charCodeAt(i + 1)))) {
      const j = scanNumber(src, i)
      emit("num", i, j, false, false)
      i = j
      continue
    }
    if (c === 35 && startsIdent(src, i + 1)) {
      const j = scanIdent(src, i + 1)
      emit("private", i, j, false, false)
      i = j
      continue
    }
    if (startsIdent(src, i)) {
      const j = scanIdent(src, i)
      const word = src.slice(i, j)
      const wasHadNewline = hadNewline
      const asi = wasHadNewline && (prevWord === "return" || prevWord === "yield")
      const wasAfterDot = afterDot
      const wasAfterArrow = afterArrow
      const wasBraceIsObj = braceIsObj && !asi
      const wasAfterExportDefault = afterExportDefault
      const wasAsyncExpr = asyncExpr && !wasHadNewline
      const wasAsyncExportDefault = asyncExportDefault && !wasHadNewline
      const wasCanStartRegex = canStartRegex
      const wasPrevWord = prevWord
      const wasMod = stack.length === 0 ? modState : MOD.NONE
      emit("ident", i, j, false, false)
      if (!wasAfterDot && wasMod === MOD.AS) {
        modState = MOD.EXPECT_FROM
      } else if (!wasAfterDot) {
        const isFnExpr =
          (word === "function" || word === "class") &&
          (wasBraceIsObj || wasAfterArrow || (word === "function" && wasAsyncExpr)) &&
          !(wasAfterExportDefault || (word === "function" && wasAsyncExportDefault))
        if (!wasHadNewline && (wasPrevWord === "break" || wasPrevWord === "continue")) {
          canStartRegex = true
        } else if (word === "break" || word === "continue") {
          canStartRegex = true
          prevWord = word
        } else if (isFnExpr) {
          fnExprDepths.push(stack.length)
        } else if (word === "async") {
          asyncExpr = (wasBraceIsObj || wasAfterArrow) && !wasAfterExportDefault
          asyncExportDefault = wasAfterExportDefault
        } else if (word === "default") {
          afterExportDefault = wasPrevWord === "export"
          canStartRegex = true
          braceIsObj = true
          prevWord = "default"
        } else if (word === "export") {
          prevWord = "export"
        } else if (
          word === "of" &&
          !wasCanStartRegex &&
          stack[stack.length - 1] === CTX.PAREN_FOR &&
          wasPrevWord !== "let" && wasPrevWord !== "const" && wasPrevWord !== "var"
        ) {
          canStartRegex = true
          braceIsObj = true
        } else if (REGEX_KEYWORDS.has(word)) {
          canStartRegex = true
          braceIsObj = word !== "else" && word !== "do" && word !== "debugger"
          if (word === "await" && wasPrevWord === "for") prevWord = "for"
          else if (word === "return" || word === "yield") prevWord = word
        } else {
          braceIsObj = word === "const" || word === "let" || word === "var"
          if (word === "if" || word === "while" || word === "for" || word === "with") prevWord = word
        }
        if (stack.length === 0) {
          if (word === "import") modState = MOD.IMPORT
          else if (word === "export") modState = MOD.EXPORT
          else if (wasMod === MOD.IMPORT) modState = MOD.CLAUSE
          else if (wasMod === MOD.CLAUSE) modState = word === "from" ? MOD.FROM : word === "as" ? MOD.AS : MOD.CLAUSE
          else if (wasMod === MOD.EXPECT_FROM && word === "from") modState = MOD.FROM
        }
      }
      i = j
      continue
    }

    if (c === 40 || c === 91 || c === 123) {
      const asiBlock = c === 123 && hadNewline && (prevWord === "return" || prevWord === "yield")
      const wasPrevWord = prevWord
      const wasBraceIsObj = braceIsObj
      if (stack.length === 0) {
        modState = c === 123 && (modState === MOD.IMPORT || modState === MOD.EXPORT || modState === MOD.CLAUSE) ? MOD.CLAUSE : MOD.NONE
      }
      if (c === 40) {
        const parenCtx =
          wasPrevWord === "for"
            ? CTX.PAREN_FOR
            : wasPrevWord === "if" || wasPrevWord === "while" || wasPrevWord === "with"
              ? CTX.PAREN_COND
              : CTX.PAREN_EXPR
        emit("punct", i, i + 1, true, true, parenCtx)
        stack.push(parenCtx)
      } else if (c === 91) {
        emit("punct", i, i + 1, true, true, CTX.BRACKET)
        stack.push(CTX.BRACKET)
      } else {
        const isFnBody = fnExprDepths.length > 0 && fnExprDepths[fnExprDepths.length - 1] === stack.length
        if (isFnBody) fnExprDepths.pop()
        const braceCtx = isFnBody ? CTX.BRACE_FN_EXPR : wasBraceIsObj && !asiBlock ? CTX.BRACE_OBJ : CTX.BRACE_BLOCK
        emit("punct", i, i + 1, true, false, braceCtx)
        stack.push(braceCtx)
      }
      ternaries.push(0)
      i++
      continue
    }

    if (c === 41 || c === 93 || c === 125) {
      while (fnExprDepths.length > 0 && fnExprDepths[fnExprDepths.length - 1] >= stack.length) fnExprDepths.pop()
      const ctx = stack.pop()
      if (ctx === undefined || !closerMatches(c, ctx)) ok = false
      if (ternaries.length > 1) ternaries.pop()
      if (c === 125 && ctx === CTX.TEMPLATE) {
        i = scanTemplate(i)
        continue
      }
      const nextMod = c === 125 && stack.length === 0 && modState === MOD.CLAUSE ? MOD.EXPECT_FROM : MOD.NONE
      const nextRegex =
        c === 41
          ? ctx === CTX.PAREN_COND || ctx === CTX.PAREN_FOR || ctx === CTX.PAREN_FOR_SEMI
          : c === 125 && ctx !== CTX.BRACE_OBJ && ctx !== CTX.BRACE_FN_EXPR
      emit("punct", i, i + 1, nextRegex, false)
      if (stack.length === 0) modState = nextMod
      i++
      continue
    }

    const s4 = src.slice(i, i + 4)
    const s3 = src.slice(i, i + 3)
    const s2 = src.slice(i, i + 2)
    const tokLen =
      s4 === ">>>="
        ? 4
        : s3 === "..." || THREE_CHAR_OPS.has(s3)
          ? 3
          : s2 === "=>" || s2 === "++" || s2 === "--" || TWO_CHAR_OPS.has(s2) || (s2 === "?." && !isDigit(src.charCodeAt(i + 2)))
            ? 2
            : 1
    const tok = src.slice(i, i + tokLen)
    const wasMod = stack.length === 0 ? modState : MOD.NONE
    if (tok === "," || tok === ";" || tok === ":") {
      while (fnExprDepths.length > 0 && fnExprDepths[fnExprDepths.length - 1] === stack.length) fnExprDepths.pop()
    }
    if (tok === "." || tok === "?.") {
      emit("punct", i, i + tokLen, tok === "?.", false)
      afterDot = true
    } else if (tok === "++" || tok === "--") {
      const isPrefix = canStartRegex || hadNewline
      emit("punct", i, i + tokLen, isPrefix, isPrefix)
    } else if (tok === ";") {
      if (stack[stack.length - 1] === CTX.PAREN_FOR) stack[stack.length - 1] = CTX.PAREN_FOR_SEMI
      emit("punct", i, i + tokLen, true, false)
    } else if (tok === "=>") {
      emit("punct", i, i + tokLen, true, false)
      afterArrow = true
    } else if (tok === "?") {
      ternaries[ternaries.length - 1]++
      emit("punct", i, i + tokLen, true, true)
    } else if (tok === ":") {
      const isObj =
        ternaries[ternaries.length - 1] > 0 ? (ternaries[ternaries.length - 1]--, true) : stack[stack.length - 1] === CTX.BRACE_OBJ
      emit("punct", i, i + tokLen, true, isObj)
    } else {
      emit("punct", i, i + tokLen, true, true)
    }
    if (
      (tok === "*" && (wasMod === MOD.IMPORT || wasMod === MOD.EXPORT || wasMod === MOD.CLAUSE)) ||
      (tok === "," && wasMod === MOD.CLAUSE)
    ) {
      modState = MOD.CLAUSE
    }
    i += tokLen
  }

  return ok && stack.length === 0
}

const isWordEnd = (kind) => kind === "ident" || kind === "num" || kind === "private" || kind === "regex"
const isWordStart = (kind) => kind === "ident" || kind === "num" || kind === "private"

function needsSpace(prev, prevKind, prevTail, next, nextKind) {
  if (isWordEnd(prevKind) && isWordStart(nextKind)) return true
  const prevLast = prev.charCodeAt(prev.length - 1)
  const nextFirst = next.charCodeAt(0)
  if (nextFirst === 46 && (prevKind === "num" || prev === "?" || prev === ".")) return true
  if (prevLast === 43 && nextFirst === 43) return true // `+` + `+` / `++`
  if (prevLast === 45 && nextFirst === 45) return true // `-` + `-` / `--`
  if (prevLast === 47 && prevKind !== "comment" && (nextFirst === 47 || nextFirst === 42)) return true // `/` + `/` or `*`
  if (prevLast === 60 && next === "!") return true // `<` + `!--`
  if (prevTail.endsWith("<!") && nextFirst === 45) return true // `<!` + `--` / `-`
  if (prevTail.endsWith("--") && nextFirst === 62) return true // `--` + `>`
  return false
}

const canDropNewline = (prev, prevKind, next, nextKind) =>
  prevKind !== "linecomment" &&
  nextKind !== "linecomment" &&
  next !== "++" &&
  next !== "--" &&
  (NO_ASI_AFTER.has(prev) ||
    (prevKind === "tpl" && prev.endsWith("${")) ||
    NO_ASI_BEFORE.has(next) ||
    (nextKind === "tpl" && next.charCodeAt(0) === 125))

// Deterministic, idempotent, token-aware JS comment and whitespace minifier.
// Preserves strings, templates, regex literals, `//# sourceMappingURL=`, `/*# sourceMappingURL=`,
// `/*! ... */` license banners, required token-boundary spaces, and every ASI-significant newline.
// Returns `src` unchanged if the scanner encounters malformed or unterminated syntax.
export function minifyJs(src) {
  const parts = []
  let prev = ""
  let prevKind = ""
  let tail = ""
  try {
    const ok = scanJs(src, (kind, text, _start, _end, ws) => {
      let emittedSep = false
      if (prevKind && ws > 0) {
        const sep = needsSpace(prev, prevKind, tail, text, kind)
        if (ws === 1) {
          if (sep) { parts.push(" "); emittedSep = true }
        } else if (sep || !canDropNewline(prev, prevKind, text, kind)) {
          parts.push("\n")
          emittedSep = true
        }
      }
      parts.push(text)
      prev = text
      prevKind = kind
      tail = emittedSep ? text.slice(-3) : (tail + text).slice(-3)
    })
    return ok ? parts.join("") : src
  } catch {
    return src
  }
}
