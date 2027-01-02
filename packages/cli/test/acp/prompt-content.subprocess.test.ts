import type { PromptResponse } from "@agentclientprotocol/sdk"
import { describe, expect, test } from "bun:test"
import path from "node:path"
import { pathToFileURL } from "node:url"
import { createAcpFixture, expectOk, initialize, newSession } from "./subprocess"

const tinyPng = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII="

describe("acp prompt content subprocess", () => {
  test("accepts embedded text resource, inline and remote image, and file resource link prompt content", async () => {
    await using fixture = await createAcpFixture()
    await Bun.write(path.join(fixture.home, "README.md"), "# ACP content smoke\n")
    const acp = fixture.spawn()
    await initialize(acp)
    const session = await newSession(acp, fixture.home)

    expectOk(
      await acp.request<PromptResponse>("session/prompt", {
        sessionId: session.sessionId,
        prompt: [
          { type: "text", text: "Use this embedded resource." },
          {
            type: "resource",
            resource: { uri: "file:///context.txt", mimeType: "text/plain", text: "embedded context" },
          },
        ],
      }),
    )

    expectOk(
      await acp.request<PromptResponse>("session/prompt", {
        sessionId: session.sessionId,
        prompt: [
          { type: "text", text: "Use this image." },
          {
            type: "image",
            mimeType: "image/png",
            data: tinyPng,
          },
        ],
      }),
    )

    const remote = expectOk(
      await acp.request<PromptResponse>("session/prompt", {
        sessionId: session.sessionId,
        prompt: [
          { type: "text", text: "Use this remote image." },
          { type: "image", mimeType: "image/png", data: "", uri: "https://example.com/remote.png" },
        ],
      }),
    )

    const linked = expectOk(
      await acp.request<PromptResponse>("session/prompt", {
        sessionId: session.sessionId,
        prompt: [
          { type: "text", text: "Use this linked file." },
          {
            type: "resource_link",
            uri: pathToFileURL(path.join(fixture.home, "README.md")).href,
            name: "README.md",
            mimeType: "text/markdown",
          },
        ],
      }),
    )

    const missing = expectOk(
      await acp.request<PromptResponse>("session/prompt", {
        sessionId: session.sessionId,
        prompt: [
          { type: "text", text: "Use this missing file." },
          {
            type: "resource_link",
            uri: pathToFileURL(path.join(fixture.home, "missing.md")).href,
            name: "missing.md",
          },
        ],
      }),
    )

    expect(remote.stopReason).toBe("end_turn")
    expect(linked.stopReason).toBe("end_turn")
    expect(missing.stopReason).toBe("end_turn")
    expect(fixture.llm.requests.length).toBeGreaterThanOrEqual(5)
  }, 60_000)

  test("accepts a text prompt exceeding Effect's 10 MiB SSE default (#72179)", async () => {
    await using fixture = await createAcpFixture()
    const configPath = path.join(fixture.root, "config", "opencode.json")
    const config = await Bun.file(configPath).json()
    config.providers.test.models["test-model"].limit.context = 20_000_000
    await Bun.write(configPath, JSON.stringify(config))
    const acp = fixture.spawn()
    await initialize(acp)
    const session = await newSession(acp, fixture.home)

    const large = expectOk(
      await acp.request<PromptResponse>("session/prompt", {
        sessionId: session.sessionId,
        prompt: [{ type: "text", text: "x".repeat(11 * 1024 * 1024) }],
      }),
    )

    expect(large.stopReason).toBe("end_turn")
  }, 60_000)
})
