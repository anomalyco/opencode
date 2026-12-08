export * as RipgrepJsonLine from "./json-line.js"

import { Option, Schema } from "effect"

/**
 * Streaming byte-level splitter and skimmer for `rg --json` stdout.
 *
 * Normal lines (up to `FAST_LINE_BYTES`) are returned verbatim as UTF-8 strings
 * for standard JSON parsing. Oversized lines (such as a single match in a huge
 * minified file or a line with millions of submatches) are skimmed in place so
 * the full `lines` payload and excess `submatches` are never materialized.
 */

export const FAST_LINE_BYTES = 32 * 1024
const MAX_PATH_BYTES = 32 * 1024
const MAX_KEY_BYTES = 64
const MAX_SCALAR_BYTES = 64
const MAX_STRING_HEAD_BYTES = 16 * 1024

const decodeJsonStringOption = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.String))

export interface CapturedData {
  readonly kind: "text" | "bytes"
  readonly bytes: Uint8Array
  readonly truncated: boolean
}

export interface CapturedSubmatch {
  readonly match: CapturedData
  readonly start: string
  readonly end: string
}

export interface SkimmedMatch {
  readonly path: CapturedData
  readonly lines: CapturedData
  readonly lineNumber: string
  readonly absoluteOffset: string
  readonly submatches: readonly CapturedSubmatch[]
}

export type JsonLine =
  | { readonly kind: "raw"; readonly text: string }
  | { readonly kind: "skimmed"; readonly match: SkimmedMatch }
  | { readonly kind: "invalid"; readonly message: string }

const isWhitespace = (byte: number) => byte === 0x20 || byte === 0x09 || byte === 0x0d

const isScalarEnd = (byte: number) => isWhitespace(byte) || byte === 0x2c || byte === 0x7d || byte === 0x5d

const utf8 = (bytes: Uint8Array) => Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("utf8")

const trimIncompleteUtf8 = (bytes: Uint8Array) => {
  const len = bytes.byteLength
  if (len === 0) return bytes
  let i = len - 1
  while (i >= 0 && len - i <= 4 && (bytes[i]! & 0xc0) === 0x80) i--
  if (i < 0 || (bytes[i]! & 0x80) === 0) return bytes
  const lead = bytes[i]!
  const expected = (lead & 0xe0) === 0xc0 ? 2 : (lead & 0xf0) === 0xe0 ? 3 : (lead & 0xf8) === 0xf0 ? 4 : 1
  return len - i < expected ? bytes.subarray(0, i) : bytes
}

const countTrailingSlashes = (value: string, end: number) => {
  let count = 0
  while (end - count > 0 && value.charCodeAt(end - count - 1) === 0x5c) count++
  return count
}

const trimIncompleteEscape = (raw: string) => {
  const trailing = countTrailingSlashes(raw, raw.length)
  if ((trailing & 1) === 1) return raw.slice(0, -1)
  const unicode = /\\u[0-9a-fA-F]{0,3}$/.exec(raw)
  if (unicode && (countTrailingSlashes(raw, unicode.index) & 1) === 0) return raw.slice(0, unicode.index)
  return raw
}

const decodeRawJsonString = (bytes: Uint8Array, truncated: boolean): string | undefined => {
  const safe = truncated ? trimIncompleteUtf8(bytes) : bytes
  if (!truncated && safe.indexOf(0x5c) === -1) return utf8(safe)
  const raw = truncated ? trimIncompleteEscape(utf8(safe)) : utf8(safe)
  const decoded = decodeJsonStringOption(`"${raw}"`)
  return Option.isSome(decoded) ? decoded.value : undefined
}

/** Decode a captured `{"text": ...}` or `{"bytes": ...}` value to UTF-8 text and raw bytes. */
export const decodeCaptured = (
  data: CapturedData,
): { readonly text: string; readonly rawBytes?: Uint8Array } | undefined => {
  if (data.kind === "text") {
    const text = decodeRawJsonString(data.bytes, data.truncated)
    if (text === undefined) return undefined
    return { text }
  }
  const encoded = utf8(data.bytes)
  const usable = data.truncated ? encoded.slice(0, encoded.length - (encoded.length % 4)) : encoded
  const rawBytes = Buffer.from(usable, "base64")
  return { text: rawBytes.toString("utf8"), rawBytes }
}

class BoundedBuffer {
  private buf = new Uint8Array(0)
  private len = 0
  truncated = false

  constructor(readonly cap: number) {}

  reset() {
    this.len = 0
    this.truncated = false
  }

  push(chunk: Uint8Array, start: number, end: number) {
    const count = end - start
    if (count <= 0) return
    const avail = this.cap - this.len
    if (avail <= 0) {
      this.truncated = true
      return
    }
    const take = Math.min(count, avail)
    if (take < count) this.truncated = true
    const needed = this.len + take
    if (this.buf.byteLength < needed) {
      const next = new Uint8Array(Math.min(this.cap, Math.max(256, this.buf.byteLength * 2, needed)))
      next.set(this.buf.subarray(0, this.len))
      this.buf = next
    }
    this.buf.set(chunk.subarray(start, start + take), this.len)
    this.len = needed
  }

  copy() {
    return this.buf.slice(0, this.len)
  }

  view() {
    return this.buf.subarray(0, this.len)
  }

  get length() {
    return this.len
  }
}

type Frame = "root" | "data" | "submatch" | "raw_data"
type RawTarget = "path" | "lines" | "submatch_match"
type ScalarTarget = "line_number" | "absolute_offset" | "start" | "end"
type StringTarget = "key" | "type" | "raw_data" | "skip"
type State =
  | "root_open"
  | "obj_key"
  | "obj_key_required"
  | "obj_colon"
  | "obj_sep"
  | "expect_obj"
  | "expect_arr"
  | "expect_str"
  | "arr_open"
  | "arr_elem"
  | "arr_sep"
  | "str"
  | "scalar_start"
  | "scalar"
  | "skip_val"
  | "trailing"

class MatchLineSkimmer {
  private state: State = "root_open"
  private frame: Frame = "root"
  private pendingObjFrame: Frame = "data"
  private rawTarget: RawTarget = "path"
  private rawParent: Frame = "data"
  private rawKind: "text" | "bytes" | undefined
  private rawBytes: Uint8Array | undefined
  private rawTruncated = false
  private scalarTarget: ScalarTarget = "line_number"
  private strTarget: StringTarget = "key"
  private key = ""
  private escaped = false
  private skipDepth = 0
  private skipStarted = false
  private skipReturn: State = "obj_sep"
  private skipIsSubmatchesRest = false

  private readonly keyBuf = new BoundedBuffer(MAX_KEY_BYTES)
  private readonly scalarBuf = new BoundedBuffer(MAX_SCALAR_BYTES)
  private activeBuf: BoundedBuffer | undefined

  private isMatch: boolean | undefined
  private path: CapturedData | undefined
  private lines: CapturedData | undefined
  private lineNumber: string | undefined
  private absoluteOffset: string | undefined
  private hasSubmatches = false
  private readonly submatches: CapturedSubmatch[] = []
  private currentSubmatch: { match?: CapturedData; start?: string; end?: string } | undefined

  private mode: "active" | "ignore" | "fast_done" | "invalid" = "active"
  private errorMessage = ""

  constructor(private readonly maxSubmatches: number) {}

  get canSkipToNewline() {
    return this.mode !== "active"
  }

  private fail(message: string) {
    this.mode = "invalid"
    this.errorMessage = message
  }

  private hasCoreFields() {
    return (
      this.isMatch === true &&
      this.path !== undefined &&
      this.lines !== undefined &&
      this.lineNumber !== undefined &&
      this.absoluteOffset !== undefined
    )
  }

  private startString(target: StringTarget, buf: BoundedBuffer | undefined) {
    this.strTarget = target
    this.activeBuf = buf
    buf?.reset()
    this.escaped = false
    this.state = "str"
  }

  private startSkipValue(returnState: State) {
    this.skipDepth = 0
    this.skipStarted = false
    this.skipReturn = returnState
    this.skipIsSubmatchesRest = false
    this.state = "skip_val"
  }

  private finishString() {
    if (this.strTarget === "skip") {
      if (this.skipDepth === 0) {
        this.state = this.skipReturn
        return
      }
      this.state = "skip_val"
      return
    }
    if (this.strTarget === "key") {
      if (this.keyBuf.truncated) {
        this.key = ""
        this.state = "obj_colon"
        return
      }
      const decoded = decodeRawJsonString(this.keyBuf.view(), false)
      if (decoded === undefined) {
        this.fail("Invalid ripgrep JSON output")
        return
      }
      this.key = decoded
      this.state = "obj_colon"
      return
    }
    if (this.strTarget === "type") {
      const value = this.scalarBuf.truncated ? undefined : decodeRawJsonString(this.scalarBuf.view(), false)
      if (value === undefined && !this.scalarBuf.truncated) {
        this.fail("Invalid ripgrep JSON output")
        return
      }
      if (value !== "match") {
        this.mode = "ignore"
        return
      }
      this.isMatch = true
      this.state = "obj_sep"
      return
    }
    // raw_data string value
    if (!this.activeBuf) {
      this.fail("Invalid ripgrep JSON output")
      return
    }
    this.rawBytes = this.activeBuf.copy()
    this.rawTruncated = this.activeBuf.truncated
    this.activeBuf = undefined
    this.state = "obj_sep"
  }

  private finishScalar() {
    const value = utf8(this.scalarBuf.view())
    if (this.scalarTarget === "line_number") {
      this.lineNumber = value
      return
    }
    if (this.scalarTarget === "absolute_offset") {
      this.absoluteOffset = value
      return
    }
    if (!this.currentSubmatch) return
    if (this.scalarTarget === "start") {
      this.currentSubmatch.start = value
      return
    }
    this.currentSubmatch.end = value
  }

  private dispatchField() {
    if (this.frame === "root") {
      if (this.key === "type") {
        this.strTarget = "type"
        this.activeBuf = this.scalarBuf
        this.state = "expect_str"
        return
      }
      if (this.key === "data") {
        this.pendingObjFrame = "data"
        this.state = "expect_obj"
        return
      }
      this.startSkipValue("obj_sep")
      return
    }
    if (this.frame === "data") {
      if (this.key === "path" || this.key === "lines") {
        this.rawTarget = this.key
        this.rawParent = "data"
        this.rawKind = undefined
        this.rawBytes = undefined
        this.rawTruncated = false
        this.pendingObjFrame = "raw_data"
        this.state = "expect_obj"
        return
      }
      if (this.key === "line_number" || this.key === "absolute_offset") {
        this.scalarTarget = this.key
        this.scalarBuf.reset()
        this.state = "scalar_start"
        return
      }
      if (this.key === "submatches") {
        this.state = "expect_arr"
        return
      }
      this.startSkipValue("obj_sep")
      return
    }
    if (this.frame === "submatch") {
      if (this.key === "match") {
        this.rawTarget = "submatch_match"
        this.rawParent = "submatch"
        this.rawKind = undefined
        this.rawBytes = undefined
        this.rawTruncated = false
        this.pendingObjFrame = "raw_data"
        this.state = "expect_obj"
        return
      }
      if (this.key === "start" || this.key === "end") {
        this.scalarTarget = this.key
        this.scalarBuf.reset()
        this.state = "scalar_start"
        return
      }
      this.startSkipValue("obj_sep")
      return
    }
    // raw_data frame
    if (this.key === "text" || this.key === "bytes") {
      if (this.rawKind !== undefined) {
        this.fail("Invalid ripgrep match output")
        return
      }
      this.rawKind = this.key
      this.strTarget = "raw_data"
      this.activeBuf = new BoundedBuffer(this.rawTarget === "path" ? MAX_PATH_BYTES : MAX_STRING_HEAD_BYTES)
      this.state = "expect_str"
      return
    }
    this.startSkipValue("obj_sep")
  }

  private closeObject() {
    if (this.frame === "raw_data") {
      if (!this.rawKind || !this.rawBytes) {
        this.fail("Invalid ripgrep match output")
        return
      }
      const captured: CapturedData = {
        kind: this.rawKind,
        bytes: this.rawBytes,
        truncated: this.rawTruncated,
      }
      if (this.rawTarget === "path" && captured.truncated) {
        this.fail("Invalid ripgrep match output")
        return
      }
      if (this.rawTarget === "path") this.path = captured
      if (this.rawTarget === "lines") this.lines = captured
      if (this.rawTarget === "submatch_match" && this.currentSubmatch) this.currentSubmatch.match = captured
      this.frame = this.rawParent
      this.state = "obj_sep"
      return
    }
    if (this.frame === "submatch") {
      const current = this.currentSubmatch
      this.currentSubmatch = undefined
      if (!current?.match || current.start === undefined || current.end === undefined) {
        this.fail("Invalid ripgrep match output")
        return
      }
      this.submatches.push({ match: current.match, start: current.start, end: current.end })
      this.frame = "data"
      if (this.submatches.length >= this.maxSubmatches && this.hasCoreFields()) {
        this.hasSubmatches = true
        this.mode = "fast_done"
        return
      }
      this.state = "arr_sep"
      return
    }
    if (this.frame === "data") {
      this.frame = "root"
      this.state = "obj_sep"
      return
    }
    this.state = "trailing"
  }

  feed(chunk: Uint8Array, start: number, end: number) {
    let i = start
    while (i < end && this.mode === "active") {
      if (this.state === "str") {
        const segStart = i
        let closed = false
        while (i < end) {
          const b = chunk[i++]!
          if (this.escaped) {
            this.escaped = false
            continue
          }
          if (b === 0x5c) {
            this.escaped = true
            continue
          }
          if (b === 0x22) {
            closed = true
            break
          }
        }
        this.activeBuf?.push(chunk, segStart, closed ? i - 1 : i)
        if (closed) this.finishString()
        continue
      }

      if (this.state === "skip_val") {
        if (!this.skipStarted) {
          while (i < end && isWhitespace(chunk[i]!)) i++
          if (i >= end) break
          const b = chunk[i++]!
          if (b === 0x7b || b === 0x5b) {
            this.skipDepth = 1
            this.skipStarted = true
            continue
          }
          if (b === 0x22) {
            this.skipStarted = true
            this.startString("skip", undefined)
            continue
          }
          if (b === 0x2c || b === 0x7d || b === 0x5d) {
            this.fail("Invalid ripgrep JSON output")
            break
          }
          this.skipStarted = true
          continue
        }
        if (this.skipDepth === 0) {
          while (i < end && !isScalarEnd(chunk[i]!)) i++
          if (i < end) this.state = this.skipReturn
          continue
        }
        while (i < end) {
          const b = chunk[i++]!
          if (b === 0x22) {
            this.startString("skip", undefined)
            break
          }
          if (b === 0x7b || b === 0x5b) {
            this.skipDepth++
            continue
          }
          if (b === 0x7d || b === 0x5d) {
            this.skipDepth--
            if (this.skipDepth === 0) {
              if (this.skipIsSubmatchesRest) this.hasSubmatches = true
              this.state = this.skipReturn
              break
            }
          }
        }
        continue
      }

      if (this.state === "scalar") {
        const segStart = i
        while (i < end && !isScalarEnd(chunk[i]!)) i++
        this.scalarBuf.push(chunk, segStart, i)
        if (this.scalarBuf.truncated) {
          this.fail("Invalid ripgrep match output")
          break
        }
        if (i < end) {
          this.finishScalar()
          this.state = "obj_sep"
        }
        continue
      }

      const b = chunk[i++]!
      if (isWhitespace(b)) continue

      if (this.state === "root_open") {
        if (b !== 0x7b) {
          this.fail("Invalid ripgrep JSON output")
          break
        }
        this.frame = "root"
        this.state = "obj_key"
        continue
      }
      if (this.state === "obj_key" || this.state === "obj_key_required") {
        if (b === 0x7d && this.state === "obj_key") {
          this.closeObject()
          continue
        }
        if (b !== 0x22) {
          this.fail("Invalid ripgrep JSON output")
          break
        }
        this.startString("key", this.keyBuf)
        continue
      }
      if (this.state === "obj_colon") {
        if (b !== 0x3a) {
          this.fail("Invalid ripgrep JSON output")
          break
        }
        this.dispatchField()
        continue
      }
      if (this.state === "obj_sep") {
        if (b === 0x2c) {
          this.state = "obj_key_required"
          continue
        }
        if (b === 0x7d) {
          this.closeObject()
          continue
        }
        this.fail("Invalid ripgrep JSON output")
        break
      }
      if (this.state === "expect_obj") {
        if (b !== 0x7b) {
          this.fail("Invalid ripgrep match output")
          break
        }
        this.frame = this.pendingObjFrame
        this.state = "obj_key"
        continue
      }
      if (this.state === "expect_arr") {
        if (b !== 0x5b) {
          this.fail("Invalid ripgrep match output")
          break
        }
        this.state = "arr_open"
        continue
      }
      if (this.state === "expect_str") {
        if (b !== 0x22) {
          if (this.strTarget === "type") {
            this.mode = "ignore"
            break
          }
          this.fail("Invalid ripgrep match output")
          break
        }
        this.startString(this.strTarget, this.activeBuf)
        continue
      }
      if (this.state === "arr_open" || this.state === "arr_elem") {
        if (b === 0x5d && this.state === "arr_open") {
          this.hasSubmatches = true
          this.state = "obj_sep"
          continue
        }
        if (this.submatches.length >= this.maxSubmatches) {
          this.skipDepth = 1
          this.skipStarted = true
          this.skipReturn = "obj_sep"
          this.skipIsSubmatchesRest = true
          this.state = "skip_val"
          i--
          continue
        }
        if (b !== 0x7b) {
          this.fail("Invalid ripgrep match output")
          break
        }
        this.currentSubmatch = {}
        this.frame = "submatch"
        this.state = "obj_key"
        continue
      }
      if (this.state === "arr_sep") {
        if (b === 0x2c) {
          if (this.submatches.length >= this.maxSubmatches) {
            this.skipDepth = 1
            this.skipStarted = true
            this.skipReturn = "obj_sep"
            this.skipIsSubmatchesRest = true
            this.state = "skip_val"
            continue
          }
          this.state = "arr_elem"
          continue
        }
        if (b === 0x5d) {
          this.hasSubmatches = true
          this.state = "obj_sep"
          continue
        }
        this.fail("Invalid ripgrep JSON output")
        break
      }
      if (this.state === "scalar_start") {
        if (isScalarEnd(b)) {
          this.fail("Invalid ripgrep JSON output")
          break
        }
        i--
        this.state = "scalar"
        continue
      }
      // trailing
      this.fail("Invalid ripgrep JSON output")
    }
  }

  finish(): JsonLine | undefined {
    if (this.mode === "ignore") return undefined
    if (this.mode === "invalid") return { kind: "invalid", message: this.errorMessage }
    if (this.mode === "active" && this.state !== "trailing") {
      return { kind: "invalid", message: "Invalid ripgrep JSON output" }
    }
    if (this.isMatch !== true) return undefined
    if (
      !this.path ||
      !this.lines ||
      this.lineNumber === undefined ||
      this.absoluteOffset === undefined ||
      !this.hasSubmatches
    ) {
      return { kind: "invalid", message: "Invalid ripgrep match output" }
    }
    return {
      kind: "skimmed",
      match: {
        path: this.path,
        lines: this.lines,
        lineNumber: this.lineNumber,
        absoluteOffset: this.absoluteOffset,
        submatches: this.submatches,
      },
    }
  }
}

export const createReader = (maxSubmatches: number, fastLineBytes = FAST_LINE_BYTES) => {
  const shortBuf = new BoundedBuffer(fastLineBytes)
  let skimmer: MatchLineSkimmer | undefined

  const emitRaw = (chunk: Uint8Array, start: number, end: number): JsonLine | undefined => {
    const trimmed = end > start && chunk[end - 1] === 0x0d ? end - 1 : end
    if (trimmed <= start) return undefined
    return { kind: "raw", text: utf8(chunk.subarray(start, trimmed)) }
  }

  const promote = (chunk: Uint8Array, start: number, end: number) => {
    const next = new MatchLineSkimmer(maxSubmatches)
    if (shortBuf.length > 0) {
      next.feed(shortBuf.view(), 0, shortBuf.length)
      shortBuf.reset()
    }
    if (!next.canSkipToNewline) next.feed(chunk, start, end)
    skimmer = next
  }

  return {
    push(chunk: Uint8Array): JsonLine[] {
      const out: JsonLine[] = []
      let pos = 0
      while (pos < chunk.byteLength) {
        const nl = chunk.indexOf(0x0a, pos)
        if (nl === -1) {
          if (skimmer) {
            if (!skimmer.canSkipToNewline) skimmer.feed(chunk, pos, chunk.byteLength)
            break
          }
          if (shortBuf.length + (chunk.byteLength - pos) > fastLineBytes) {
            promote(chunk, pos, chunk.byteLength)
            break
          }
          shortBuf.push(chunk, pos, chunk.byteLength)
          break
        }
        if (skimmer) {
          if (!skimmer.canSkipToNewline) skimmer.feed(chunk, pos, nl)
          const done = skimmer.finish()
          skimmer = undefined
          if (done) out.push(done)
          pos = nl + 1
          continue
        }
        if (shortBuf.length === 0 && nl - pos <= fastLineBytes) {
          const line = emitRaw(chunk, pos, nl)
          if (line) out.push(line)
          pos = nl + 1
          continue
        }
        if (shortBuf.length + (nl - pos) > fastLineBytes) {
          promote(chunk, pos, nl)
          const done = skimmer!.finish()
          skimmer = undefined
          if (done) out.push(done)
          pos = nl + 1
          continue
        }
        shortBuf.push(chunk, pos, nl)
        const line = emitRaw(shortBuf.view(), 0, shortBuf.length)
        shortBuf.reset()
        if (line) out.push(line)
        pos = nl + 1
      }
      return out
    },

    finish(): JsonLine[] {
      if (skimmer) {
        const done = skimmer.finish()
        skimmer = undefined
        return done ? [done] : []
      }
      if (shortBuf.length === 0) return []
      const line = emitRaw(shortBuf.view(), 0, shortBuf.length)
      shortBuf.reset()
      return line ? [line] : []
    },
  }
}
