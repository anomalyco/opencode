import type { EnvironmentDriver } from "@opencode/core/environment/driver"
import type { Link } from "@opencode/core/machine/link"
import { WorkerClient } from "@opencode/core/machine/worker-client"
import type { Environment } from "@opencode/schema/environment"
import type { Workspace } from "@opencode/schema/workspace"
import type { Effect, Scope } from "effect"

export type StdioPipe = WorkerClient.StdioPipe

/**
 * Pipe mode: speaks 4-byte big-endian length-prefixed JSON frames over an authenticated duplex byte stream
 * (such as container `exec`) and returns a scoped `EnvironmentDriver.Driver`.
 */
export const stdio = (
  id: Environment.ID | Workspace.ID,
  io: StdioPipe,
): Effect.Effect<EnvironmentDriver.Driver, Link.Refused, Scope.Scope> => WorkerClient.stdio(id, io)

export const encodeStdioFrame = WorkerClient.encodeStdioFrame
export const createStdioFrameDecoder = WorkerClient.createStdioFrameDecoder
