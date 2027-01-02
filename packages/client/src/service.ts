/** Connection details for a local OpenCode service. */
export type Endpoint = {
  /** Base URL of the service. */
  readonly url: string
  /** Authentication required by the service, when configured. */
  readonly auth?: {
    /** HTTP authentication scheme. */
    readonly type: "basic"
    /** Basic authentication username. */
    readonly username: string
    /** Basic authentication password. */
    readonly password: string
  }
}

/** Options used to discover the local OpenCode service. */
export type DiscoverOptions = {
  /** Absolute registration file path. Defaults to the XDG state directory. */
  readonly file?: string
  /** Required exact service version or compatibility predicate. */
  readonly version?: string | ((version: string) => boolean)
}

/** Reason ensuring the service requires a new process. */
export type EnsureReason = "missing" | "version-mismatch"

/** Options used to ensure the local OpenCode service is running. */
export type EnsureOptions = DiscoverOptions & {
  /** Service command and arguments. Defaults to `opencode serve --service`. */
  readonly command?: ReadonlyArray<string>
  /** Environment variables added to the inherited service process environment. */
  readonly env?: Readonly<Record<string, string>>
  /** Called once before spawning a new service process. */
  readonly onStart?: (reason: EnsureReason, previousVersion?: string) => void
}

/** After SIGTERM, a service has this many milliseconds to tear down before it reports what is stuck and exits. */
export const shutdownDeadline = 10_000

/** Milliseconds a service then takes to flush its logs before it exits. */
export const shutdownLogFlush = 1_500

/** Options used to inspect the local OpenCode service. */
export type StatusOptions = {
  /** Absolute registration file path. Defaults to the XDG state directory. */
  readonly file?: string
  /** Milliseconds before an unanswered health probe counts as unresponsive. */
  readonly requestTimeout?: number
}

/** State of the registered local OpenCode service. */
export type Status =
  | {
      /** A ready, compatible service that can be used. */
      readonly state: "running"
      /** Connection details for the ready service. */
      readonly endpoint: Endpoint
    }
  | {
      /** The service answered that it is still starting. */
      readonly state: "starting"
      /** Registered service process identifier. */
      readonly pid: number
    }
  | {
      /** The registered process is alive but did not answer its health probe in time. */
      readonly state: "unresponsive"
      /** Registered service process identifier. */
      readonly pid: number
    }
  | {
      /** The service failed to start or uses an incompatible health protocol. */
      readonly state: "failed"
      /** Registered service process identifier. */
      readonly pid: number
    }
  | {
      /** No live service is registered. */
      readonly state: "stopped"
    }

/** Options used to stop the local OpenCode service. */
export type StopOptions = {
  /** Absolute registration file path. Defaults to the XDG state directory. */
  readonly file?: string
  /** How to handle persistent terminals before stopping the service. */
  readonly pty?: "clear" | "handoff"
}

/** Contents of the local service registration file. */
export type Info = {
  /** Unique service instance identifier. */
  readonly id?: string
  /** OpenCode version served by the process. */
  readonly version?: string
  /** Base URL advertised by the service. */
  readonly url: string
  /** Operating system process identifier. */
  readonly pid: number
  /** Private service password, when authentication is enabled. */
  readonly password?: string
}
