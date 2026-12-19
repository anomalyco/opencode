import { describe, expect, test } from "bun:test"
import { fragmentId } from "../src/component/site/fragment"

describe("fragmentId", () => {
  test("decodes a fragment's percent-encoding", () => {
    expect(fragmentId("#config%20file")).toBe("config file")
    expect(fragmentId("#%E6%A6%82%E8%A6%81")).toBe("概要")
    expect(fragmentId("plain")).toBe("plain")
    expect(fragmentId("")).toBe("")
  })

  test("names the raw text of a fragment that isn't valid percent-encoding", () => {
    expect(fragmentId("#100%")).toBe("100%")
    expect(fragmentId("#%E0%A4%A")).toBe("%E0%A4%A")
  })
})
