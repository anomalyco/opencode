import { expect, test } from "bun:test"
import { selectScript } from "../src/web-server"

test("web server script selection prefers dev, then start, then serve", () => {
  expect(selectScript({ dev: "vite", start: "next start", serve: "serve dist" })).toBe("dev")
  expect(selectScript({ start: "next start", serve: "serve dist" })).toBe("start")
  expect(selectScript({ serve: "serve dist" })).toBe("serve")
  expect(selectScript({ build: "vite build" })).toBeUndefined()
  expect(selectScript(undefined)).toBeUndefined()
})
