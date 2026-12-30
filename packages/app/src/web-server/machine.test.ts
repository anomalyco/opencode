import { expect, test } from "bun:test"
import { INITIAL_WEB_SERVER_STATE, previewUrl, transitionWebServer } from "./machine"

test("late start and process-discovery results cannot replace a newer project", () => {
  const starting = transitionWebServer(INITIAL_WEB_SERVER_STATE, {
    type: "start.requested",
    directory: "/one",
  })
  expect(starting.status).toBe("starting")
  if (starting.status !== "starting") return

  const selected = transitionWebServer(starting, { type: "directory.selected", directory: "/two" })
  expect(
    transitionWebServer(selected, {
      type: "start.succeeded",
      attempt: starting.attempt,
      process: { id: "sh_old" },
    }),
  ).toBe(selected)
  expect(
    transitionWebServer(selected, {
      type: "server.found",
      attempt: starting.attempt,
      directory: "/one",
      process: { id: "sh_old" },
      output: "",
      cursor: 0,
    }),
  ).toBe(selected)
})

test("running output captures a localhost URL and stopping invalidates pending polls", () => {
  const starting = transitionWebServer(INITIAL_WEB_SERVER_STATE, {
    type: "start.requested",
    directory: "/site",
  })
  if (starting.status !== "starting") throw new Error("expected starting")
  const running = transitionWebServer(starting, {
    type: "start.succeeded",
    attempt: starting.attempt,
    process: { id: "sh_dev", pid: 123 },
  })
  if (running.status !== "running") throw new Error("expected running")

  const logged = transitionWebServer(running, {
    type: "output.received",
    attempt: running.attempt,
    id: running.process.id,
    output: "Local: http://localhost:5173/\n",
    cursor: 32,
    running: true,
  })
  expect(logged.status).toBe("running")
  if (logged.status !== "running") return
  expect(logged.url).toBe("http://localhost:5173/")

  const stopping = transitionWebServer(logged, { type: "stop.requested" })
  expect(stopping.status).toBe("stopping")
  expect(
    transitionWebServer(stopping, {
      type: "output.received",
      attempt: logged.attempt,
      id: logged.process.id,
      output: "late output",
      cursor: 44,
      running: true,
    }),
  ).toBe(stopping)
})

test("preview URL ignores the echoed command and uses the last local URL with a port", () => {
  const output = [
    `$ bun -e "console.log('http://localhost:' + s.port + '/')"`,
    "  Local:   http://localhost:5173/",
    "  Network: http://192.168.1.2:5173/",
  ].join("\n")
  expect(previewUrl(output)).toBe("http://localhost:5173/")
  expect(previewUrl("http://localhost without a port")).toBeUndefined()
})
