import type { Environment } from "@opencode/schema/environment"
import type { Workspace } from "@opencode/schema/workspace"

/** Structural subset of standard WebSocket (DOM, Bun, Node, and Cloudflare Workers `workerd`). */
export interface WebSocketLike {
  readonly readyState: number
  binaryType?: string
  send(data: Uint8Array<ArrayBuffer>): void
  close(code?: number, reason?: string): void
  addEventListener(type: "open" | "close" | "error", listener: () => void): void
  addEventListener(type: "message", listener: (event: { readonly data: unknown }) => void): void
  removeEventListener?(type: "open" | "close" | "error", listener: () => void): void
  removeEventListener?(type: "message", listener: (event: { readonly data: unknown }) => void): void
}

/** Narrow host-identity capability passed to Promise workspace providers; never exposes the raw private seed. */
export interface HostIdentity {
  /** The host's 32-byte Ed25519 public key (pass to `opencode-worker serve --allow-home`). */
  readonly publicKey: () => Promise<Uint8Array>
  /** Sign a Noise XX handshake payload with the host's Ed25519 key. */
  readonly sign: (bytes: Uint8Array) => Promise<Uint8Array>
}

export interface ExecInput {
  readonly command: string
  readonly args: ReadonlyArray<string>
  readonly cwd: string
  readonly env: Readonly<Record<string, string | undefined>>
  readonly stdin: ReadableStream<Uint8Array> | "ignore"
  /**
   * Aborted when spawning is interrupted or the owning scope tears down. Implementations should abort
   * pending spawn work and terminate the process if it is still running.
   */
  readonly signal: AbortSignal
}

export interface ExecProcess {
  readonly pid: number
  readonly stdout: ReadableStream<Uint8Array>
  readonly stderr: ReadableStream<Uint8Array>
  readonly exitCode: Promise<{ readonly code: number | null; readonly signal?: string }>
  readonly kill: (signal?: string) => Promise<void> | void
}

export interface EnvironmentFilesImpl {
  readonly read: (
    path: string,
    range?: { readonly offset: number; readonly length: number },
  ) => Promise<{ readonly info: Environment.FileInfo; readonly bytes: Uint8Array }>
  readonly write: (path: string, bytes: Uint8Array) => Promise<void>
  readonly stat: (path: string) => Promise<Environment.FileInfo>
  readonly list: (path: string) => Promise<ReadonlyArray<Environment.DirEntry>>
  readonly remove: (path: string) => Promise<void>
  readonly move: (from: string, to: string) => Promise<void>
  readonly mkdir: (path: string) => Promise<void>
  readonly append: (path: string, bytes: Uint8Array) => Promise<void>
}

export interface DriverOptions {
  readonly shell?: string
  readonly caseInsensitive?: boolean
  readonly home?: string | (() => Promise<string | undefined>)
  readonly rg?: string | (() => Promise<string>)
}

/** Opaque single-use environment execution handle returned by `EnvironmentDriver` or `WorkerTransport`. */
export interface Driver {
  readonly close: () => Promise<void>
}

export interface MemoryDriver extends Driver {
  readonly symlink: (target: string, path: string) => Promise<void>
}

export interface MakeDriverInput {
  readonly exec: (input: ExecInput) => Promise<ExecProcess>
  readonly files?: Partial<EnvironmentFilesImpl>
  readonly options?: DriverOptions
  readonly close?: () => Promise<void> | void
}

export interface FromWebSocketInput {
  readonly id: Workspace.ID | Environment.ID
  readonly socket: WebSocketLike
  readonly peerKey: Uint8Array
  readonly hostIdentity: HostIdentity
}

export interface DialWebSocketInput {
  readonly id: Workspace.ID | Environment.ID
  readonly url: string
  readonly peerKey: Uint8Array
  readonly hostIdentity: HostIdentity
  /** Extra HTTP upgrade headers. Supported on Bun and Node; standard browser and `workerd` `WebSocket` constructors ignore or reject headers (use `fetch()` + `fromWebSocket` on `workerd`). */
  readonly headers?: Readonly<Record<string, string>>
}

export interface FromStdioInput {
  readonly id: Workspace.ID | Environment.ID
  readonly stdin: WritableStream<Uint8Array>
  readonly stdout: ReadableStream<Uint8Array>
  readonly close?: () => Promise<void> | void
}

export interface PromiseWorkspaceProvider {
  readonly options?: DriverOptions
  readonly create: (input: {
    readonly workspaceID: Workspace.ID
    readonly hostIdentity: HostIdentity
    readonly signal: AbortSignal
  }) => Promise<{ readonly binding: Workspace.Binding }>
  /**
   * Connects to the workspace resource and returns a fresh `Driver`.
   * Ownership of the returned `Driver` transfers to OpenCode (closed automatically when the connection drops);
   * return a new `Driver` on each call rather than caching a handle across calls.
   */
  readonly connect: (input: {
    readonly workspaceID: Workspace.ID
    readonly binding: Workspace.Binding
    readonly saveBinding: (binding: Workspace.Binding) => Promise<void>
    readonly hostIdentity: HostIdentity
    readonly signal: AbortSignal
  }) => Promise<Driver>
  readonly suspendForIdle: (input: {
    readonly workspaceID: Workspace.ID
    readonly binding: Workspace.Binding
    readonly saveBinding: (binding: Workspace.Binding) => Promise<void>
    readonly signal: AbortSignal
  }) => Promise<void>
  readonly destroy: (input: {
    readonly workspaceID: Workspace.ID
    readonly binding: Workspace.Binding | null
    readonly signal: AbortSignal
  }) => Promise<void>
}
