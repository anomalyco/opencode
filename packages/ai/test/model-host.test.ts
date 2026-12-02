import { describe, expect, test } from "bun:test"
import { ModelHost } from "../src/model-host.js"
import { DeepSeek } from "../src/providers.js"
import { Auth } from "../src/route.js"

describe("ModelHost", () => {
  const model = DeepSeek.configure({ apiKey: "fixture" }).model("deepseek-chat")

  test("reads the route id, metadata key and endpoint", () => {
    expect(ModelHost.diagnosticID(model)).toBe("deepseek-chat")
    expect(ModelHost.metadataKey(model)).toBe("deepseek")
    expect(ModelHost.metadataKey(model, "fallback")).toBe("deepseek")
    expect(ModelHost.baseURL(model)).toBe("https://api.deepseek.com/v1")
    expect(ModelHost.endpoint(model)).toMatchObject({ path: "/chat/completions" })
  })

  test("withBaseURL and withAuth return a changed copy", () => {
    const moved = ModelHost.withBaseURL(model, "https://gateway.test/v1")
    expect(ModelHost.baseURL(moved)).toBe("https://gateway.test/v1")
    expect(ModelHost.diagnosticID(moved)).toBe("deepseek-chat")
    expect(ModelHost.baseURL(model)).toBe("https://api.deepseek.com/v1")
    expect(ModelHost.withAuth(model, Auth.none).route.auth).toBe(Auth.none)
  })
})
