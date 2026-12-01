import { expect, story } from "../../stories/playwright/story"

// These scenarios flatten scripts, which the New timeline does only without `full_codemode` (`flag=off`).
story.describe("New timeline flattened Code Mode", () => {
  story("flattens built-in scripts with no Execute header or inline Output row", async ({ mount }) => {
    const root = await mount("codemode-flattened-scenarios--scenarios", {
      args: {},
    })

    // Switch to Everything preset via URL
    await root
      .page()
      .goto(
        `${new URL(root.page().url()).origin}/?id=codemode-flattened-scenarios--scenarios&scenario=builtins&preset=everything&flag=off`,
      )
    await root.page().waitForSelector('[data-component="session-timeline"]')

    const timeline = root.page().locator('[data-component="session-timeline"]')
    await expect(timeline.locator('[data-component="tool-loaded-item"]')).toHaveAttribute(
      "aria-label",
      "Loaded opencode tools",
    )
    await expect(timeline).toContainText("Read")
    await expect(timeline).toContainText("config.ts")
    await expect(timeline).toContainText("Fetch")
    await expect(timeline).toContainText("Shell")
    await expect(timeline).not.toContainText("Execute")
    await expect(timeline).not.toContainText("Output")
  })

  story("renders MCP namespace chips grouped in Compact and separate in Everything", async ({ mount }) => {
    const root = await mount("codemode-flattened-scenarios--scenarios")
    const origin = new URL(root.page().url()).origin

    await root
      .page()
      .goto(`${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=mcp-tools&preset=compact&flag=off`)
    await root.page().waitForSelector('[data-component="session-timeline"]')

    const timeline = root.page().locator('[data-component="session-timeline"]')
    const chips = timeline.locator('[data-slot="codemode-namespace-chip"]')
    await expect(chips).toHaveText(["figma", "anomaly_slack", "browser", "agent-canvas", "artifacts"])

    // Expand group to reveal individual MCP tool calls
    await timeline
      .locator(
        '[data-component="collapsed-tool-group"] > [data-component="collapsible"] > [data-slot="collapsible-trigger"]',
      )
      .click()
    await expect(timeline).toContainText("get_frame")
    await expect(timeline).toContainText("add_images")

    // Switch to Everything -> separate rows, no collapsed tool group
    await root
      .page()
      .goto(`${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=mcp-tools&preset=everything&flag=off`)
    await root.page().waitForSelector('[data-component="session-timeline"]')
    await expect(timeline.locator('[data-component="collapsed-tool-group"]')).toHaveCount(0)
    await expect(timeline).toContainText("Called")
    await expect(timeline).toContainText("figma.get_frame")
    await expect(timeline).toContainText('(fileKey: "abc", nodeId: "12:34")')
    await expect(timeline).toContainText("figma.get_styles")

    // Nested/overflowing MCP args expand into the V2 structured parameter card on click
    await expect(timeline.locator('[data-component="codemode-params-card"]')).toHaveCount(0)
    await timeline.locator('[data-slot="basic-tool-tool-info-main"]', { hasText: "agent-canvas.add_images" }).click()
    const card = timeline.locator('[data-component="codemode-params-card"]')
    await expect(card).toHaveCount(1)
    await expect(card).toContainText("fileId")
    await expect(card).toContainText("timeline-before.png")
  })

  story("shows the complete count when a script trace is capped", async ({ mount }) => {
    const root = await mount("codemode-flattened-scenarios--scenarios")
    const page = root.page()
    const origin = new URL(page.url()).origin

    await page.goto(`${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=capped-trace&preset=everything`)
    const timeline = page.locator('[data-component="session-timeline"]')
    const script = timeline.locator('[data-component="script-tool-row"]')
    await expect(script).toContainText("260 calls")
    await expect(timeline.locator('[data-slot="codemode-repeat-badge"]')).toHaveCount(0)

    await page.goto(`${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=capped-trace&preset=compact`)
    await expect(timeline).toContainText("260 calls")
    await expect(timeline.locator('[data-slot="codemode-repeat-badge"]')).toHaveCount(0)
  })

  story(
    "collapses polling loops with ×N badges and keeps pure JS & fan-out loops as Script rows",
    async ({ mount }) => {
      const root = await mount("codemode-flattened-scenarios--scenarios")
      const origin = new URL(root.page().url()).origin

      await root
        .page()
        .goto(`${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=polling-loop&preset=everything&flag=off`)
      await root.page().waitForSelector('[data-component="session-timeline"]')
      const timeline = root.page().locator('[data-component="session-timeline"]')
      await expect(timeline.locator('[data-slot="codemode-repeat-badge"]')).toHaveText(["×100", "×5"])

      await root
        .page()
        .goto(
          `${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=fanout-and-pure-js&preset=everything&flag=off`,
        )
      await root.page().waitForSelector('[data-component="session-timeline"]')
      await expect(timeline).toContainText("Script")
      await expect(timeline).toContainText("Explore Agent")
      await expect(timeline).toContainText("Locate timeline row consumers")
      await expect(timeline).toContainText("Model")
      await expect(timeline).toContainText("Classify diff risk")
      await expect(timeline).toContainText("18 reads, 18 model calls")
    },
  )

  story(
    "with full_codemode, draws each script as one flat Execute block, Output after its changes",
    async ({ mount }) => {
      const root = await mount("codemode-flattened-scenarios--scenarios")
      const origin = new URL(root.page().url()).origin

      await root
        .page()
        .goto(`${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=builtins&preset=everything&flag=on`)
      await root.page().waitForSelector('[data-component="session-timeline"]')

      const timeline = root.page().locator('[data-component="session-timeline"]')

      const block = (id: string) =>
        timeline.locator(`[data-component="tool-part-wrapper"][data-timeline-part-id="${id}"]`)

      const steps = '[data-component="execute-tool-calls"][data-execute-layout="flat"]'

      await expect(block("exec_builtins_1").locator(steps)).toHaveCount(1)
      await expect(block("exec_builtins_2").locator(steps)).toHaveCount(1)
      await expect(block("exec_builtins_2")).toContainText("Execute")
      await expect(block("exec_builtins_2")).toContainText("bun test src/client/config.test.ts")
      await expect(block("exec_builtins_2")).not.toContainText("Output")

      const changes = timeline.locator("[data-script-changes]")
      await expect(changes).toHaveCount(1)
      await expect(changes.locator(":scope > :last-child")).toHaveAttribute("data-script-output", "")
      await expect(changes.locator(":scope > [data-script-output]")).toContainText("Output")

      const script = await block("exec_builtins_2").boundingBox()
      const cards = await changes.boundingBox()
      expect(script && cards && script.y + script.height <= cards.y).toBe(true)
    },
  )
})
