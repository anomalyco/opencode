import { Version } from "@opencode/schema/machine"
import { base64ToBytes, bytesToBase64 } from "@opencode/util/base64"
import { Effect, Result, Schema, SchemaGetter, SchemaIssue } from "effect"
import { FileType } from "../environment/files.js"

// Messages between the home and a machine's worker. Bytes decode to `Uint8Array` and encode to base64, so the JSON
// form of a message is `Schema.encodeSync(ToWorker)(message)` and `Schema.decodeUnknownSync(FromWorker)(json)` reads it.
// Uses native base64 codecs (~25x faster than Effect's character-by-character JS loop on multi-MiB chunks).
const Bytes = Schema.String.pipe(
  Schema.decodeTo(Schema.Uint8Array, {
    decode: SchemaGetter.transformEffect((input, options) =>
      Effect.fromResult(
        Result.try({
          try: () => base64ToBytes(input),
          catch: (error) =>
            new SchemaIssue.InvalidValue(
              { message: error instanceof Error ? error.message : "Invalid base64 string" },
              input,
              options,
            ),
        }),
      ),
    ),
    encode: SchemaGetter.transform(bytesToBase64),
  }),
)

/** Names a process between the home and the worker. The home makes it when it starts the process. */
export const ProcessID = Schema.String.pipe(Schema.brand("Machine.ProcessID"))
export type ProcessID = typeof ProcessID.Type

/** One run of the worker program. */
export const Instance = Schema.String.pipe(Schema.brand("Machine.Instance"))
export type Instance = typeof Instance.Type

/** The signals a worker can send to a process. */
export const Signal = Schema.Literals(["SIGTERM", "SIGKILL", "SIGINT"])
export type Signal = typeof Signal.Type

export const NonNegativeInt = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))

/** Wire protocol version this home speaks (length-prefixed JSON control stream + native bulk streams). */
export const PROTOCOL = 5
/** The worker version this home recommends to a worker it refuses. */
export const WORKER_VERSION = "0.2.0"

export { Version }

/** A file's metadata, as `stat` answers it and `read` reports the file it returned. */
export const FileInfo = Schema.Struct({ type: FileType, size: NonNegativeInt, mtimeMs: Schema.Finite })
/** What `stat` answers. */
export const StatResult = FileInfo
/** What `list` answers. */
export const ListResult = Schema.Array(Schema.Struct({ name: Schema.String, type: FileType }))
/** What `read` answers. */
export const ReadResult = Schema.Struct({ info: FileInfo, bytes: Bytes })
/** A file-operation error returned over `fs` RPCs or `bulk` channels. */
export const FsError = Schema.Union([
  Schema.Struct({ kind: Schema.Literals(["not_found", "failed"]), message: Schema.String }),
  Schema.Struct({ kind: Schema.Literal("wrong_kind"), message: Schema.String, actual: FileType }),
])
export type FsError = typeof FsError.Type

const exit = { type: Schema.Literal("exit"), id: ProcessID, bytes: NonNegativeInt }
const exitOutput = {
  lines: Schema.optionalKey(NonNegativeInt),
  outputError: Schema.optionalKey(Schema.String),
}
/** A file call and its reply carry the same `req`. */
const fs = { type: Schema.Literal("fs"), req: NonNegativeInt }


/** A process the worker still holds, as its hello lists it. */
const listed = { id: ProcessID, pid: NonNegativeInt, bytes: NonNegativeInt }

/**
 * The first message of every connection, reconnects included. It names no machine: which machine sent it is the link's
 * to prove, never the worker's to say.
 */
export const Hello = Schema.Struct({
  type: Schema.Literal("hello"),
  /** The version of the messages after the handshake: a home that does not know a worker's version ends the connection. */
  protocol: Schema.Literal(5),
  /** Node's name for the worker's OS: `win32` gives the machine Windows path rules. */
  os: Schema.String,
  arch: Schema.String,
  /**
   * The worker's home directory, where `~` in a path on this machine starts: an absolute POSIX path, or on Windows a
   * drive (`C:\Users\kit`, `C:/Users/kit`) or UNC (`\\server\share`) path.
   */
  home: Schema.String.check(Schema.isPattern(/^(?:\/|[A-Za-z]:[\\/]|\\\\[^\\/]+[\\/]+[^\\/]+)/)),
  /** The shell every command on this machine runs under, such as `pwsh`. A worker that names none runs `sh`. */
  shell: Schema.optionalKey(Schema.String),
  /** Made once per worker process start: a new value means every process the worker held is gone. */
  instance: Instance,
  processes: Schema.Array(
    Schema.Union([
      Schema.Struct({ ...listed, state: Schema.Literal("running") }),
      Schema.Struct({ ...listed, state: Schema.Literal("exited"), code: Schema.Int }),
      Schema.Struct({ ...listed, state: Schema.Literal("exited"), code: Schema.Null, signal: Schema.String }),
    ]),
  ),
  /** The worker's own version, when it reports one. */
  version: Schema.optionalKey(Schema.String),
  /** Optional protocol features this worker supports, such as `"output-file"`. */
  capabilities: Schema.optionalKey(Schema.Array(Schema.String)),
})
export type Hello = typeof Hello.Type

export const FromWorker = Schema.Union([
  Hello,
  Schema.Struct({ type: Schema.Literal("started"), id: ProcessID, pid: NonNegativeInt }),
  /** A start, attach or kill that could not be done. */
  Schema.Struct({
    type: Schema.Literal("failed"),
    id: ProcessID,
    request: Schema.Literals(["start", "attach", "kill"]),
    message: Schema.String,
  }),
  /** `offset` is the position of the first byte of `data` in the process's merged stdout and stderr. */
  Schema.Struct({
    type: Schema.Literal("output"),
    id: ProcessID,
    offset: NonNegativeInt,
    stream: Schema.Literals(["stdout", "stderr"]),
    data: Bytes,
  }),
  Schema.Struct({ type: Schema.Literal("stdin"), id: ProcessID, req: NonNegativeInt, ok: Schema.Literal(true) }),
  Schema.Struct({
    type: Schema.Literal("stdin"),
    id: ProcessID,
    req: NonNegativeInt,
    ok: Schema.Literal(false),
    message: Schema.String,
  }),
  Schema.Struct({ ...exit, code: Schema.Int, ...exitOutput }),
  Schema.Struct({ ...exit, code: Schema.Null, signal: Schema.String, ...exitOutput }),
  Schema.Struct({
    ...fs,
    ok: Schema.Literal(true),
    result: Schema.Union([Schema.Null, StatResult, ListResult, ReadResult]),
  }),
  Schema.Struct({
    ...fs,
    ok: Schema.Literal(false),
    error: FsError,
  }),
])
export type FromWorker = typeof FromWorker.Type

/** File calls, with the semantics of the environment's `Files`. */
export const FileCall = Schema.Union([
  Schema.Struct({ ...fs, call: Schema.Literals(["stat", "list", "remove", "mkdir"]), path: Schema.String }),
  Schema.Struct({
    ...fs,
    call: Schema.Literal("read"),
    path: Schema.String,
    range: Schema.optional(Schema.Struct({ offset: NonNegativeInt, length: NonNegativeInt })),
  }),
  Schema.Struct({ ...fs, call: Schema.Literals(["write", "append"]), path: Schema.String, bytes: Bytes }),
  Schema.Struct({ ...fs, call: Schema.Literal("move"), from: Schema.String, to: Schema.String }),
])
export type FileCall = typeof FileCall.Type


export const ToWorker = Schema.Union([
  /** Starts the process and attaches to its output from byte 0, or writes merged output directly to `outputFile`. */
  Schema.Struct({
    type: Schema.Literal("start"),
    id: ProcessID,
    argv: Schema.Array(Schema.String),
    cwd: Schema.String,
    /** Set over the worker's own environment. */
    env: Schema.Record(Schema.String, Schema.String),
    stdin: Schema.Boolean,
    outputFile: Schema.optionalKey(Schema.String),
  }),
  /** Acknowledged after writing to the OS pipe. Null closes it; never replayed. */
  Schema.Struct({ type: Schema.Literal("stdin"), id: ProcessID, req: NonNegativeInt, data: Schema.NullOr(Bytes) }),
  /** Sends output from byte `from` on, then the exit once every byte is sent. Replaces an earlier attach. */
  Schema.Struct({ type: Schema.Literal("attach"), id: ProcessID, from: NonNegativeInt }),
  Schema.Struct({ type: Schema.Literal("kill"), id: ProcessID, signal: Signal }),
  /** Sent once the home has the process's exit: the worker may forget the process and its output. */
  Schema.Struct({ type: Schema.Literal("release"), id: ProcessID }),
  FileCall,
  /**
   * The home will not serve this hello, sent just before it closes the connection: it speaks protocols `minProtocol`
   * to `maxProtocol`, and `recommendedVersion` is a worker version it would serve.
   */
  Schema.Struct({
    type: Schema.Literal("hello-refused"),
    reason: Schema.String,
    minProtocol: Schema.optionalKey(NonNegativeInt),
    maxProtocol: Schema.optionalKey(NonNegativeInt),
    recommendedVersion: Schema.optionalKey(Version),
  }),
])
export type ToWorker = typeof ToWorker.Type

export * as MachineWire from "./wire.js"
