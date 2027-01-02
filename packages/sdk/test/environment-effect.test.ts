import { describe, expect, test } from "bun:test"
import { makeFiles } from "@opencode/core/environment/index"
import { Environment } from "@opencode/schema/environment"
import { Workspace } from "@opencode/schema/workspace"
import { Effect } from "effect"
import {
  EnvironmentDriver,
  EnvironmentFiles,
  WorkerTransport,
  WorkspaceProvider,
} from "../src/environment/effect"

const utf8 = new TextDecoder("utf-8", { fatal: true })
const bytes = (value: string) => new TextEncoder().encode(value)

describe("@opencode/sdk/environment/effect", () => {
  test("re-exports canonical schema contracts and curated Effect helpers", async () => {
    expect(WorkspaceProvider.Binding).toBe(Workspace.Binding)
    expect(WorkspaceProvider.Error).toBe(Workspace.ProviderError)
    expect(WorkspaceProvider.ProviderNotFound).toBe(Workspace.ProviderNotFound)
    expect(EnvironmentFiles.FileType).toBe(Environment.FileType)
    expect(EnvironmentFiles.NotFound).toBe(Environment.NotFound)
    expect(EnvironmentFiles.WrongKind).toBe(Environment.WrongKind)
    expect(EnvironmentFiles.Failed).toBe(Environment.Failed)
    expect(typeof WorkspaceProvider.define).toBe("function")
    expect(typeof EnvironmentDriver.memory).toBe("function")
    expect(typeof EnvironmentDriver.lazy).toBe("function")
    expect(typeof WorkerTransport.stdio).toBe("function")
    expect(typeof WorkerTransport.encodeStdioFrame).toBe("function")
    expect(typeof WorkerTransport.createStdioFrameDecoder).toBe("function")

    const mem = EnvironmentDriver.memory()
    await Effect.runPromise(
      Effect.gen(function* () {
        const files = makeFiles(mem)
        yield* files.write("/hello.txt", bytes("effect"))
        expect(utf8.decode((yield* files.read("/hello.txt")).bytes)).toBe("effect")
      }),
    )
  })
})
