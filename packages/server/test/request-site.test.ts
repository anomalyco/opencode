import fs from "node:fs/promises"
import path from "node:path"
import { expect, test } from "bun:test"
import { Effect } from "effect"
import { HttpServerRequest } from "effect/http"
import { RequestSite } from "../src/request-site"
import { tmpdirScoped } from "../../core/test/fixture/tmpdir"
import { it } from "../../core/test/lib/effect"
import { startServer } from "./fixture/server"

it.live("rejects API navigations and calls from other sites while other clients pass", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.promise(() => fs.writeFile(path.join(tmp.path, "page.html"), "<p>hi</p>"))
    const server = yield* startServer(path.join(tmp.path, "config"))
    const read = new URL("/api/fs/read/page.html", server.base)
    read.searchParams.set("location[directory]", tmp.path)
    const status = (url: URL | string, headers: Record<string, string>, method = "GET") =>
      Effect.promise(async () => {
        const response = await fetch(new URL(url, server.base), {
          method,
          headers: { ...server.headers, ...headers },
        })
        return response.status
      })
    const navigate = (site: string) => ({
      "sec-fetch-site": site,
      "sec-fetch-mode": "navigate",
      "sec-fetch-dest": "document",
    })

    // Native clients, same-origin pages and typed-in URLs.
    expect(yield* status(read, {})).toBe(200)
    expect(yield* status(read, navigate("same-origin"))).toBe(200)
    expect(yield* status(read, navigate("none"))).toBe(200)
    expect(yield* status(read, { "sec-fetch-site": "same-origin", "sec-fetch-mode": "cors" })).toBe(200)

    // Another site opening an API URL as a page.
    expect(yield* status(read, navigate("cross-site"))).toBe(403)
    expect(yield* status(read, navigate("same-site"))).toBe(403)
    expect(yield* status("/api/path", navigate("cross-site"))).toBe(403)
    expect(yield* status("/api/path", navigate("cross-site"), "POST")).toBe(403)

    // Calls from other sites need an allowed origin; media elements send none.
    const cors = (origin: string) => ({ "sec-fetch-site": "cross-site", "sec-fetch-mode": "cors", origin })
    expect(yield* status(read, cors("https://app.opencode.ai"))).toBe(200)
    expect(yield* status(read, cors("oc://renderer"))).toBe(200)
    expect(yield* status(read, cors("http://localhost:3000"))).toBe(200)
    expect(yield* status(read, cors("https://example.com"))).toBe(403)
    expect(yield* status("/api/path", cors("null"), "POST")).toBe(403)
    expect(
      yield* status(
        "/api/path",
        { "sec-fetch-site": "cross-site", "sec-fetch-mode": "no-cors", origin: "https://example.com" },
        "POST",
      ),
    ).toBe(403)
    expect(
      yield* status(read, { "sec-fetch-site": "cross-site", "sec-fetch-mode": "no-cors", "sec-fetch-dest": "video" }),
    ).toBe(200)

    // Pairing links are opened from elsewhere on purpose.
    const pairRedirect = yield* Effect.promise(() =>
      fetch(new URL("/auth/connect/expired", server.base), {
        headers: { ...server.headers, ...navigate("cross-site"), accept: "text/html" },
        redirect: "manual",
      }),
    )
    expect(pairRedirect.status).toBe(302)
    expect(pairRedirect.headers.get("location")).toBe("/#pair=expired")
    expect(yield* status("/auth/connect/expired", { ...navigate("cross-site"), accept: "application/json" })).toBe(401)

    // Artifact views allow sandboxed links, iframes and subresources without an explicit location, and reject
    // cross-site requests that pick a location or come from a disallowed origin.
    const blocked = "Cross-site requests to the API are not allowed"
    const artifact = new URL("/api/experimental/artifacts/art_missing/view/about.html", server.base)
    const artifactWithLocation = new URL("/api/experimental/artifacts/art_missing/view/", server.base)
    artifactWithLocation.searchParams.set("location[directory]", tmp.path)
    const artifactResponse = (url: URL, headers: Record<string, string>) =>
      Effect.promise(() =>
        fetch(url, { headers: { ...server.headers, ...headers } }).then(async (response) => ({
          status: response.status,
          body: (await response.json()) as { message?: string },
        })),
      )
    const iframeNav = { "sec-fetch-site": "cross-site", "sec-fetch-mode": "navigate", "sec-fetch-dest": "iframe" }
    const noCors = { "sec-fetch-site": "cross-site", "sec-fetch-mode": "no-cors", "sec-fetch-dest": "image" }

    expect(yield* artifactResponse(artifactWithLocation, navigate("cross-site"))).toMatchObject({
      status: 403,
      body: { message: blocked },
    })
    expect(yield* artifactResponse(artifactWithLocation, navigate("same-site"))).toMatchObject({
      status: 403,
      body: { message: blocked },
    })
    expect(yield* artifactResponse(artifactWithLocation, cors("null"))).toMatchObject({
      status: 403,
      body: { message: blocked },
    })
    expect(yield* artifactResponse(artifactWithLocation, noCors)).toMatchObject({
      status: 403,
      body: { message: blocked },
    })
    expect(yield* artifactResponse(artifact, cors("https://example.com"))).toMatchObject({
      status: 403,
      body: { message: blocked },
    })
    expect((yield* artifactResponse(artifact, navigate("cross-site"))).body.message).not.toBe(blocked)
    expect((yield* artifactResponse(artifact, iframeNav)).body.message).not.toBe(blocked)
    expect((yield* artifactResponse(artifact, cors("null"))).body.message).not.toBe(blocked)
    expect((yield* artifactResponse(artifact, noCors)).body.message).not.toBe(blocked)
    expect((yield* artifactResponse(artifactWithLocation, cors("https://app.opencode.ai"))).body.message).not.toBe(
      blocked,
    )
    expect((yield* artifactResponse(artifactWithLocation, navigate("same-origin"))).body.message).not.toBe(blocked)
    expect((yield* artifactResponse(artifactWithLocation, navigate("none"))).body.message).not.toBe(blocked)
  }),
)

test("RequestSite rejects duplicate slashes, case/percent-encoding variants, and traversal around artifact views without throwing", () => {
  const crossSiteNav = {
    "sec-fetch-site": "cross-site",
    "sec-fetch-mode": "navigate",
    "sec-fetch-dest": "document",
  }
  const opaqueCors = {
    "sec-fetch-site": "cross-site",
    "sec-fetch-mode": "cors",
    origin: "null",
  }
  const check = (url: string, headers: Record<string, string> = crossSiteNav, method = "GET") =>
    RequestSite.rejected({ method, url, headers } as unknown as HttpServerRequest.HttpServerRequest)

  expect(check("//api/experimental/device/file/read")).toBe(true)
  expect(check("///api//path")).toBe(true)
  expect(check("/API/path")).toBe(true)
  expect(check("/%61pi/path")).toBe(true)
  expect(check("/api;foo=1")).toBe(true)
  expect(check("/api/fs/read/../../../api/experimental/artifacts/art_1/view/")).toBe(true)
  expect(check("//a:b/api/info")).toBe(false)
  expect(check("/api/experimental/artifacts/art_1/view/")).toBe(false)
  expect(check("/api/experimental/artifacts/art_1/view/about.html?tab=2")).toBe(false)
  expect(check("/api/experimental/artifacts/art_1/view/about.html", crossSiteNav, "HEAD")).toBe(false)
  expect(check("/api/experimental/artifacts/art_1/view/", crossSiteNav, "POST")).toBe(true)
  expect(check("/api/experimental/artifacts/art_1/view/", { ...crossSiteNav, origin: "https://example.com" })).toBe(
    true,
  )
  expect(check("/api/experimental/artifacts/art_1/view/?location[directory]=/tmp/x")).toBe(true)
  expect(check("/api/experimental/artifacts/art_1/view/?location%5bdirectory%5d=/tmp/x")).toBe(true)
  expect(check("/api/experimental/artifacts/art_1/view/?location.directory=/tmp/x")).toBe(true)
  expect(check("/api/experimental/artifacts/art_1/view/?location=%7B%7D")).toBe(true)
  expect(check("/api/experimental/artifacts/art_1/view/", { ...crossSiteNav, "x-opencode-directory": "/tmp/x" })).toBe(
    true,
  )
  expect(check("/api/experimental/artifacts/art_1/view/%2e%2e/%2e%2e/api/path")).toBe(true)
  expect(check("/api/experimental/artifacts/art_1/view/", opaqueCors)).toBe(false)
  expect(check("/api/experimental/artifacts/art_1/view/assets/app.js", opaqueCors)).toBe(false)
  expect(check("/api/experimental/artifacts/art_1/view/assets/app.js?location[directory]=/tmp/x", opaqueCors)).toBe(true)
  expect(check("/api/experimental/artifacts/art_1/view/../../../../api/path", opaqueCors)).toBe(true)
  expect(check("/api/fs/read/../../../api/experimental/artifacts/art_1/view/", opaqueCors)).toBe(true)
  expect(check("/api/experimental/artifacts/art_1/view/", { ...opaqueCors, origin: "https://example.com" })).toBe(true)
})
