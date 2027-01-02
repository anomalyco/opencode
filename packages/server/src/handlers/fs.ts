import { Environment } from "@opencode/core/environment/index"
import { FileSystem } from "@opencode/core/filesystem"
import { FileWatch } from "@opencode/core/filesystem/file-watch"
import { Location } from "@opencode/core/location"
import { RelativePath } from "@opencode/core/schema"
import { FileNotFoundError, ForbiddenError, ServiceUnavailableError } from "@opencode/protocol/errors"
import { Effect, Option, Stream } from "effect"
import { type HttpServerRequest, HttpServerResponse } from "effect/http"
import { HttpApiBuilder } from "effect/http-api"
import os from "os"
import path from "path"
import { Api } from "../api"
import { ContentHeaders } from "../content-headers"
import { response } from "../location"
import { ByteRange } from "../range"

export const FileSystemHandler = HttpApiBuilder.group(Api, "server.fs", (handlers) =>
  Effect.gen(function* () {
    const fileWatch = yield* FileWatch.Service
    return handlers
      .handleRaw("fs.read", (ctx) =>
        Effect.gen(function* () {
          const requested = yield* decodeRequestPath(ctx.request.url)
          const fs = yield* FileSystem.Service
          const attempt = (path: RelativePath) => fs.read({ path }).pipe(Effect.map((file) => ({ path, file })))
          const result = yield* attempt(requested).pipe(
            Effect.catchTag("FileSystem.NotFoundError", (error) => {
              // Clients send the path text they display, which can carry a leading "~/" or a
              // trailing ":line[:col]" suffix the file on disk does not have. Only a missing
              // literal path earns the normalized retry, so files whose names really contain
              // ":" keep resolving exactly as before.
              const normalized = normalizeRequestPath(requested)
              return normalized === undefined ? Effect.fail(error) : attempt(normalized)
            }),
            Effect.catchTags({
              "FileSystem.NotFoundError": (error) =>
                Effect.fail(new FileNotFoundError({ path: error.path, message: `File not found: ${error.path}` })),
              "FileSystem.AccessDeniedError": (error) => Effect.fail(new ForbiddenError({ message: error.message })),
              "FileSystem.UnavailableError": (error) => Effect.fail(serviceUnavailable(error)),
            }),
          )
          return serveFile(
            ctx.request,
            result.file,
            ContentHeaders.download({ path: result.path, mime: result.file.mime }),
          )
        }),
      )
      .handle("fs.list", (ctx) =>
        response(
          Effect.gen(function* () {
            const fs = yield* FileSystem.Service
            return yield* fs.list(ctx.query).pipe(
              Effect.catchTags({
                "FileSystem.NotFoundError": (error) =>
                  Effect.fail(
                    new FileNotFoundError({ path: error.path, message: `Directory not found: ${error.path}` }),
                  ),
                "FileSystem.AccessDeniedError": (error) => Effect.fail(new ForbiddenError({ message: error.message })),
                "FileSystem.UnavailableError": (error) => Effect.fail(serviceUnavailable(error)),
              }),
            )
          }),
        ),
      )
      .handle("fs.find", (ctx) =>
        response(
          Effect.gen(function* () {
            const fs = yield* FileSystem.Service
            return yield* fs.find(ctx.query).pipe(Effect.mapError(serviceUnavailable))
          }),
        ),
      )
      .handle("fs.write", (ctx) =>
        response(
          Effect.gen(function* () {
            const fs = yield* FileSystem.Service
            return yield* fs
              .write({ path: ctx.query.path, data: ctx.payload })
              .pipe(Effect.mapError(serviceUnavailable))
          }),
        ),
      )
      .handle("fs.watch", (ctx) =>
        Effect.gen(function* () {
          const environment = yield* Environment.Service
          if (!environment.local)
            return yield* new ServiceUnavailableError({
              service: "filewatcher",
              message: "File watching is not available for this location",
            })
          const fs = yield* FileSystem.Service
          const location = yield* Location.Service
          // Same confinement as read: the file must exist inside the location.
          yield* fs.read({ path: RelativePath.make(ctx.payload.path) }).pipe(
            Effect.catchTags({
              "FileSystem.NotFoundError": (error) =>
                Effect.fail(new FileNotFoundError({ path: error.path, message: `File not found: ${error.path}` })),
              "FileSystem.AccessDeniedError": (error) => Effect.fail(new ForbiddenError({ message: error.message })),
              "FileSystem.UnavailableError": (error) => Effect.fail(serviceUnavailable(error)),
            }),
          )
          yield* fileWatch
            .watch({
              location: { directory: location.directory, workspaceID: location.workspaceID },
              file: path.resolve(location.directory, ctx.payload.path),
            })
            .pipe(
              Effect.mapError(
                (error) => new ServiceUnavailableError({ message: error.message, service: "filewatcher" }),
              ),
            )
        }),
      )
      .handle("fs.unwatch", (ctx) =>
        Effect.gen(function* () {
          const environment = yield* Environment.Service
          if (!environment.local) return
          const location = yield* Location.Service
          yield* fileWatch.unwatch({
            location: { directory: location.directory, workspaceID: location.workspaceID },
            file: path.resolve(location.directory, ctx.payload.path),
          })
        }),
      )
  }),
)

const serviceUnavailable = (error: FileSystem.UnavailableError) =>
  new ServiceUnavailableError({ message: error.message, service: "filesystem" })

function decodeRequestPath(url: string) {
  const raw = new URL(url, "http://localhost").pathname.slice(13)
  return Effect.try({
    try: () => RelativePath.make(decodeURIComponent(raw)),
    catch: () => new FileNotFoundError({ path: raw, message: `File not found: ${raw}` }),
  })
}

// The display-oriented forms of a path: a leading "~" or "~/" stands for the server's home
// directory, and a trailing ":line" or ":line:col" (digits only) is an editor position, not
// part of the file name. Returns undefined when the input is already in plain form. The
// result still goes through FileSystem.read, so an expanded absolute path stays confined
// to the location by the same contains() check as any other read.
function normalizeRequestPath(input: RelativePath) {
  const suffix = /:\d+(?::\d+)?$/.exec(input)
  const base = suffix !== null && suffix.index > 0 ? input.slice(0, suffix.index) : input
  const expanded =
    base === "~" ? os.homedir() : base.startsWith("~/") ? path.join(os.homedir(), base.slice(2)) : base
  return expanded === input ? undefined : RelativePath.make(expanded)
}

export function serveFile(
  request: HttpServerRequest.HttpServerRequest,
  file: FileSystem.File,
  content: ReturnType<typeof ContentHeaders.download>,
) {
  const etag = `W/"${file.size.toString(16)}-${Option.match(file.mtime, {
    onNone: () => "0",
    onSome: (mtime) => mtime.getTime().toString(16),
  })}"`
  const lastModified = Option.getOrUndefined(Option.map(file.mtime, (mtime) => mtime.toUTCString()))
  // Clients must revalidate after agent edits; private keeps shared proxies from caching ticketed/auth files,
  // and no-transform keeps compression from changing Content-Length.
  const validators = {
    "cache-control": "private, no-cache, no-transform",
    etag,
    ...(lastModified === undefined ? {} : { "last-modified": lastModified }),
  }
  if (isNotModified(request, etag, lastModified))
    return HttpServerResponse.empty({ status: 304, headers: { ...validators, ...content } })

  const rangeHeader = request.method === "GET" ? request.headers["range"] : undefined
  const range =
    rangeHeader !== undefined && matchesIfRange(request.headers["if-range"], etag, lastModified)
      ? ByteRange.parse(rangeHeader, file.size)
      : undefined
  if (range === "unsatisfiable")
    return HttpServerResponse.empty({
      status: 416,
      headers: {
        "accept-ranges": "bytes",
        "cache-control": "private, no-store",
        "content-range": `bytes */${file.size}`,
      },
    })

  const offset = range?.start ?? 0
  const length = range === undefined ? file.size : range.end - range.start + 1
  return HttpServerResponse.stream(length === 0 ? Stream.empty : file.stream({ offset, bytesToRead: length }), {
    status: range === undefined ? 200 : 206,
    contentLength: length,
    headers: {
      ...validators,
      ...content,
      "accept-ranges": "bytes",
      ...(range === undefined ? {} : { "content-range": `bytes ${range.start}-${range.end}/${file.size}` }),
    },
  })
}

function isNotModified(request: HttpServerRequest.HttpServerRequest, etag: string, lastModified: string | undefined) {
  const ifNoneMatch = request.headers["if-none-match"]
  if (ifNoneMatch !== undefined)
    return ifNoneMatch.split(",").some((tag) => tag.trim() === "*" || stripWeak(tag) === stripWeak(etag))
  const ifModifiedSince = request.headers["if-modified-since"]
  return (
    ifModifiedSince !== undefined &&
    lastModified !== undefined &&
    Date.parse(lastModified) <= Date.parse(ifModifiedSince)
  )
}

function matchesIfRange(ifRange: string | undefined, etag: string, lastModified: string | undefined) {
  if (ifRange === undefined) return true
  if (/^\s*(w\/)?"/i.test(ifRange)) return stripWeak(ifRange) === stripWeak(etag)
  return lastModified !== undefined && Date.parse(ifRange) === Date.parse(lastModified)
}

function stripWeak(etag: string) {
  return etag.trim().replace(/^w\//i, "")
}
