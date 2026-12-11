import { BlobStore } from "@opencode/core/blob-store"
import { Environment } from "@opencode/core/environment/index"
import { Environments } from "@opencode/core/environments"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { NotSent } from "@opencode/core/machine/driver"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionAsset } from "@opencode/core/session/asset"
import { Workspace } from "@opencode/core/workspace"
import { WorkspaceDriver } from "@opencode/core/workspace/driver"
import {
  AssetNotFoundError,
  ConflictError,
  FileNotFoundError,
  ForbiddenError,
  ServiceUnavailableError,
  UnauthorizedError,
} from "@opencode/protocol/errors"
import type { ListInput } from "@opencode/schema/session-asset"
import { Global } from "@opencode/util/global"
import { createHash } from "node:crypto"
import path from "node:path"
import { Effect, Option, Stream } from "effect"
import { type HttpServerRequest, HttpServerResponse } from "effect/http"
import { ServerAuth } from "../auth"
import { ContentHeaders } from "../content-headers"
import { authorizedRequest } from "../middleware/authorization"
import { serveBlobContent, serveImmutableBytes } from "./blob"
import { serveEnvironmentFile } from "./machine"
import {
  imageThumb,
  MAX_IMAGE_SOURCE_BYTES,
  makeThumbCache,
  makeVideoPoster,
  matchesWeakIfNoneMatch,
  serveLiveThumb,
  snapWidth,
  thumbFileName,
  type ThumbFit,
} from "./session-asset-thumb"
import { missingSession } from "./session-error"

// `session.asset*` routes of the `server.session` group: the asset index, the ticket that lets a media element
// read one, and the bytes themselves. Every route needs the `session_asset` flag.

/** A failed file read from a workspace, machine or the local disk, as an HTTP error for the asset route. */
function environmentFailure(environment: Environment.ID, path: string, error: Environment.Failed) {
  if (error.cause instanceof WorkspaceDriver.Error || error.cause instanceof WorkspaceDriver.ProviderNotFound)
    return new ServiceUnavailableError({
      service: environment,
      message: `workspace ${environment} is unavailable: ${error.cause.message}`,
    })
  if (error.cause instanceof Workspace.NotFound) return new FileNotFoundError({ path, message: error.cause.message })
  if (error.transient || error.cause instanceof NotSent)
    return new ServiceUnavailableError({ service: environment, message: `environment ${environment} is unavailable` })
  const reason = error.cause instanceof Error ? error.cause.message : String(error.cause)
  if (/EACCES|EPERM|permission denied|access is denied/i.test(reason))
    return new ForbiddenError({ message: `${environment} could not serve ${path}: ${reason}` })
  return new ConflictError({ message: `${environment} could not serve ${path}: ${reason}`, resource: path })
}

export const makeSessionAsset = Effect.gen(function* () {
  const session = yield* Session.Service
  const assets = yield* SessionAsset.Service
  const blobs = yield* BlobStore.Service
  const environments = yield* Environments.Service
  const auth = yield* ServerAuth.Config
  const global = yield* Global.Service
  const locations = yield* LocationServiceMap.Service
  // Thumbnails are disposable derivatives, so they live in the cache directory rather than beside what they describe.
  const thumbCache = makeThumbCache({ directory: path.join(global.cache, "asset-thumbs") })
  const videoPoster = makeVideoPoster()

  // The route has no Location of its own, so the flag is read from the server's base configuration, as machines' is.
  const assetsEnabled = Flag.enabled("session_asset").pipe(
    Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(global.config) }))),
    Effect.orElseSucceed(() => false),
  )
  const requireEnabled = Effect.gen(function* () {
    if (yield* assetsEnabled) return
    return yield* new ServiceUnavailableError({
      message: "Session assets are off. Turn on the session_asset flag.",
      service: "session_asset",
    })
  })
  const requireSession = (sessionID: Session.ID) =>
    session.get(sessionID).pipe(Effect.catchTag("Session.NotFoundError", missingSession))
  const missingAsset = (sessionID: Session.ID, assetID: string) =>
    new AssetNotFoundError({ sessionID, assetID, message: `Asset not found: ${assetID}` })

  // A ticket replaces credentials for one session's content URLs, which media elements load without headers.
  const authorize = Effect.fnUntraced(function* (
    sessionID: Session.ID,
    request: HttpServerRequest.HttpServerRequest,
    ticket: string | undefined,
  ) {
    if (!ServerAuth.required(auth)) return
    if (ticket && !ServerAuth.verifySessionAssetTicket(ticket, sessionID, auth))
      return yield* new UnauthorizedError({
        message: "Session asset ticket is invalid, expired or for another session",
      })
    if (!ticket && !(yield* authorizedRequest(request, auth)))
      return yield* new UnauthorizedError({ message: "Authentication required" })
  })

  // A conditional request is answered before any bytes are read or decoded, with the headers the 200 would carry.
  const notModified = (etag: string, cacheControl: string, lastModified?: string) =>
    HttpServerResponse.empty({
      status: 304,
      headers: {
        "cache-control": cacheControl,
        etag,
        ...(lastModified === undefined ? {} : { "last-modified": lastModified }),
        "referrer-policy": "no-referrer",
        "x-content-type-options": "nosniff",
        "content-security-policy": ContentHeaders.CONTENT_SECURITY_POLICY,
      },
    })

  return {
    list: Effect.fn("SessionAssetHandler.list")(function* (sessionID: Session.ID, query: ListInput) {
      yield* requireEnabled
      return yield* assets.list(yield* requireSession(sessionID), query)
    }),
    ticket: Effect.fn("SessionAssetHandler.ticket")(function* (sessionID: Session.ID) {
      yield* requireEnabled
      yield* requireSession(sessionID)
      const issued = ServerAuth.required(auth) ? ServerAuth.issueSessionAssetTicket(auth, sessionID) : undefined
      if (!issued) return { data: {} }
      return { data: { ticket: issued.ticket, expires: issued.expires } }
    }),
    content: Effect.fn("SessionAssetHandler.content")(function* (
      sessionID: Session.ID,
      assetID: string,
      request: HttpServerRequest.HttpServerRequest,
      ticket: string | undefined,
    ) {
      yield* authorize(sessionID, request, ticket)
      yield* requireEnabled
      const info = yield* requireSession(sessionID)
      const asset = yield* assets.get(info, assetID)
      if (!asset) return yield* missingAsset(sessionID, assetID)

      // A file on disk is served where it lives while it is still there; the blob keeps the bytes as they were shown.
      if (asset.path !== undefined) {
        const path = asset.path
        const environmentID = Environment.ID.make(asset.environmentID ?? Environment.localID)
        // With a blob to fall back to, a cold sandbox is skipped instead of woken just to be asked for a file.
        const environment =
          asset.blobID !== undefined && (yield* environments.availability(environmentID))._tag !== "Ready"
            ? undefined
            : yield* environments.lookup(environmentID).pipe(
                Effect.catchTags({
                  "Machines.NotFound": () => Effect.succeed(undefined),
                  "Workspace.NotFound": () => Effect.succeed(undefined),
                }),
              )
        if (environment) {
          const served = yield* serveEnvironmentFile({
            environment,
            absolute: path,
            request,
            label: path,
            mime: asset.mime,
            name: asset.name,
          }).pipe(
            Effect.map(Option.some),
            Effect.catchTag("Environment.NotFound", () => Effect.succeed(Option.none())),
            Effect.catchTag("Environment.WrongKind", () => Effect.succeed(Option.none())),
            // The blob keeps the bytes as they were shown, so a failed read only ends the request without one.
            Effect.catchTag("Environment.Failed", (error) =>
              asset.blobID === undefined
                ? Effect.fail(environmentFailure(environmentID, path, error))
                : Effect.succeed(Option.none()),
            ),
          )
          if (Option.isSome(served)) return served.value
        }
        if (asset.blobID === undefined)
          return yield* new FileNotFoundError({ path, message: `File not found: ${path}` })
      }

      if (asset.blobID !== undefined) {
        const served = yield* serveBlobContent(blobs, asset.blobID, request, {
          name: asset.name,
          mime: asset.mime,
        }).pipe(
          Effect.map(Option.some),
          Effect.catchTag("BlobStore.NotFoundError", () => Effect.succeed(Option.none())),
        )
        if (Option.isSome(served)) return served.value
        if (!asset.key.startsWith("sha256:")) return yield* missingAsset(sessionID, assetID)
      }

      if (!asset.key.startsWith("sha256:")) return yield* missingAsset(sessionID, assetID)
      const hash = BlobStore.Hash.make(asset.key.slice("sha256:".length))
      // The blob row for these bytes, which the index may not have linked to this asset.
      if (blobs.supported) {
        const blobID = yield* assets.findBlob(hash)
        // An ID already served and missed above would miss the same way here.
        if (blobID && blobID !== asset.blobID) {
          const served = yield* serveBlobContent(blobs, blobID, request, { name: asset.name, mime: asset.mime }).pipe(
            Effect.map(Option.some),
            Effect.catchTag("BlobStore.NotFoundError", () => Effect.succeed(Option.none())),
          )
          if (Option.isSome(served)) return served.value
        }
      }
      const fallback = yield* assets.readFallback(asset)
      if (fallback)
        return yield* serveImmutableBytes(request, {
          etag: `"${hash}"`,
          mime: fallback.mime,
          bytes: fallback.data,
          name: asset.name,
        })
      return yield* missingAsset(sessionID, assetID)
    }),
    thumb: Effect.fn("SessionAssetHandler.thumb")(function* (
      sessionID: Session.ID,
      assetID: string,
      query: { readonly w?: number; readonly fit?: ThumbFit; readonly ticket?: string },
      request: HttpServerRequest.HttpServerRequest,
    ) {
      yield* authorize(sessionID, request, query.ticket)
      yield* requireEnabled
      const info = yield* requireSession(sessionID)
      const asset = yield* assets.get(info, assetID)
      // An unknown asset, or one with no picture to show: audio, a document or another unsupported type.
      if (!asset || (asset.type !== "image" && asset.type !== "video")) return yield* missingAsset(sessionID, assetID)
      const bucket = snapWidth(query.w)
      const fit = query.fit ?? "cover"
      const unavailable = () => missingAsset(sessionID, assetID)

      // A file on disk is thumbnailed where it is while it is still there; the blob keeps the bytes as they were shown.
      if (asset.path !== undefined) {
        const absolute = asset.path
        const environmentID = Environment.ID.make(asset.environmentID ?? Environment.localID)
        // With a blob to fall back to, a cold sandbox is skipped instead of woken just to be asked for a file.
        const environment =
          asset.blobID !== undefined && (yield* environments.availability(environmentID))._tag !== "Ready"
            ? undefined
            : yield* environments.lookup(environmentID).pipe(
                Effect.catchTags({
                  "Machines.NotFound": () => Effect.succeed(undefined),
                  "Workspace.NotFound": () => Effect.succeed(undefined),
                }),
              )
        // A remote video's bytes would have to cross the link just to make a poster; its blob holds the same frame.
        if (environment && (asset.type === "image" || environment.local)) {
          // A one-byte read follows symlinks and checks the kind, size and mtime before anything is decoded.
          const probe = yield* environment.files.read(absolute, { offset: 0, length: 1 }).pipe(
            Effect.map(Option.some),
            Effect.catchTag("Environment.NotFound", () => Effect.succeed(Option.none())),
            Effect.catchTag("Environment.WrongKind", () => Effect.succeed(Option.none())),
            Effect.catchTag("Environment.Failed", (error) =>
              asset.blobID === undefined
                ? Effect.fail(environmentFailure(environmentID, absolute, error))
                : Effect.succeed(Option.none()),
            ),
          )
          if (Option.isSome(probe)) {
            const size = probe.value.info.size
            const mtimeMs = probe.value.info.mtimeMs
            // The version keeps an older cache entry from answering with bytes this pipeline no longer produces.
            const cacheKey = `v1:file:${asset.type}:${environmentID}:${absolute}:${size}:${mtimeMs}:${bucket}:${fit}`
            const etag = `W/"thumb-${createHash("sha256").update(cacheKey).digest("hex").slice(0, 16)}"`
            const lastModified = mtimeMs > 0 ? new Date(mtimeMs).toUTCString() : undefined
            if (matchesWeakIfNoneMatch(request, etag))
              return notModified(etag, "private, no-cache, no-transform", lastModified)
            // A live thumbnail comes from the image's bytes, or from a video's frame through the host `ffmpeg`.
            const source = Effect.gen(function* () {
              if (asset.type === "video") return yield* videoPoster.extract(absolute, bucket, fit)
              if (size === 0 || size > MAX_IMAGE_SOURCE_BYTES) return undefined
              const read = yield* environment.files
                .read(absolute, { offset: 0, length: size })
                .pipe(Effect.orElseSucceed(() => undefined))
              if (read === undefined) return undefined
              return yield* imageThumb(absolute, read.bytes, bucket, fit)
            })
            const result = yield* thumbCache.getOrCreate(cacheKey, source)
            if (result === undefined) return yield* unavailable()
            return serveLiveThumb(request, { etag, lastModified, name: asset.name, result })
          }
        }
        if (asset.blobID === undefined) {
          // A remote video with no blob has no frame to offer without pulling the whole file over the link.
          if (asset.type === "video" && environment && !environment.local) return yield* unavailable()
          return yield* new FileNotFoundError({ path: absolute, message: `File not found: ${absolute}` })
        }
      }

      // The bytes themselves never change, so the ETag names the asset, its width and its fit rather than a file version.
      const hash = asset.key.startsWith("sha256:")
        ? BlobStore.Hash.make(asset.key.slice("sha256:".length))
        : undefined
      const immutableID = asset.blobID ?? hash
      if (immutableID === undefined) return yield* unavailable()
      // The version keeps an older cache entry from answering with bytes this pipeline no longer produces.
      const cacheKey = `v1:blob:${asset.type}:${immutableID}:${bucket}:${fit}`
      const etag = `"thumb-${createHash("sha256").update(cacheKey).digest("hex").slice(0, 16)}"`
      // The blob row that holds these bytes, which the index may not have linked to this asset.
      const blobID = asset.blobID ?? (hash === undefined ? undefined : yield* assets.findBlob(hash))
      const present =
        blobID === undefined
          ? false
          : yield* blobs.get(blobID).pipe(
              Effect.as(true),
              Effect.catchTag("BlobStore.NotFoundError", () => Effect.succeed(false)),
            )

      if (asset.type === "video") {
        // ffmpeg needs a file on disk, which the blob store names for the blob the asset shows, keyed or not.
        if (!blobs.supported || blobID === undefined || !present) return yield* unavailable()
        if (matchesWeakIfNoneMatch(request, etag)) return notModified(etag, "private, max-age=31536000, immutable")
        const blobPath = yield* blobs.pathFor(blobID).pipe(Effect.orElseSucceed(() => undefined))
        if (blobPath === undefined) return yield* unavailable()
        const result = yield* thumbCache.getOrCreate(cacheKey, videoPoster.extract(blobPath, bucket, fit))
        if (result === undefined) return yield* unavailable()
        return yield* serveImmutableBytes(request, {
          etag,
          mime: result.mime,
          bytes: result.bytes,
          name: thumbFileName(asset.name, result.mime),
        })
      }

      // An image is revalidated before it is decoded, so a client that already has the thumbnail reads no bytes.
      if (present && matchesWeakIfNoneMatch(request, etag))
        return notModified(etag, "private, max-age=31536000, immutable")
      // An image's bytes come from its blob, or from the base64 its message still holds.
      const source = Effect.gen(function* () {
        if (blobID === undefined) {
          const fallback = yield* assets.readFallback(asset)
          if (fallback === undefined || fallback.data.byteLength > MAX_IMAGE_SOURCE_BYTES) return undefined
          return yield* imageThumb(asset.id, fallback.data, bucket, fit)
        }
        const blob = yield* blobs
          .get(blobID)
          .pipe(Effect.catchTag("BlobStore.NotFoundError", () => Effect.succeed(undefined)))
        if (blob === undefined || blob.bytes === 0 || blob.bytes > MAX_IMAGE_SOURCE_BYTES) return undefined
        const stream = yield* blobs
          .content(blobID)
          .pipe(Effect.catchTag("BlobStore.NotFoundError", () => Effect.succeed(undefined)))
        if (stream === undefined) return undefined
        const bytes = yield* Stream.runCollect(stream).pipe(Effect.map((chunks) => Buffer.concat([...chunks])))
        return yield* imageThumb(asset.id, bytes, bucket, fit)
      })
      const result = yield* thumbCache.getOrCreate(cacheKey, source)
      if (result === undefined) return yield* unavailable()
      return yield* serveImmutableBytes(request, {
        etag,
        mime: result.mime,
        bytes: result.bytes,
        name: thumbFileName(asset.name, result.mime),
      })
    }),
  }
})
