import { describe, expect, test } from "bun:test"
import { Effect } from "effect"
import { createServer } from "node:http"
import type { AddressInfo } from "node:net"
import { OauthLoopback } from "../src/oauth/loopback"
import { OauthCallbackPage } from "../src/oauth/page"

describe("OauthCallbackPage", () => {
  test("renders a neutral page when sign-in is cancelled", () => {
    const html = OauthCallbackPage.cancelled({ provider: "Poe" })

    expect(html).toContain("Sign-in cancelled")
    expect(html).toContain("You didn't connect OpenCode to Poe.")
    expect(html).toContain('data-status="cancelled"')
    expect(html).not.toContain("Authorization failed")
    expect(html).not.toContain("<script>")
  })

  test("escapes bootstrap options embedded in the inline script", () => {
    const html = OauthCallbackPage.bootstrap({
      provider: `xAI</script><script>alert("provider")</script>`,
      tokenPath: `/token</script><script>alert("path")</script>`,
    })

    expect(html.match(/<\/script>/g)).toHaveLength(1)
    expect(html).toContain(`xAI\\u003c/script>\\u003cscript>alert(\\\"provider\\\")\\u003c/script>`)
    expect(html).toContain(`/token\\u003c/script>\\u003cscript>alert(\\\"path\\\")\\u003c/script>`)
  })
})

describe("OauthLoopback.answer", () => {
  test("renders the cancelled page only when asked", async () => {
    const server = createServer((request, response) => {
      const cancelled = request.url === "/cancelled"
      Effect.runFork(OauthLoopback.answer(response, "Poe", "access_denied", cancelled))
    })
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve))
    const origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`
    const [cancelled, failed] = await Promise.all(
      ["/cancelled", "/failed"].map((path) => fetch(origin + path, { headers: { Connection: "close" } })),
    )
    server.close()

    expect(cancelled.status).toBe(400)
    expect(await cancelled.text()).toContain("Sign-in cancelled")
    expect(failed.status).toBe(400)
    expect(await failed.text()).toContain("Authorization failed")
  })
})
