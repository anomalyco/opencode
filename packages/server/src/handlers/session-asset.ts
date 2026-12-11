import { App } from "@opencode/core/app"
import { BlobStore } from "@opencode/core/blob-store"
import { Config } from "@opencode/core/config"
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
import type { Info, ListInput } from "@opencode/schema/session-asset"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Global } from "@opencode/util/global"
import { Context, Effect, Layer, Option, Stream } from "effect"
import { type HttpServerRequest, HttpServerResponse } from "effect/http"
import { createHash } from "node:crypto"
import { ServerAuth } from "../auth"
import { ContentHeaders } from "../content-headers"
import { authorizedRequest } from "../middleware/authorization"
import { serveBlobContent, serveImmutableBytes } from "./blob"
import { machinesEnabled, serveEnvironmentFile } from "./machine"
import {
  AssetThumb,
  MAX_IMAGE_SOURCE_BYTES,
  matchesWeakIfNoneMatch,
  serveLiveThumb,
  snapWidth,
  thumbFileName,
  type ThumbFit,
} from "./session-asset-thumb"
import { missingSession } from "./session-error"

// `session.asset*` routes of the `server.session` group: the asset index, the ticket that lets a media element
// read one, and the bytes themselves. Every route needs the `session_asset` flag.

const baseConfigSessionAssetsEnabled = Effect.gen(function* () {
  const global = yield* Global.Service
  const locations = yield* LocationServiceMap.Service
  return Flag.enabled("session_asset").pipe(
    Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(global.config) }))),
    Effect.orElseSucceed(() => false),
  )
})

/**
 * Server-level `session_asset` flag provider. Defaults to reading `Flag.enabled("session_asset")` from the server's
 * base configuration Location; workerd replaces it with `SessionAssetFlag.inline` so asset handling never boots a
 * Location.
 */
export namespace SessionAssetFlag {
  export interface Interface {
    readonly enabled: Effect.Effect<boolean>
  }

  export class Service extends Context.Service<Service, Interface>()("@opencode/Server/SessionAssetFlag") {}

  export const node = makeGlobalNode({
    service: Service,
    layer: Layer.effect(
      Service,
      Effect.map(baseConfigSessionAssetsEnabled, (enabled) => Service.of({ enabled })),
    ),
    deps: [Global.node, LocationServiceMap.node],
  })

  export const inline = (content?: string) =>
    makeGlobalNode({
      service: Service,
      layer: Layer.effect(
        Service,
        Effect.gen(function* () {
          const app = yield* App.Service
          const document = content !== undefined ? Config.parseInline(content) : Option.none()
          const entries = Option.isSome(document) ? [document.value] : []
          return Service.of({
            enabled: Effect.map(
              Flag.Overrides,
              (overrides) => Flag.resolve({ entries, channel: app.channel, overrides }).session_asset.enabled,
            ),
          })
        }),
      ),
      deps: [App.node],
    })
}

/** Whether the `session_asset` flag is on in the server's base configuration. */
export const sessionAssetsEnabled = Effect.gen(function* () {
  const flag = Option.getOrUndefined(yield* Effect.serviceOption(SessionAssetFlag.Service))
  if (flag) return flag.enabled
  return yield* baseConfigSessionAssetsEnabled
})

/** Where an asset's bytes come from: a live environment file, a stored blob, or immutable inline/legacy bytes. */
export type AssetSource =
  | {
      readonly _tag: "live"
      readonly environmentID: Environment.ID
      readonly environment: Environment.Interface
      readonly path: string
      readonly mime: string
      readonly name?: string
    }
  | {
      readonly _tag: "blob"
      readonly blobID: BlobStore.ID
      readonly mime: string
      readonly name?: string
      readonly immutable: boolean
    }
  | {
      readonly _tag: "bytes"
      readonly hash: BlobStore.Hash
      readonly mime: string
      readonly data: Uint8Array
      readonly name?: string
      readonly immutable: boolean
    }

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
  const assetsFlag = yield* sessionAssetsEnabled
  const machinesFlag = yield* machinesEnabled
  const assetThumb = yield* AssetThumb.Service

  const requireEnabled = Effect.gen(function* () {
    if (yield* assetsFlag) return
    return yield* new ServiceUnavailableError({
      message: "Session assets are off. Turn on the session_asset flag.",
      service: "session_asset",
    })
  })
  const requireSession = (sessionID: Session.ID) =>
    session.get(sessionID).pipe(Effect.catchTag("Session.NotFoundError", missingSession))
  const missingAsset = (sessionID: Session.ID, assetID: string) =>
    new AssetNotFoundError({ sessionID, assetID, message: `Asset not found: ${assetID}` })

  const authorizeEnvironment = (
    sessionInfo: Session.Info,
    targetEnvID: Environment.ID,
  ): Effect.Effect<void, ForbiddenError> =>
    Effect.gen(function* () {
      const workspaceID = sessionInfo.location.workspaceID
      if (workspaceID !== undefined && targetEnvID !== Environment.ID.make(workspaceID))
        return yield* new ForbiddenError({
          message: `Session workspace ${workspaceID} cannot access assets in ${targetEnvID}`,
        })
      if (
        targetEnvID !== Environment.localID &&
        !(workspaceID !== undefined && targetEnvID === Environment.ID.make(workspaceID)) &&
        !(yield* machinesFlag)
      )
        return yield* new ForbiddenError({ message: "Machines are disabled; enable experimental.machines" })
    })

  const resolveHashSource = Effect.fnUntraced(function* (
    sessionID: Session.ID,
    asset: Info,
    excludeBlobID?: BlobStore.ID,
  ) {
    if (!asset.key.startsWith("sha256:")) return undefined
    const hash = BlobStore.Hash.make(asset.key.slice("sha256:".length))
    // The blob row for these bytes, which the index may not have linked to this asset.
    if (blobs.supported) {
      const blobID = yield* assets.findBlob(sessionID, hash)
      if (blobID && blobID !== excludeBlobID)
        return { _tag: "blob" as const, blobID, mime: asset.mime, name: asset.name, immutable: true }
    }
    const fallback = yield* assets.readFallback(asset)
    if (fallback)
      return {
        _tag: "bytes" as const,
        hash,
        mime: fallback.mime,
        data: fallback.data,
        name: asset.name,
        immutable: true,
      }
    return undefined
  })

  const resolveAssetSource = (
    sessionInfo: Session.Info,
    asset: Info,
  ): Effect.Effect<
    AssetSource,
    AssetNotFoundError | FileNotFoundError | ForbiddenError | ConflictError | ServiceUnavailableError
  > =>
    Effect.gen(function* () {
      // A file on disk is served where it lives while it is still there; the blob keeps the bytes as they were shown.
      if (asset.path !== undefined) {
        const targetEnvID = Environment.ID.make(asset.environmentID ?? Environment.localID)
        yield* authorizeEnvironment(sessionInfo, targetEnvID)
        // With a blob to fall back to, a cold sandbox is skipped instead of woken just to be asked for a file.
        const environment =
          asset.blobID !== undefined && (yield* environments.availability(targetEnvID))._tag !== "Ready"
            ? undefined
            : yield* environments.lookup(targetEnvID).pipe(
                Effect.catchTags({
                  "Machines.NotFound": () => Effect.succeed(undefined),
                  "Workspace.NotFound": () => Effect.succeed(undefined),
                }),
              )
        if (environment)
          return {
            _tag: "live",
            environmentID: targetEnvID,
            environment,
            path: asset.path,
            mime: asset.mime,
            name: asset.name,
          } satisfies AssetSource
        if (asset.blobID !== undefined)
          return {
            _tag: "blob",
            blobID: asset.blobID,
            mime: asset.mime,
            name: asset.name,
            immutable: false,
          } satisfies AssetSource
        return yield* new FileNotFoundError({
          path: asset.path,
          message: `File not found: ${asset.path}`,
        })
      }

      if (asset.blobID !== undefined)
        return {
          _tag: "blob",
          blobID: asset.blobID,
          mime: asset.mime,
          name: asset.name,
          immutable: true,
        } satisfies AssetSource
      const hashSource = yield* resolveHashSource(sessionInfo.id, asset)
      if (hashSource) return hashSource
      return yield* missingAsset(sessionInfo.id, asset.id)
    })

  // A ticket replaces credentials for one session's asset, which media elements load without headers.
  const authorize = Effect.fnUntraced(function* (
    sessionID: Session.ID,
    assetID: string,
    request: HttpServerRequest.HttpServerRequest,
    ticket: string | undefined,
  ) {
    if (!ServerAuth.required(auth)) return
    if (ticket && !ServerAuth.verifySessionAssetTicket(ticket, { sessionID, assetID }, auth))
      return yield* new UnauthorizedError({
        message: "Session asset ticket is invalid, expired or for another asset",
      })
    if (!ticket && !(yield* authorizedRequest(request, auth)))
      return yield* new UnauthorizedError({ message: "Authentication required" })
  })

  const authorizeRepresentation = Effect.fnUntraced(function* (
    sessionID: Session.ID,
    asset: Info,
    ticket: string | undefined,
  ) {
    if (!ServerAuth.required(auth) || !ticket) return
    if (
      !ServerAuth.verifySessionAssetTicket(
        ticket,
        { sessionID, assetID: asset.id, representationKey: asset.key },
        auth,
      )
    )
      return yield* new UnauthorizedError({
        message: "Session asset ticket does not match this asset's current representation",
      })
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
    ticket: Effect.fn("SessionAssetHandler.ticket")(function* (
      sessionID: Session.ID,
      payload: { readonly assetIDs: ReadonlyArray<string> },
    ) {
      yield* requireEnabled
      const info = yield* requireSession(sessionID)
      if (!ServerAuth.required(auth)) return { data: { tickets: {} } }
      const now = Date.now()
      const issued = yield* Effect.forEach([...new Set(payload.assetIDs)], (assetID) =>
        Effect.gen(function* () {
          const asset = yield* assets.get(info, assetID)
          if (!asset) return undefined
          const ticket = ServerAuth.issueSessionAssetTicket(
            auth,
            { sessionID, assetID: asset.id, representationKey: asset.key },
            now,
          )
          if (!ticket) return undefined
          return { assetID: asset.id, ticket: ticket.ticket, expires: ticket.expires }
        }),
      )
      const present = issued.flatMap((item) => (item === undefined ? [] : [item]))
      const tickets = Object.fromEntries(present.map((item) => [item.assetID, item.ticket]))
      const expires = present.reduce<number | undefined>(
        (latest, item) => (latest === undefined || item.expires > latest ? item.expires : latest),
        undefined,
      )
      return { data: expires === undefined ? { tickets } : { tickets, expires } }
    }),
    content: Effect.fn("SessionAssetHandler.content")(function* (
      sessionID: Session.ID,
      assetID: string,
      request: HttpServerRequest.HttpServerRequest,
      ticket: string | undefined,
    ) {
      yield* authorize(sessionID, assetID, request, ticket)
      yield* requireEnabled
      const info = yield* requireSession(sessionID)
      const asset = yield* assets.get(info, assetID)
      if (!asset) return yield* missingAsset(sessionID, assetID)
      yield* authorizeRepresentation(sessionID, asset, ticket)

      const source = yield* resolveAssetSource(info, asset)
      if (source._tag === "bytes")
        return yield* serveImmutableBytes(request, {
          etag: `"${source.hash}"`,
          mime: source.mime,
          bytes: source.data,
          name: source.name,
          immutable: source.immutable,
        })

      if (source._tag === "live") {
        const served = yield* serveEnvironmentFile({
          environment: source.environment,
          absolute: source.path,
          request,
          label: source.path,
          mime: source.mime,
          name: source.name,
        }).pipe(
          Effect.map(Option.some),
          Effect.catchTag("Environment.NotFound", () => Effect.succeed(Option.none())),
          Effect.catchTag("Environment.WrongKind", () => Effect.succeed(Option.none())),
          // The blob keeps the bytes as they were shown, so a failed read only ends the request without one.
          Effect.catchTag("Environment.Failed", (error) =>
            asset.blobID === undefined
              ? Effect.fail(environmentFailure(source.environmentID, source.path, error))
              : Effect.succeed(Option.none()),
          ),
        )
        if (Option.isSome(served)) return served.value
        if (asset.blobID === undefined)
          return yield* new FileNotFoundError({
            path: source.path,
            message: `File not found: ${source.path}`,
          })
        return yield* serveBlobContent(blobs, asset.blobID, request, {
          name: asset.name,
          mime: asset.mime,
          immutable: false,
        }).pipe(
          Effect.catchTag("BlobStore.NotFoundError", () =>
            Effect.fail(
              new FileNotFoundError({
                path: source.path,
                message: `File not found: ${source.path}`,
              }),
            ),
          ),
        )
      }

      const served = yield* serveBlobContent(blobs, source.blobID, request, {
        name: source.name,
        mime: source.mime,
        immutable: source.immutable,
      }).pipe(
        Effect.map(Option.some),
        Effect.catchTag("BlobStore.NotFoundError", () => Effect.succeed(Option.none())),
      )
      if (Option.isSome(served)) return served.value
      if (!source.immutable) return yield* missingAsset(sessionID, assetID)
      const retry = yield* resolveHashSource(sessionID, asset, source.blobID)
      if (!retry) return yield* missingAsset(sessionID, assetID)
      if (retry._tag === "bytes")
        return yield* serveImmutableBytes(request, {
          etag: `"${retry.hash}"`,
          mime: retry.mime,
          bytes: retry.data,
          name: retry.name,
          immutable: retry.immutable,
        })
      const retried = yield* serveBlobContent(blobs, retry.blobID, request, {
        name: retry.name,
        mime: retry.mime,
        immutable: retry.immutable,
      }).pipe(
        Effect.map(Option.some),
        Effect.catchTag("BlobStore.NotFoundError", () => Effect.succeed(Option.none())),
      )
      if (Option.isSome(retried)) return retried.value
      return yield* missingAsset(sessionID, assetID)
    }),
    thumb: Effect.fn("SessionAssetHandler.thumb")(function* (
      sessionID: Session.ID,
      assetID: string,
      query: { readonly w?: number; readonly fit?: ThumbFit; readonly ticket?: string },
      request: HttpServerRequest.HttpServerRequest,
    ) {
      yield* authorize(sessionID, assetID, request, query.ticket)
      yield* requireEnabled
      const info = yield* requireSession(sessionID)
      const asset = yield* assets.get(info, assetID)
      if (!asset) return yield* missingAsset(sessionID, assetID)
      yield* authorizeRepresentation(sessionID, asset, query.ticket)
      // Fail fast before reading any bytes or resolving a source: audio, documents and unsupported runtimes have no thumb.
      if (!assetThumb.supported || (asset.type !== "image" && asset.type !== "video"))
        return yield* missingAsset(sessionID, assetID)
      const bucket = snapWidth(query.w)
      const fit = query.fit ?? "cover"

      const serveBytesThumb = (
        hash: BlobStore.Hash,
        data: Uint8Array,
        name: string | undefined,
        immutable: boolean,
      ) =>
        Effect.gen(function* () {
          if (asset.type === "video") return yield* missingAsset(sessionID, assetID)
          const cacheKey = `v1:blob:${asset.type}:${hash}:${bucket}:${fit}`
          const rawEtag = `"thumb-${createHash("sha256").update(cacheKey).digest("hex").slice(0, 16)}"`
          const etag = immutable ? rawEtag : `W/${rawEtag}`
          const cacheControl = immutable
            ? "private, max-age=31536000, immutable"
            : "private, no-cache, no-transform"
          if (matchesWeakIfNoneMatch(request, etag)) return notModified(etag, cacheControl)
          const result = yield* assetThumb.image({
            cacheKey,
            resource: asset.id,
            width: bucket,
            fit,
            read: Effect.succeed(data.byteLength <= MAX_IMAGE_SOURCE_BYTES ? data : undefined),
          })
          if (result === undefined) return yield* missingAsset(sessionID, assetID)
          return yield* serveImmutableBytes(request, {
            etag: rawEtag,
            mime: result.mime,
            bytes: result.bytes,
            name: thumbFileName(name, result.mime),
            immutable,
          })
        })

      const generateBlobThumb = (blobID: BlobStore.ID, blob: BlobStore.Info, immutable: boolean) =>
        Effect.gen(function* () {
          const cacheKey = `v1:blob:${asset.type}:${blobID}:${bucket}:${fit}`
          const rawEtag = `"thumb-${createHash("sha256").update(cacheKey).digest("hex").slice(0, 16)}"`
          const etag = immutable ? rawEtag : `W/${rawEtag}`
          const cacheControl = immutable
            ? "private, max-age=31536000, immutable"
            : "private, no-cache, no-transform"
          if (matchesWeakIfNoneMatch(request, etag)) return notModified(etag, cacheControl)
          const result =
            asset.type === "video"
              ? yield* assetThumb.videoFromStream({
                  cacheKey,
                  width: bucket,
                  fit,
                  open: blobs.content(blobID).pipe(Effect.orElseSucceed(() => undefined)),
                })
              : yield* assetThumb.image({
                  cacheKey,
                  resource: asset.id,
                  width: bucket,
                  fit,
                  read: Effect.gen(function* () {
                    if (blob.bytes > MAX_IMAGE_SOURCE_BYTES) return undefined
                    const stream = yield* blobs.content(blobID).pipe(Effect.orElseSucceed(() => undefined))
                    if (stream === undefined) return undefined
                    const chunks = yield* Stream.runCollect(stream)
                    return Buffer.concat([...chunks])
                  }),
                })
          if (result === undefined) return yield* missingAsset(sessionID, assetID)
          return yield* serveImmutableBytes(request, {
            etag: rawEtag,
            mime: result.mime,
            bytes: result.bytes,
            name: thumbFileName(asset.name, result.mime),
            immutable,
          })
        })

      const serveBlobThumb = (blobID: BlobStore.ID, immutable: boolean) =>
        Effect.gen(function* () {
          const blob = yield* blobs.get(blobID).pipe(
            Effect.catchTag("BlobStore.NotFoundError", () => Effect.succeed(undefined)),
          )
          if (blob !== undefined) return yield* generateBlobThumb(blobID, blob, immutable)
          if (!immutable) return yield* missingAsset(sessionID, assetID)
          const retry = yield* resolveHashSource(sessionID, asset, blobID)
          if (retry === undefined) return yield* missingAsset(sessionID, assetID)
          if (retry._tag === "bytes")
            return yield* serveBytesThumb(retry.hash, retry.data, retry.name, retry.immutable)
          const linkedBlob = yield* blobs.get(retry.blobID).pipe(
            Effect.catchTag("BlobStore.NotFoundError", () => Effect.succeed(undefined)),
          )
          if (linkedBlob === undefined) return yield* missingAsset(sessionID, assetID)
          return yield* generateBlobThumb(retry.blobID, linkedBlob, retry.immutable)
        })

      const source = yield* resolveAssetSource(info, asset)
      switch (source._tag) {
        case "live": {
          // A remote video's bytes would have to cross the link just to make a poster; its blob holds the same frame.
          if (asset.type === "video" && !source.environment.local) {
            if (asset.blobID !== undefined) return yield* serveBlobThumb(asset.blobID, false)
            return yield* missingAsset(sessionID, assetID)
          }
          // A one-byte read follows symlinks and checks the kind, size and mtime before anything is decoded.
          const probe = yield* source.environment.files.read(source.path, { offset: 0, length: 1 }).pipe(
            Effect.map(Option.some),
            Effect.catchTag("Environment.NotFound", () => Effect.succeed(Option.none())),
            Effect.catchTag("Environment.WrongKind", () => Effect.succeed(Option.none())),
            Effect.catchTag("Environment.Failed", (error) =>
              asset.blobID === undefined
                ? Effect.fail(environmentFailure(source.environmentID, source.path, error))
                : Effect.succeed(Option.none()),
            ),
          )
          if (Option.isNone(probe)) {
            if (asset.blobID !== undefined) return yield* serveBlobThumb(asset.blobID, false)
            return yield* new FileNotFoundError({
              path: source.path,
              message: `File not found: ${source.path}`,
            })
          }
          const size = probe.value.info.size
          const mtimeMs = probe.value.info.mtimeMs
          // The version keeps an older cache entry from answering with bytes this pipeline no longer produces.
          const cacheKey = `v1:file:${asset.type}:${source.environmentID}:${source.path}:${size}:${mtimeMs}:${bucket}:${fit}`
          const etag = `W/"thumb-${createHash("sha256").update(cacheKey).digest("hex").slice(0, 16)}"`
          const lastModified = mtimeMs > 0 ? new Date(mtimeMs).toUTCString() : undefined
          if (matchesWeakIfNoneMatch(request, etag))
            return notModified(etag, "private, no-cache, no-transform", lastModified)
          const result =
            asset.type === "video"
              ? yield* assetThumb.videoFromFile({ cacheKey, filePath: source.path, width: bucket, fit })
              : yield* assetThumb.image({
                  cacheKey,
                  resource: source.path,
                  width: bucket,
                  fit,
                  read: Effect.gen(function* () {
                    if (size <= 0 || size > MAX_IMAGE_SOURCE_BYTES) return undefined
                    const file = yield* source.environment.files
                      .read(source.path, { offset: 0, length: size })
                      .pipe(Effect.orElseSucceed(() => undefined))
                    return file?.bytes
                  }),
                })
          if (result === undefined) return yield* missingAsset(sessionID, assetID)
          return serveLiveThumb(request, { etag, lastModified, name: source.name, result })
        }
        case "blob":
          return yield* serveBlobThumb(source.blobID, source.immutable)
        case "bytes":
          return yield* serveBytesThumb(source.hash, source.data, source.name, source.immutable)
      }
    }),
  }
})

