// Exports the non-core provider marks and file-type badges omitted from `opencode-web` under
// `rune-theme-opencode/slim-web-icons` into static JSON packs (`provider-icons.json` and
// `file-icons.json`) matching `register_provider_icons_json` and `register_file_icons_json`,
// and validates every icon, alias chain, SVG fragment, and limit against `pack.rs`.
// Usage: node (or bun) scripts/web-icons.mjs <rune-theme-opencode dir> <out dir>
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [pkgDir, outDir] = process.argv.slice(2);
if (!pkgDir || !outDir) {
  throw new Error("usage: node scripts/web-icons.mjs <rune-theme-opencode dir> <out dir>");
}

// Limits mirrored from `rune-theme-opencode/src/pack.rs`.
const MAX_PACK_JSON_BYTES = 2 * 1024 * 1024;
const MAX_NAME_BYTES = 128;
const MAX_BODY_BYTES = 64 * 1024;
const MAX_DYNAMIC_ICONS = 1024;
const MAX_LEAKED_BYTES = 2 * 1024 * 1024;
const MAX_DYNAMIC_MAPPINGS = 2048;
const MAX_VIEW_BOX = 16_384;
const MAX_ALIAS_DEPTH = 64;
const MAX_SVG_DEPTH = 32;
// Conservative 64-bit `size_of::<rune::Icon>()` upper bound (`(&str, f32, &str)` = 40 B; 20 B on wasm32).
const ICON_STRUCT_BYTES = 40;

const ALLOWED_TAGS = new Set([
  "path",
  "rect",
  "circle",
  "ellipse",
  "line",
  "polygon",
  "polyline",
  "g",
  "defs",
  "clipPath",
  "mask",
  "linearGradient",
  "radialGradient",
  "stop",
  "use",
]);
const SHAPE_TAGS = new Set(["path", "rect", "circle", "ellipse", "line", "polygon", "polyline", "use"]);
const CORE_FILE_ICONS = new Set(["document", "folder", "folder-open"]);

function utf8Len(s) {
  return Buffer.byteLength(s, "utf8");
}

function isWs(code) {
  return code === 32 || code === 9 || code === 10 || code === 13;
}

function isIdentStart(code) {
  return (code >= 65 && code <= 90) || (code >= 97 && code <= 122) || code === 95;
}

function isIdentContinue(code) {
  return isIdentStart(code) || (code >= 48 && code <= 57);
}

function skipWsAndComments(src, pos) {
  const n = src.length;
  let i = pos;
  while (i < n) {
    while (i < n && isWs(src.charCodeAt(i))) i++;
    if (i + 1 < n && src[i] === "/" && src[i + 1] === "/") {
      i += 2;
      while (i < n && src[i] !== "\n") i++;
      continue;
    }
    if (i + 1 < n && src[i] === "/" && src[i + 1] === "*") {
      i += 2;
      let depth = 1;
      while (i < n && depth > 0) {
        if (i + 1 < n && src[i] === "/" && src[i + 1] === "*") {
          depth++;
          i += 2;
        } else if (i + 1 < n && src[i] === "*" && src[i + 1] === "/") {
          depth--;
          i += 2;
        } else {
          i++;
        }
      }
      continue;
    }
    break;
  }
  return i;
}

function readIdent(src, pos) {
  const i = skipWsAndComments(src, pos);
  if (i >= src.length || !isIdentStart(src.charCodeAt(i))) {
    throw new Error(`expected identifier at offset ${i}`);
  }
  let end = i + 1;
  while (end < src.length && isIdentContinue(src.charCodeAt(end))) end++;
  return { value: src.slice(i, end), end };
}

function readRustString(src, pos) {
  const i = skipWsAndComments(src, pos);
  if (i >= src.length) throw new Error(`expected Rust string literal at offset ${i}`);
  if (src[i] === "r" && (src[i + 1] === '"' || src[i + 1] === "#")) {
    let hashes = 0;
    let j = i + 1;
    while (j < src.length && src[j] === "#") {
      hashes++;
      j++;
    }
    if (src[j] !== '"') throw new Error(`malformed raw string literal at offset ${i}`);
    const contentStart = j + 1;
    const closer = '"' + "#".repeat(hashes);
    const closeIdx = src.indexOf(closer, contentStart);
    if (closeIdx < 0) throw new Error(`unterminated raw string literal at offset ${i}`);
    return { value: src.slice(contentStart, closeIdx), end: closeIdx + closer.length };
  }
  if (src[i] === '"') {
    let out = "";
    let j = i + 1;
    while (j < src.length) {
      const ch = src[j];
      if (ch === '"') return { value: out, end: j + 1 };
      if (ch === "\\") {
        j++;
        if (j >= src.length) throw new Error(`unterminated escape at offset ${i}`);
        const esc = src[j];
        if (esc === "n") { out += "\n"; j++; }
        else if (esc === "r") { out += "\r"; j++; }
        else if (esc === "t") { out += "\t"; j++; }
        else if (esc === "0") { out += "\0"; j++; }
        else if (esc === "\\" || esc === '"' || esc === "'") { out += esc; j++; }
        else if (esc === "x") {
          const hex = src.slice(j + 1, j + 3);
          if (!/^[0-9a-fA-F]{2}$/.test(hex)) throw new Error(`invalid \\x escape at offset ${j}`);
          out += String.fromCharCode(Number.parseInt(hex, 16));
          j += 3;
        } else if (esc === "u" && src[j + 1] === "{") {
          const endBrace = src.indexOf("}", j + 2);
          if (endBrace < 0) throw new Error(`unterminated \\u{} escape at offset ${j}`);
          const hex = src.slice(j + 2, endBrace).replaceAll("_", "");
          out += String.fromCodePoint(Number.parseInt(hex, 16));
          j = endBrace + 1;
        } else if (esc === "\n" || esc === "\r") {
          while (j < src.length && isWs(src.charCodeAt(j))) j++;
        } else {
          throw new Error(`unsupported Rust string escape \\${esc} at offset ${j}`);
        }
      } else {
        out += ch;
        j++;
      }
    }
    throw new Error(`unterminated string literal at offset ${i}`);
  }
  throw new Error(`expected Rust string literal at offset ${i}, got ${JSON.stringify(src.slice(i, i + 16))}`);
}

function readNumber(src, pos) {
  const i = skipWsAndComments(src, pos);
  const m = /^[0-9][0-9_]*(?:\.[0-9_]+)?(?:[eE][+-]?[0-9_]+)?(?:f32|f64)?/.exec(src.slice(i));
  if (!m) throw new Error(`expected numeric literal at offset ${i}`);
  const raw = m[0].replace(/(?:f32|f64)$/, "").replaceAll("_", "");
  const num = Number(raw);
  if (!Number.isFinite(num)) throw new Error(`non-finite number ${m[0]} at offset ${i}`);
  return { value: num, end: i + m[0].length };
}

function findMatchingDelim(src, openPos, openChar, closeChar) {
  let depth = 0;
  let i = openPos;
  const n = src.length;
  while (i < n) {
    i = skipWsAndComments(src, i);
    if (i >= n) break;
    const ch = src[i];
    if (ch === '"' || (ch === "r" && (src[i + 1] === '"' || src[i + 1] === "#"))) {
      i = readRustString(src, i).end;
      continue;
    }
    if (ch === openChar) depth++;
    else if (ch === closeChar) {
      depth--;
      if (depth === 0) return i;
    }
    i++;
  }
  throw new Error(`unclosed ${openChar}...${closeChar} starting at offset ${openPos}`);
}

function parseCatalogDefs(src, label) {
  const consts = new Map();
  const constRe = /\bconst\s+([A-Z0-9_]+)\s*:\s*&str\s*=/g;
  for (const m of src.matchAll(constRe)) {
    const name = m[1];
    const { value } = readRustString(src, m.index + m[0].length);
    consts.set(name, value);
  }
  // `static_body!(NAME, br"...")` declares the same kind of body const from a byte string literal.
  const staticBodyRe = /\bstatic_body!\s*\(\s*([A-Z0-9_]+)\s*,\s*b/g;
  for (const m of src.matchAll(staticBodyRe)) {
    const { value } = readRustString(src, m.index + m[0].length);
    consts.set(m[1], value);
  }

  const icons = new Map();
  const staticRe = /\bstatic\s+([A-Z0-9_]+)\s*:\s*Icon\s*=\s*Icon\s*\{/g;
  for (const m of src.matchAll(staticRe)) {
    const ident = m[1];
    const openBrace = m.index + m[0].length - 1;
    const closeBrace = findMatchingDelim(src, openBrace, "{", "}");
    let i = openBrace + 1;
    let name;
    let view;
    let body;
    while (i < closeBrace) {
      i = skipWsAndComments(src, i);
      if (i >= closeBrace) break;
      const field = readIdent(src, i);
      i = skipWsAndComments(src, field.end);
      if (src[i] !== ":") throw new Error(`${label}: expected ':' after field ${field.value} in ${ident}`);
      i = skipWsAndComments(src, i + 1);
      if (field.value === "name") {
        const parsed = readRustString(src, i);
        name = parsed.value;
        i = parsed.end;
      } else if (field.value === "view") {
        const parsed = readNumber(src, i);
        view = parsed.value;
        i = parsed.end;
      } else if (field.value === "body") {
        if (src[i] === '"' || (src[i] === "r" && (src[i + 1] === '"' || src[i + 1] === "#"))) {
          const parsed = readRustString(src, i);
          body = parsed.value;
          i = parsed.end;
        } else {
          const ref = readIdent(src, i);
          if (!consts.has(ref.value)) {
            throw new Error(`${label}: ${ident} references unknown body const ${ref.value}`);
          }
          body = consts.get(ref.value);
          i = ref.end;
        }
      } else {
        throw new Error(`${label}: unexpected Icon field ${field.value} in ${ident}`);
      }
      i = skipWsAndComments(src, i);
      if (src[i] === ",") i++;
    }
    if (typeof name !== "string" || typeof view !== "number" || typeof body !== "string") {
      throw new Error(`${label}: incomplete Icon definition for ${ident}`);
    }
    icons.set(ident, { name, view, body });
  }
  return icons;
}

function extractArraySlice(src, pattern, label) {
  const m = pattern.exec(src);
  if (!m) throw new Error(`missing ${label}`);
  const openBracket = m.index + m[0].length - 1;
  const closeBracket = findMatchingDelim(src, openBracket, "[", "]");
  return src.slice(openBracket + 1, closeBracket);
}

// ── Pack validation (exact parity with `rune-theme-opencode/src/pack.rs`) ────

function isXmlWs(code) {
  return code === 32 || code === 9 || code === 10 || code === 13;
}

function isAsciiAlpha(code) {
  return (code >= 65 && code <= 90) || (code >= 97 && code <= 122);
}

function isNameByte(code) {
  return isAsciiAlpha(code) || (code >= 48 && code <= 57) || code === 58 || code === 95 || code === 45;
}

const F32_MAX = 3.4028235e38;
const PATH_CMD_ARGS = {
  M: 2,
  L: 2,
  T: 2,
  H: 1,
  V: 1,
  C: 6,
  S: 4,
  Q: 4,
};
const SVG_NUM_TOKEN_RE = /[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?/g;
const SVG_SINGLE_NUM_RE = /^\s*([+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?)\s*(%|[a-zA-Z]*)\s*$/;
const SVG_TRANSFORM_FN_RE = /([a-zA-Z]+)\s*\(([^)]*)\)/g;
const GEOM_ATTRS = new Set([
  "x",
  "y",
  "x1",
  "y1",
  "x2",
  "y2",
  "cx",
  "cy",
  "r",
  "rx",
  "ry",
  "width",
  "height",
  "dx",
  "dy",
  "fx",
  "fy",
  "stroke-width",
  "stroke-miterlimit",
]);
const OPACITY_ATTRS = new Set(["opacity", "fill-opacity", "stroke-opacity", "stop-opacity", "offset"]);
const TRANSFORM_ATTRS = new Set(["transform", "gradientTransform"]);
const HIGH_PREC_TRANSFORMS = new Set(["matrix", "rotate", "scale", "skewX", "skewY"]);

function isAsciiDigit(code) {
  return code >= 48 && code <= 57;
}

function createPathLexer(d) {
  const n = d.length;
  let i = 0;

  const skipWs = () => {
    while (i < n) {
      const c = d.charCodeAt(i);
      if (c === 32 || c === 9 || c === 10 || c === 13 || c === 12) i++;
      else break;
    }
  };
  const skipCommaWs = () => {
    skipWs();
    if (i < n && d[i] === ",") {
      i++;
      skipWs();
    }
  };
  const atNumber = () => {
    if (i >= n) return false;
    const c = d.charCodeAt(i);
    return isAsciiDigit(c) || c === 46 || c === 45 || c === 43;
  };
  const digits = () => {
    const start = i;
    while (i < n && isAsciiDigit(d.charCodeAt(i))) i++;
    return i - start;
  };
  const readNumber = () => {
    const start = i;
    if (i < n && (d[i] === "-" || d[i] === "+")) i++;
    let mantissa = digits();
    if (i < n && d[i] === ".") {
      i++;
      mantissa += digits();
    }
    if (mantissa === 0) {
      i = start;
      return null;
    }
    if (i < n && (d[i] === "e" || d[i] === "E")) {
      const mark = i;
      i++;
      if (i < n && (d[i] === "-" || d[i] === "+")) i++;
      if (digits() === 0) i = mark;
    }
    const raw = d.slice(start, i);
    const val = Number(raw);
    if (!Number.isFinite(val) || Math.abs(val) > F32_MAX) return null;
    skipCommaWs();
    return { raw, val };
  };
  const readFlag = () => {
    if (i >= n || (d[i] !== "0" && d[i] !== "1")) return null;
    const ch = d[i++];
    skipCommaWs();
    return ch;
  };

  return {
    done: () => i >= n,
    peekCode: () => d.charCodeAt(i),
    takeChar: () => d[i++],
    skipWs,
    skipCommaWs,
    atNumber,
    readNumber,
    readFlag,
  };
}

function validateSvgPath(d) {
  const lex = createPathLexer(d);
  let cmd = "";
  let count = 0;

  lex.skipWs();
  while (!lex.done()) {
    if (isAsciiAlpha(lex.peekCode())) {
      cmd = lex.takeChar();
      if (count === 0 && cmd !== "M" && cmd !== "m") return false;
      lex.skipWs();
    } else if (!lex.atNumber() || cmd === "" || cmd === "Z" || cmd === "z") {
      return false;
    }
    const upper = cmd.toUpperCase();
    if (upper === "Z") {
      // no args
    } else if (upper === "A") {
      if (
        !lex.readNumber() ||
        !lex.readNumber() ||
        !lex.readNumber() ||
        lex.readFlag() === null ||
        lex.readFlag() === null ||
        !lex.readNumber() ||
        !lex.readNumber()
      ) {
        return false;
      }
    } else {
      const arity = PATH_CMD_ARGS[upper];
      if (!arity) return false;
      for (let k = 0; k < arity; k++) {
        if (!lex.readNumber()) return false;
      }
      if (upper === "M") cmd = cmd === "m" ? "l" : "L";
    }
    count++;
    lex.skipCommaWs();
  }
  return count > 0;
}

function formatSvgNumber(val, decimals, raw) {
  // Keep huge magnitudes as-is so `toFixed` never emits scientific notation or rounds integer bits.
  if (!Number.isFinite(val) || Math.abs(val) >= 1e15) return raw;
  let s = val.toFixed(decimals);
  if (s.includes("e") || s.includes("E")) return raw;
  if (decimals > 0) {
    s = s.replace(/(\.\d*?[1-9])0+$/, "$1").replace(/\.0+$/, "");
  }
  return s === "-0" ? "0" : s;
}

function compactSvgPath(d, decimals) {
  const lex = createPathLexer(d);
  let cmd = "";
  let count = 0;
  let out = "";
  let prev = "";

  const emitNum = (tok) => {
    const s = formatSvgNumber(tok.val, decimals, tok.raw);
    // Omit separators after a command letter, before `-`, and after single-digit arc flags
    // (accepted by `pack.rs::PathLexer`, `rune-svg::NumCursor`, and `rune-shape::Lexer`).
    if (prev === "num" && s[0] !== "-") out += " ";
    out += s;
    prev = "num";
  };
  const emitFlag = (ch) => {
    if (prev === "num") out += " ";
    out += ch;
    prev = "flag";
  };

  lex.skipWs();
  while (!lex.done()) {
    if (isAsciiAlpha(lex.peekCode())) {
      cmd = lex.takeChar();
      if (count === 0 && cmd !== "M" && cmd !== "m") return d;
      lex.skipWs();
      out += cmd;
      prev = "cmd";
    } else if (!lex.atNumber() || cmd === "" || cmd === "Z" || cmd === "z") {
      return d;
    }
    const upper = cmd.toUpperCase();
    if (upper === "Z") {
      // no args
    } else if (upper === "A") {
      const rx = lex.readNumber();
      const ry = lex.readNumber();
      const rot = lex.readNumber();
      const large = lex.readFlag();
      const sweep = lex.readFlag();
      const x = lex.readNumber();
      const y = lex.readNumber();
      if (!rx || !ry || !rot || large === null || sweep === null || !x || !y) return d;
      emitNum(rx);
      emitNum(ry);
      emitNum(rot);
      emitFlag(large);
      emitFlag(sweep);
      emitNum(x);
      emitNum(y);
    } else {
      const arity = PATH_CMD_ARGS[upper];
      if (!arity) return d;
      for (let k = 0; k < arity; k++) {
        const tok = lex.readNumber();
        if (!tok) return d;
        emitNum(tok);
      }
      if (upper === "M") cmd = cmd === "m" ? "l" : "L";
    }
    count++;
    lex.skipCommaWs();
  }
  return count > 0 ? out : d;
}

function compactNumberList(raw, decimals, spaceBeforeNeg) {
  let out = "";
  let idx = 0;
  let lastEnd = 0;
  SVG_NUM_TOKEN_RE.lastIndex = 0;
  for (;;) {
    const m = SVG_NUM_TOKEN_RE.exec(raw);
    if (!m) break;
    if (!/^[\s,]*$/.test(raw.slice(lastEnd, m.index))) return raw;
    const tok = m[0];
    const val = Number(tok);
    if (!Number.isFinite(val)) return raw;
    const s = formatSvgNumber(val, decimals, tok);
    if (idx > 0 && (spaceBeforeNeg || s[0] !== "-")) out += " ";
    out += s;
    lastEnd = m.index + tok.length;
    idx++;
  }
  if (idx === 0 || !/^[\s,]*$/.test(raw.slice(lastEnd))) return raw;
  return out;
}

function compactSingleNumber(raw, decimals, preservePositive) {
  const m = SVG_SINGLE_NUM_RE.exec(raw);
  if (!m) return raw;
  const val = Number(m[1]);
  if (!Number.isFinite(val)) return raw;
  const s = formatSvgNumber(val, decimals, m[1]);
  if (preservePositive && val > 0 && Number(s) <= 0) return raw;
  return s + m[2];
}

function compactViewBox(raw, decimals) {
  const parts = raw.trim().split(/[\s,]+/).filter(Boolean);
  if (parts.length !== 4) return raw;
  const nums = parts.map((tok) => ({ tok, val: Number(tok) }));
  if (nums.some((entry) => !Number.isFinite(entry.val))) return raw;
  const formatted = nums.map((entry) => formatSvgNumber(entry.val, decimals, entry.tok));
  if ((nums[2].val > 0 && Number(formatted[2]) <= 0) || (nums[3].val > 0 && Number(formatted[3]) <= 0)) {
    return raw;
  }
  // `rune-svg::xml::parse_view_box` splits only on whitespace/commas, never on `-`.
  return formatted.join(" ");
}

function compactTransform(raw, decimals) {
  let out = "";
  let lastEnd = 0;
  SVG_TRANSFORM_FN_RE.lastIndex = 0;
  for (;;) {
    const m = SVG_TRANSFORM_FN_RE.exec(raw);
    if (!m) break;
    if (!/^[\s,]*$/.test(raw.slice(lastEnd, m.index))) return raw;
    const fn = m[1];
    if (fn !== "translate" && !HIGH_PREC_TRANSFORMS.has(fn)) return raw;
    // Keep 4 decimals on linear/angle transforms so cos/sin/scale factors in `[-1, 1]` stay accurate.
    const fnDecimals = HIGH_PREC_TRANSFORMS.has(fn) ? Math.max(decimals, 4) : decimals;
    const args = compactNumberList(m[2], fnDecimals, false);
    out += `${fn}(${args})`;
    lastEnd = m.index + m[0].length;
  }
  if (lastEnd === 0 || !/^[\s,]*$/.test(raw.slice(lastEnd))) return raw;
  return out;
}

function compactSvgBody(body, view) {
  // Never strip inter-tag whitespace if `<text` appears (also forbidden by `ALLOWED_TAGS`).
  if (body.includes("<text")) return body;
  const decimals = view <= 64 ? 2 : view <= 512 ? 1 : 0;
  const n = body.length;
  let i = 0;
  let out = "";

  while (i < n) {
    while (i < n && isXmlWs(body.charCodeAt(i))) i++;
    if (i >= n) break;
    if (body[i] !== "<") return body;
    i++;
    if (i >= n || body[i] === "!" || body[i] === "?") return body;

    const isClose = body[i] === "/";
    if (isClose) i++;
    const nameStart = i;
    if (i >= n || !isAsciiAlpha(body.charCodeAt(i))) return body;
    while (i < n && isNameByte(body.charCodeAt(i))) i++;
    const tag = body.slice(nameStart, i);

    if (isClose) {
      while (i < n && isXmlWs(body.charCodeAt(i))) i++;
      if (i >= n || body[i] !== ">") return body;
      i++;
      out += `</${tag}>`;
      continue;
    }

    const attrs = [];
    let selfClose = false;
    for (;;) {
      while (i < n && isXmlWs(body.charCodeAt(i))) i++;
      if (i >= n) return body;
      if (body[i] === ">") {
        i++;
        break;
      }
      if (body[i] === "/" && body[i + 1] === ">") {
        selfClose = true;
        i += 2;
        break;
      }
      const attrStart = i;
      if (!isAsciiAlpha(body.charCodeAt(i))) return body;
      while (i < n && isNameByte(body.charCodeAt(i))) i++;
      const name = body.slice(attrStart, i);
      while (i < n && isXmlWs(body.charCodeAt(i))) i++;
      if (i >= n || body[i] !== "=") return body;
      i++;
      while (i < n && isXmlWs(body.charCodeAt(i))) i++;
      if (i >= n || (body[i] !== '"' && body[i] !== "'")) return body;
      const quote = body[i++];
      const valStart = i;
      while (i < n && body[i] !== quote) i++;
      if (i >= n) return body;
      attrs.push({ name, quote, val: body.slice(valStart, i) });
      i++;
    }

    // Gradients default to `objectBoundingBox` where unitless coordinates live in `[0, 1]`.
    const isObbGrad =
      (tag === "linearGradient" || tag === "radialGradient") &&
      !attrs.some((a) => a.name === "gradientUnits" && a.val.trim() === "userSpaceOnUse");
    const geomDecimals = isObbGrad ? Math.max(decimals, 3) : decimals;

    out += `<${tag}`;
    for (const a of attrs) {
      let val = a.val;
      if (tag === "path" && a.name === "d") {
        val = compactSvgPath(val, decimals);
      } else if (TRANSFORM_ATTRS.has(a.name)) {
        val = compactTransform(val, geomDecimals);
      } else if (OPACITY_ATTRS.has(a.name)) {
        val = compactSingleNumber(val, 3, false);
      } else if (a.name === "viewBox") {
        val = compactViewBox(val, decimals);
      } else if (a.name === "points") {
        val = compactNumberList(val, decimals, false);
      } else if (GEOM_ATTRS.has(a.name)) {
        val = compactSingleNumber(val, geomDecimals, a.name === "stroke-width");
      }
      out += ` ${a.name}=${a.quote}${val}${a.quote}`;
    }
    out += selfClose ? "/>" : ">";
  }

  return utf8Len(out) < utf8Len(body) ? out : body;
}

function validateSvgBody(label, body) {
  const byteLen = utf8Len(body);
  if (byteLen === 0 || byteLen > MAX_BODY_BYTES || body.includes("\0")) {
    throw new Error(`icon ${JSON.stringify(label)} has invalid SVG body length/NUL`);
  }
  const n = body.length;
  let i = 0;
  const stack = [];
  let hasShape = false;

  while (i < n) {
    while (i < n && isXmlWs(body.charCodeAt(i))) i++;
    if (i >= n) break;
    if (body[i] !== "<") {
      throw new Error(`icon ${JSON.stringify(label)} contains unexpected text outside SVG tags`);
    }
    i++;
    if (i >= n) throw new Error(`icon ${JSON.stringify(label)} has truncated SVG tag`);
    if (body[i] === "!" || body[i] === "?") {
      throw new Error(`icon ${JSON.stringify(label)} contains disallowed SVG comment or PI`);
    }
    const isClose = body[i] === "/";
    if (isClose) i++;
    const nameStart = i;
    if (i >= n || !isAsciiAlpha(body.charCodeAt(i))) {
      throw new Error(`icon ${JSON.stringify(label)} has invalid SVG tag name`);
    }
    while (i < n && isNameByte(body.charCodeAt(i))) i++;
    const tag = body.slice(nameStart, i);
    if (!ALLOWED_TAGS.has(tag)) {
      throw new Error(`icon ${JSON.stringify(label)} uses disallowed SVG tag <${tag}>`);
    }
    if (isClose) {
      while (i < n && isXmlWs(body.charCodeAt(i))) i++;
      if (i >= n || body[i] !== ">") {
        throw new Error(`icon ${JSON.stringify(label)} has malformed closing tag </${tag}>`);
      }
      i++;
      if (stack.pop() !== tag) {
        throw new Error(`icon ${JSON.stringify(label)} has mismatched closing tag </${tag}>`);
      }
      continue;
    }

    let selfClose = false;
    let sawPathD = false;
    for (;;) {
      while (i < n && isXmlWs(body.charCodeAt(i))) i++;
      if (i >= n) throw new Error(`icon ${JSON.stringify(label)} has unclosed tag <${tag}>`);
      if (body[i] === ">") {
        i++;
        break;
      }
      if (body[i] === "/" && body[i + 1] === ">") {
        selfClose = true;
        i += 2;
        break;
      }
      const attrStart = i;
      if (!isAsciiAlpha(body.charCodeAt(i))) {
        throw new Error(`icon ${JSON.stringify(label)} has malformed attribute in <${tag}>`);
      }
      while (i < n && isNameByte(body.charCodeAt(i))) i++;
      const attrName = body.slice(attrStart, i);
      if (attrName.length >= 2 && attrName.slice(0, 2).toLowerCase() === "on") {
        throw new Error(`icon ${JSON.stringify(label)} uses disallowed attribute ${attrName}`);
      }
      while (i < n && isXmlWs(body.charCodeAt(i))) i++;
      if (i >= n || body[i] !== "=") {
        throw new Error(`icon ${JSON.stringify(label)} missing '=' after attribute ${attrName}`);
      }
      i++;
      while (i < n && isXmlWs(body.charCodeAt(i))) i++;
      if (i >= n || (body[i] !== '"' && body[i] !== "'")) {
        throw new Error(`icon ${JSON.stringify(label)} has unquoted attribute ${attrName}`);
      }
      const quote = body[i++];
      const valStart = i;
      while (i < n && body[i] !== quote) i++;
      if (i >= n) throw new Error(`icon ${JSON.stringify(label)} has unclosed quote in ${attrName}`);
      const val = body.slice(valStart, i);
      i++;

      const lowerAttr = attrName.toLowerCase();
      if ((lowerAttr === "href" || lowerAttr === "xlink:href") && !val.trim().startsWith("#")) {
        throw new Error(`icon ${JSON.stringify(label)} has non-local ${attrName} reference`);
      }
      if (tag === "path" && attrName === "d") {
        if (!validateSvgPath(val)) {
          throw new Error(`icon ${JSON.stringify(label)} has invalid SVG path data`);
        }
        sawPathD = true;
      }
    }

    if (tag === "path" && !sawPathD) {
      throw new Error(`icon ${JSON.stringify(label)} has <path> without d attribute`);
    }
    if (SHAPE_TAGS.has(tag)) hasShape = true;
    if (!selfClose) {
      if (stack.length >= MAX_SVG_DEPTH) {
        throw new Error(`icon ${JSON.stringify(label)} exceeds max SVG nesting depth`);
      }
      stack.push(tag);
    }
  }

  if (stack.length > 0) throw new Error(`icon ${JSON.stringify(label)} has unclosed SVG tags`);
  if (!hasShape) throw new Error(`icon ${JSON.stringify(label)} contains no SVG shape elements`);
}

function validateName(kind, name) {
  const len = utf8Len(name);
  if (len === 0 || len > MAX_NAME_BYTES) {
    throw new Error(`${kind} ${JSON.stringify(name)} has invalid length (${len})`);
  }
}

function validateMappingKey(kind, key) {
  validateName(kind, key);
  validateName(`${kind} (lowercased)`, key.toLowerCase());
}

function validateView(label, view) {
  if (typeof view !== "number") {
    throw new Error(`icon ${JSON.stringify(label)} has non-numeric view ${view}`);
  }
  const v32 = Math.fround(view);
  if (!Number.isFinite(v32) || v32 <= 0 || v32 > MAX_VIEW_BOX) {
    throw new Error(`icon ${JSON.stringify(label)} has invalid f32 view ${view} (f32=${v32})`);
  }
}

// ── Provider icons (`provider-icons.json`) ───────────────────────────────────

function buildProviderPack(catalogSrc) {
  const icons = parseCatalogDefs(catalogSrc, "provider_icons/catalog.rs");
  const coreSlice = extractArraySlice(
    catalogSrc,
    /#\[cfg\(feature\s*=\s*"slim-web-icons"\)\]\s*pub\(super\)\s+const\s+NAMES\s*:\s*&\[&str\]\s*=\s*&\[/,
    "slim-web-icons NAMES",
  );
  const coreNames = new Set();
  for (let i = 0; i < coreSlice.length; ) {
    i = skipWsAndComments(coreSlice, i);
    if (i >= coreSlice.length) break;
    const s = readRustString(coreSlice, i);
    coreNames.add(s.value);
    i = skipWsAndComments(coreSlice, s.end);
    if (coreSlice[i] === ",") i++;
  }
  if (coreNames.size === 0) throw new Error("provider_icons/catalog.rs: parsed 0 slim-web-icons NAMES");

  const extraSlice = extractArraySlice(
    catalogSrc,
    /pub\(in crate::provider_icons\)\s+static\s+EXTRA_ICONS\s*:\s*&\[\(&Icon,\s*Option<&str>\)\]\s*=\s*&\[/,
    "EXTRA_ICONS",
  );

  const pack = {};
  const defIds = new Set();
  const aliasMap = new Map();
  let defCount = 0;
  let aliasCount = 0;
  let leakedBytes = 0;

  for (let i = 0; i < extraSlice.length; ) {
    i = skipWsAndComments(extraSlice, i);
    if (i >= extraSlice.length) break;
    if (extraSlice[i] !== "(") throw new Error(`EXTRA_ICONS: expected '(' at offset ${i}`);
    i = skipWsAndComments(extraSlice, i + 1);
    if (extraSlice[i] !== "&") throw new Error(`EXTRA_ICONS: expected '&' at offset ${i}`);
    const ref = readIdent(extraSlice, i + 1);
    const icon = icons.get(ref.value);
    if (!icon) throw new Error(`EXTRA_ICONS: unknown icon static ${ref.value}`);
    i = skipWsAndComments(extraSlice, ref.end);
    if (extraSlice[i] !== ",") throw new Error(`EXTRA_ICONS: expected ',' after &${ref.value}`);
    const opt = readIdent(extraSlice, i + 1);
    let alias = null;
    if (opt.value === "None") {
      i = opt.end;
    } else if (opt.value === "Some") {
      i = skipWsAndComments(extraSlice, opt.end);
      if (extraSlice[i] !== "(") throw new Error(`EXTRA_ICONS: expected '(' after Some for ${ref.value}`);
      const target = readRustString(extraSlice, i + 1);
      alias = target.value;
      i = skipWsAndComments(extraSlice, target.end);
      if (extraSlice[i] !== ")") throw new Error(`EXTRA_ICONS: expected ')' after Some(...) for ${ref.value}`);
      i++;
    } else {
      throw new Error(`EXTRA_ICONS: expected None or Some for ${ref.value}, got ${opt.value}`);
    }
    i = skipWsAndComments(extraSlice, i);
    if (extraSlice[i] !== ")") throw new Error(`EXTRA_ICONS: expected ')' for ${ref.value}`);
    i = skipWsAndComments(extraSlice, i + 1);
    if (extraSlice[i] === ",") i++;

    validateName("provider icon id", icon.name);
    if (Object.hasOwn(pack, icon.name)) {
      throw new Error(`EXTRA_ICONS: duplicate provider icon id ${icon.name}`);
    }
    if (alias !== null) {
      validateName("provider icon alias target", alias);
      pack[icon.name] = alias;
      aliasMap.set(icon.name, alias);
      aliasCount++;
      leakedBytes += utf8Len(icon.name) + ICON_STRUCT_BYTES;
    } else {
      validateView(icon.name, icon.view);
      const body = compactSvgBody(icon.body, icon.view);
      validateSvgBody(icon.name, body);
      pack[icon.name] = { view: icon.view, body };
      defIds.add(icon.name);
      defCount++;
      leakedBytes += utf8Len(icon.name) + utf8Len(body) + ICON_STRUCT_BYTES;
    }
  }

  // Validate alias chains & cycle freedom against `provider_icons.rs::resolve_alias_root`.
  for (const [id, firstTarget] of aliasMap) {
    let cur = firstTarget;
    const seen = new Set([id]);
    let resolved = false;
    for (let step = 0; step < MAX_ALIAS_DEPTH; step++) {
      if (seen.has(cur)) throw new Error(`provider icon ${id} has cyclic alias involving ${cur}`);
      seen.add(cur);
      if (defIds.has(cur) || coreNames.has(cur)) {
        resolved = true;
        break;
      }
      if (!aliasMap.has(cur)) {
        throw new Error(`provider icon ${id} aliases unknown target ${cur}`);
      }
      cur = aliasMap.get(cur);
    }
    if (!resolved) throw new Error(`provider icon ${id} exceeds max alias depth (${MAX_ALIAS_DEPTH})`);
  }

  const totalCount = defCount + aliasCount;
  if (totalCount === 0) throw new Error("provider_icons/catalog.rs: parsed 0 EXTRA_ICONS");
  if (totalCount > MAX_DYNAMIC_ICONS) {
    throw new Error(`provider icon pack has ${totalCount} entries, exceeding MAX_DYNAMIC_ICONS (${MAX_DYNAMIC_ICONS})`);
  }
  if (leakedBytes > MAX_LEAKED_BYTES) {
    throw new Error(`provider icon pack requires ${leakedBytes} leaked bytes, exceeding MAX_LEAKED_BYTES (${MAX_LEAKED_BYTES})`);
  }
  const json = JSON.stringify(pack);
  if (utf8Len(json) > MAX_PACK_JSON_BYTES) {
    throw new Error(`provider-icons.json (${utf8Len(json)} B) exceeds MAX_PACK_JSON_BYTES (${MAX_PACK_JSON_BYTES})`);
  }
  return { json, coreCount: coreNames.size, totalCount, defCount, aliasCount, leakedBytes };
}

// ── File icons (`file-icons.json`) ───────────────────────────────────────────

function buildFilePack(catalogSrc) {
  const icons = parseCatalogDefs(catalogSrc, "file_icons/catalog.rs");
  const allSlice = extractArraySlice(
    catalogSrc,
    /pub\(in crate::file_icons\)\s+static\s+ALL\s*:\s*&\[&Icon\]\s*=\s*&\[/,
    "file_icons ALL",
  );
  const fileNamesSlice = extractArraySlice(
    catalogSrc,
    /pub\(in crate::file_icons\)\s+static\s+FILE_NAMES\s*:\s*&\[\(&str,\s*&Icon\)\]\s*=\s*&\[/,
    "FILE_NAMES",
  );
  const extensionsSlice = extractArraySlice(
    catalogSrc,
    /pub\(in crate::file_icons\)\s+static\s+EXTENSIONS\s*:\s*&\[\(&str,\s*&Icon\)\]\s*=\s*&\[/,
    "EXTENSIONS",
  );
  const folderNamesSlice = extractArraySlice(
    catalogSrc,
    /pub\(in crate::file_icons\)\s+static\s+FOLDER_NAMES\s*:\s*&\[\(&str,\s*&Icon,\s*&Icon\)\]\s*=\s*&\[/,
    "FOLDER_NAMES",
  );

  const packIcons = {};
  let iconCount = 0;
  let leakedBytes = 0;
  for (let i = 0; i < allSlice.length; ) {
    i = skipWsAndComments(allSlice, i);
    if (i >= allSlice.length) break;
    if (allSlice[i] !== "&") throw new Error(`file_icons ALL: expected '&' at offset ${i}`);
    const ref = readIdent(allSlice, i + 1);
    const icon = icons.get(ref.value);
    if (!icon) throw new Error(`file_icons ALL: unknown icon static ${ref.value}`);
    i = skipWsAndComments(allSlice, ref.end);
    if (allSlice[i] === ",") i++;

    if (CORE_FILE_ICONS.has(icon.name)) continue;
    validateName("file icon name", icon.name);
    validateView(icon.name, icon.view);
    const body = compactSvgBody(icon.body, icon.view);
    validateSvgBody(icon.name, body);
    if (Object.hasOwn(packIcons, icon.name)) {
      throw new Error(`file_icons ALL: duplicate icon name ${icon.name}`);
    }
    packIcons[icon.name] = { view: icon.view, body };
    iconCount++;
    leakedBytes += utf8Len(icon.name) + utf8Len(body) + ICON_STRUCT_BYTES;
  }

  const isKnownIcon = (name) => Object.hasOwn(packIcons, name) || CORE_FILE_ICONS.has(name);

  const parsePairTable = (slice, fieldName) => {
    const out = {};
    let count = 0;
    for (let i = 0; i < slice.length; ) {
      i = skipWsAndComments(slice, i);
      if (i >= slice.length) break;
      if (slice[i] !== "(") throw new Error(`${fieldName}: expected '(' at offset ${i}`);
      const key = readRustString(slice, i + 1);
      i = skipWsAndComments(slice, key.end);
      if (slice[i] !== ",") throw new Error(`${fieldName}: expected ',' after ${JSON.stringify(key.value)}`);
      i = skipWsAndComments(slice, i + 1);
      if (slice[i] !== "&") throw new Error(`${fieldName}: expected '&' for ${JSON.stringify(key.value)}`);
      const ref = readIdent(slice, i + 1);
      const icon = icons.get(ref.value);
      if (!icon) throw new Error(`${fieldName}: unknown icon static ${ref.value}`);
      i = skipWsAndComments(slice, ref.end);
      if (slice[i] !== ")") throw new Error(`${fieldName}: expected ')' for ${JSON.stringify(key.value)}`);
      i = skipWsAndComments(slice, i + 1);
      if (slice[i] === ",") i++;

      validateMappingKey(fieldName, key.value);
      validateName("file icon target", icon.name);
      if (!isKnownIcon(icon.name)) {
        throw new Error(`${fieldName}[${JSON.stringify(key.value)}] references unknown icon ${JSON.stringify(icon.name)}`);
      }
      out[key.value] = icon.name;
      count++;
    }
    return { map: out, count };
  };

  const { map: fileNames, count: fileNameCount } = parsePairTable(fileNamesSlice, "fileNames");
  const { map: fileExtensions, count: extensionCount } = parsePairTable(extensionsSlice, "fileExtensions");

  const folderNames = {};
  let folderNameCount = 0;
  for (let i = 0; i < folderNamesSlice.length; ) {
    i = skipWsAndComments(folderNamesSlice, i);
    if (i >= folderNamesSlice.length) break;
    if (folderNamesSlice[i] !== "(") throw new Error(`folderNames: expected '(' at offset ${i}`);
    const key = readRustString(folderNamesSlice, i + 1);
    i = skipWsAndComments(folderNamesSlice, key.end);
    if (folderNamesSlice[i] !== ",") throw new Error(`folderNames: expected ',' after ${JSON.stringify(key.value)}`);
    i = skipWsAndComments(folderNamesSlice, i + 1);
    if (folderNamesSlice[i] !== "&") throw new Error(`folderNames: expected '&' closed icon for ${JSON.stringify(key.value)}`);
    const closedRef = readIdent(folderNamesSlice, i + 1);
    const closed = icons.get(closedRef.value);
    if (!closed) throw new Error(`folderNames: unknown closed icon static ${closedRef.value}`);
    i = skipWsAndComments(folderNamesSlice, closedRef.end);
    if (folderNamesSlice[i] !== ",") throw new Error(`folderNames: expected ',' after closed icon for ${JSON.stringify(key.value)}`);
    i = skipWsAndComments(folderNamesSlice, i + 1);
    if (folderNamesSlice[i] !== "&") throw new Error(`folderNames: expected '&' open icon for ${JSON.stringify(key.value)}`);
    const openRef = readIdent(folderNamesSlice, i + 1);
    const open = icons.get(openRef.value);
    if (!open) throw new Error(`folderNames: unknown open icon static ${openRef.value}`);
    i = skipWsAndComments(folderNamesSlice, openRef.end);
    if (folderNamesSlice[i] !== ")") throw new Error(`folderNames: expected ')' for ${JSON.stringify(key.value)}`);
    i = skipWsAndComments(folderNamesSlice, i + 1);
    if (folderNamesSlice[i] === ",") i++;

    validateMappingKey("folderNames", key.value);
    validateName("folderNames icon target", closed.name);
    validateName("folderNames icon target", open.name);
    if (!isKnownIcon(closed.name)) {
      throw new Error(`folderNames[${JSON.stringify(key.value)}][0] references unknown icon ${JSON.stringify(closed.name)}`);
    }
    if (!isKnownIcon(open.name)) {
      throw new Error(`folderNames[${JSON.stringify(key.value)}][1] references unknown icon ${JSON.stringify(open.name)}`);
    }
    folderNames[key.value] = [closed.name, open.name];
    folderNameCount++;
  }

  const totalMappings = fileNameCount + extensionCount + folderNameCount;
  if (iconCount === 0 || totalMappings === 0) {
    throw new Error(`file_icons/catalog.rs: unexpected empty export (${iconCount} icons, ${totalMappings} mappings)`);
  }
  if (iconCount > MAX_DYNAMIC_ICONS) {
    throw new Error(`file icon pack has ${iconCount} icons, exceeding MAX_DYNAMIC_ICONS (${MAX_DYNAMIC_ICONS})`);
  }
  if (totalMappings > MAX_DYNAMIC_MAPPINGS) {
    throw new Error(`file icon pack has ${totalMappings} mappings, exceeding MAX_DYNAMIC_MAPPINGS (${MAX_DYNAMIC_MAPPINGS})`);
  }
  if (leakedBytes > MAX_LEAKED_BYTES) {
    throw new Error(`file icon pack requires ${leakedBytes} leaked bytes, exceeding MAX_LEAKED_BYTES (${MAX_LEAKED_BYTES})`);
  }

  const json = JSON.stringify({
    icons: packIcons,
    fileNames,
    fileExtensions,
    folderNames,
  });
  if (utf8Len(json) > MAX_PACK_JSON_BYTES) {
    throw new Error(`file-icons.json (${utf8Len(json)} B) exceeds MAX_PACK_JSON_BYTES (${MAX_PACK_JSON_BYTES})`);
  }
  return {
    json,
    iconCount,
    fileNameCount,
    extensionCount,
    folderNameCount,
    totalMappings,
    leakedBytes,
  };
}

const providerSrc = readFileSync(join(pkgDir, "src", "provider_icons", "catalog.rs"), "utf8");
const fileSrc = readFileSync(join(pkgDir, "src", "file_icons", "catalog.rs"), "utf8");

const provider = buildProviderPack(providerSrc);
const file = buildFilePack(fileSrc);

mkdirSync(outDir, { recursive: true });
writeFileSync(join(outDir, "provider-icons.json"), provider.json);
writeFileSync(join(outDir, "file-icons.json"), file.json);

console.log(
  `web icons: provider ${provider.totalCount} (${provider.defCount} defs + ${provider.aliasCount} aliases, ${utf8Len(provider.json)} bytes), ` +
    `file ${file.iconCount} icons + ${file.totalMappings} mappings (${file.fileNameCount} names, ${file.extensionCount} exts, ${file.folderNameCount} folders, ${utf8Len(file.json)} bytes)`,
);
