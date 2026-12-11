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
import { Effect, Option } from "effect"
import type { HttpServerRequest } from "effect/http"
import { ServerAuth } from "../auth"
import { authorizedRequest } from "../middleware/authorization"
import { serveBlobContent, serveImmutableBytes } from "./blob"
import { serveEnvironmentFile } from "./machine"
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
  }
})
