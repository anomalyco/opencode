import { describe, expect, test } from "bun:test"
import { Telemetry } from "../src/telemetry"

const env = {
  OTEL_EXPORTER_OTLP_ENDPOINT: "https://env.example.com",
  OTEL_EXPORTER_OTLP_HEADERS: "authorization=Bearer env",
}

describe("Telemetry.resolve", () => {
  test("uses the environment without managed settings", () => {
    expect(Telemetry.resolve([], env)).toEqual({
      endpoint: "https://env.example.com",
      headers: "authorization=Bearer env",
      attributes: undefined,
    })
  })

  test("managed settings override the environment", () => {
    const managed = {
      otlp: {
        endpoint: "https://managed.example.com",
        headers: { authorization: "Bearer managed" },
        resource_attributes: { "service.namespace": "engineering" },
      },
    }
    expect(Telemetry.resolve([managed], env)).toEqual({
      endpoint: "https://managed.example.com",
      headers: { authorization: "Bearer managed" },
      attributes: { "service.namespace": "engineering" },
    })
  })

  test("resolves each field from the highest source that sets it", () => {
    const preferences = { otlp: { endpoint: "https://preferences.example.com" } }
    const system = { otlp: { endpoint: "https://system.example.com", headers: { authorization: "Bearer system" } } }
    expect(Telemetry.resolve([preferences, system], env)).toMatchObject({
      endpoint: "https://preferences.example.com",
      headers: { authorization: "Bearer system" },
    })
  })

  test("ignores a malformed managed value", () => {
    expect(Telemetry.resolve([{ otlp: { endpoint: 42 } }, "invalid"], env).endpoint).toBe("https://env.example.com")
  })
})

test("Telemetry.managed reads no files on platforms without a managed location", () => {
  expect(Telemetry.managed("win32")).toEqual([])
})
