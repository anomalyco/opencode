import type { SessionUpdate } from "@agentclientprotocol/sdk"

export function completion(notificationID: string, metadata: Record<string, unknown> | undefined) {
  if (metadata?.source !== "shell" || typeof metadata.shellID !== "string" || typeof metadata.jobID !== "string")
    return undefined

  return {
    shellID: metadata.shellID,
    update: {
      sessionUpdate: "session_info_update",
      _meta: {
        "opencode/shell": {
          shellID: metadata.shellID,
          jobID: metadata.jobID,
          notificationID,
          ...(typeof metadata.state === "string" ? { state: metadata.state } : {}),
          ...(typeof metadata.exit === "number" ? { exit: metadata.exit } : {}),
          ...(typeof metadata.signal === "string" ? { signal: metadata.signal } : {}),
          ...(typeof metadata.timeout === "boolean" ? { timeout: metadata.timeout } : {}),
          ...(typeof metadata.killed === "boolean" ? { killed: metadata.killed } : {}),
        },
      },
    } satisfies SessionUpdate,
  }
}

export * as ACPShell from "./shell"
