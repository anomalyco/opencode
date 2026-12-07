import type { EnvironmentDriver } from "@opencode/core/environment/driver"
import type { Link } from "@opencode/core/machine/link"
import { WorkerClient } from "@opencode/core/machine/worker-client"
import type { WorkspaceProvider } from "@opencode/core/workspace/provider"
import type { Environment } from "@opencode/schema/environment"
import type { Workspace } from "@opencode/schema/workspace"
import type { Effect, Scope } from "effect"

export type WebSocketLike = WorkerClient.WebSocketLike
export type StdioPipe = WorkerClient.StdioPipe

export interface DialOptions {
  readonly peerKey: Uint8Array
  readonly hostIdentity: WorkspaceProvider.HostIdentity
}

export const fromWebSocket = WorkerClient.fromWebSocket

/**
 * Pull mode: attaches to a listening `opencode-worker serve` over a binary `Link.Carrier`,
 * authenticates via Noise XX against `peerKey` using `hostIdentity`, and returns a scoped `EnvironmentDriver.Driver`.
 */
export const dial = (
  id: Environment.ID | Workspace.ID,
  carrier: Link.Carrier,
  options: DialOptions,
): Effect.Effect<EnvironmentDriver.Driver, Link.Refused, Scope.Scope> => WorkerClient.dial(id, carrier, options)

/**
 * Pipe mode: speaks 4-byte big-endian length-prefixed JSON frames over an authenticated duplex byte stream
 * (such as `ssh host opencode-worker stdio` or container `exec`) and returns a scoped `EnvironmentDriver.Driver`.
 */
export const stdio = (
  id: Environment.ID | Workspace.ID,
  io: StdioPipe,
): Effect.Effect<EnvironmentDriver.Driver, Link.Refused, Scope.Scope> => WorkerClient.stdio(id, io)

export const encodeStdioFrame = WorkerClient.encodeStdioFrame
export const createStdioFrameDecoder = WorkerClient.createStdioFrameDecoder
