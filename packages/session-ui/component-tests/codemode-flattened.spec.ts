import { expect, story } from "../../stories/playwright/story"

story.describe("New timeline flattened Code Mode", () => {
  story(
    "with flattenCodeMode and full_codemode, flattens built-in scripts with file diff cards and no Execute header or Output row",
    async ({ mount }) => {
      const root = await mount("codemode-flattened-scenarios--scenarios", {
        args: {},
      })

      // Switch to Everything preset with full_codemode=on and flattenCodeMode=on
      await root
        .page()
        .goto(
          `${new URL(root.page().url()).origin}/?id=codemode-flattened-scenarios--scenarios&scenario=builtins&preset=everything&flag=on&flatten=on`,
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
      // Script file diff cards remain visible with full_codemode on, with no inline Output row.
      await expect(timeline.locator("[data-script-changes]")).toHaveCount(1)
      await expect(timeline.locator("[data-script-output]")).toHaveCount(0)
      await expect(timeline).not.toContainText("Execute")
      await expect(timeline).not.toContainText("Output")
    },
  )

  story("shows hover-only </> button on flattened rows that opens ExecuteDetails modal", async ({ mount }) => {
    const root = await mount("codemode-flattened-scenarios--scenarios")
    const origin = new URL(root.page().url()).origin

    await root
      .page()
      .goto(
        `${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=builtins&preset=everything&flag=on&flatten=on`,
      )
    await root.page().waitForSelector('[data-component="session-timeline"]')

    const timeline = root.page().locator('[data-component="session-timeline"]')

    const shellRow = timeline.locator(
      '[data-component="tool-part-wrapper"][data-timeline-part-id="exec_builtins_2:call:2"]',
    )

    const actionSlot = shellRow.locator('[data-slot="basic-tool-action"]')
    const viewCodeButton = actionSlot.getByRole("button", { name: "View code" })

    // Invisible at rest
    await expect(actionSlot).toHaveCSS("opacity", "0")

    // Fades in on row hover and opens ExecuteDetails with the parent script's code and output
    await shellRow.hover()
    await expect(actionSlot).toHaveCSS("opacity", "1")
    await viewCodeButton.click()

    const dialog = root.page().locator('[data-component="execute-details"]')
    await expect(dialog).toBeVisible()
    await expect(dialog).toContainText("bun test src/client/config.test.ts")
    await expect(dialog).toContainText("3 pass, 0 fail")

    // With flattenCodeMode off and full_codemode off, flattened rows do not render the hover </> button.
    await root
      .page()
      .goto(
        `${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=builtins&preset=everything&flag=off&flatten=off`,
      )
    await root.page().waitForSelector('[data-component="session-timeline"]')
    await expect(
      timeline.locator('[data-component="tool-part-wrapper"][data-timeline-part-id="exec_builtins_2:call:2"]'),
    ).toHaveCount(1)
    await expect(timeline.locator('[data-slot="basic-tool-action"]')).toHaveCount(0)
  })

  story("renders MCP namespace chips grouped in Compact and separate in Everything", async ({ mount }) => {
    const root = await mount("codemode-flattened-scenarios--scenarios")
    const origin = new URL(root.page().url()).origin

    await root
      .page()
      .goto(
        `${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=mcp-tools&preset=compact&flag=on&flatten=on`,
      )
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
      .goto(
        `${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=mcp-tools&preset=everything&flag=on&flatten=on`,
      )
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
        .goto(
          `${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=polling-loop&preset=everything&flag=on&flatten=on`,
        )
      await root.page().waitForSelector('[data-component="session-timeline"]')
      const timeline = root.page().locator('[data-component="session-timeline"]')
      await expect(timeline.locator('[data-slot="codemode-repeat-badge"]')).toHaveText(["×100", "×5"])

      await root
        .page()
        .goto(
          `${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=fanout-and-pure-js&preset=everything&flag=on&flatten=on`,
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
    "with full_codemode and flattenCodeMode off, draws each script as one flat Execute block, Output after its changes",
    async ({ mount }) => {
      const root = await mount("codemode-flattened-scenarios--scenarios")
      const origin = new URL(root.page().url()).origin

      await root
        .page()
        .goto(
          `${origin}/?id=codemode-flattened-scenarios--scenarios&scenario=builtins&preset=everything&flag=on&flatten=off`,
        )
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
