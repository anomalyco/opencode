/** OpenCode Console's public origin; core overrides it per credential when one names another. */
export const CONSOLE_URL = "https://opencode.ai/console"

/**
 * A workspace's Go page in Console. Desktop checkout adds where to return (`window`) and which rollout arm opened it;
 * Console records `from=desktop` on the checkout it starts.
 */
export function goURL(input: {
  readonly workspaceID: string
  readonly consoleURL?: string
  readonly windowID?: string
  readonly arm?: "on" | "off"
}) {
  const url = new URL(`${input.consoleURL ?? CONSOLE_URL}/${encodeURIComponent(input.workspaceID)}/go`)

  if (!input.windowID) return url.href

  url.searchParams.set("from", "desktop")
  url.searchParams.set("window", input.windowID)

  if (input.arm) url.searchParams.set("arm", input.arm)

  return url.href
}
