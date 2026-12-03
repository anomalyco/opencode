export * as AcpProbe from "./probe.js"

import type { SessionConfigOption } from "@agentclientprotocol/sdk"
import { AcpConnection } from "./connection.js"

export interface Model {
  readonly id: string
  readonly name: string
}

export interface Result {
  /** Undefined when the harness never answered. */
  readonly signedIn?: boolean
  readonly models: ReadonlyArray<Model>
  /** Whether the harness said in `initialize` that it accepts HTTP MCP servers. */
  readonly mcpHttp?: boolean
  readonly problem?: string
}

export interface Target {
  readonly id: string
  readonly command: string
  readonly args: ReadonlyArray<string>
}

/** What the user runs once to sign a harness in. */
export const loginHint = (target: Target) => (target.id === "claude" ? "claude /login" : `${target.command} --login`)

/** The model selector among a session's config options, when the harness offers one. */
export function modelOption(options: ReadonlyArray<SessionConfigOption> | null | undefined) {
  return options?.find(
    (option): option is Extract<SessionConfigOption, { type: "select" }> =>
      option.category === "model" && option.type === "select",
  )
}

export function modelsOf(option: Extract<SessionConfigOption, { type: "select" }>): Model[] {
  return option.options.flatMap((entry) =>
    "group" in entry ? entry.options.map((item) => ({ id: item.value, name: item.name })) : [{ id: entry.value, name: entry.name }],
  )
}

/** Starts the harness, lists its models through a throwaway session and stops it. */
export async function run(target: Target, cwd: string, timeoutMs = 30_000): Promise<Result> {
  const timer = { id: undefined as ReturnType<typeof setTimeout> | undefined }
  const timeout = new Promise<never>((_, reject) => {
    timer.id = setTimeout(() => reject(new Error(`${target.command} did not answer within ${timeoutMs / 1000}s`)), timeoutMs)
  })
  const connection = { current: undefined as AcpConnection.Interface | undefined }
  const work = async (): Promise<Result> => {
    const opened = await AcpConnection.open(
      { command: target.command, args: target.args, cwd },
      { sessionUpdate: () => undefined, requestPermission: async () => ({ outcome: { outcome: "cancelled" } }) },
    )
    connection.current = opened
    const mcpHttp = opened.initialized.agentCapabilities?.mcpCapabilities?.http === true
    const created = await opened.guard(opened.rpc.newSession({ cwd, mcpServers: [] })).catch((error: unknown) => {
      if (AcpConnection.isAuthError(error) || opened.initialized.authMethods?.length) return undefined
      throw error
    })
    if (!created) return { signedIn: false, mcpHttp, models: [], problem: `Not signed in: run \`${loginHint(target)}\` once` }
    const option = modelOption(created.configOptions)
    return { signedIn: true, mcpHttp, models: option ? modelsOf(option) : [] }
  }
  return Promise.race([work(), timeout])
    .catch(
      (error: unknown): Result => ({
        models: [],
        problem: error instanceof Error ? error.message : String(error),
      }),
    )
    .finally(() => {
      clearTimeout(timer.id)
      connection.current?.close()
    })
}
