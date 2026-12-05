import { logo } from "../logo"

const reset = "\x1b[0m"
const bold = "\x1b[1m"
const dim = "\x1b[90m"

function wordmark(width?: number) {
  const columns = Math.max(...logo.art.map((line) => line.length)) + 2
  if (width !== undefined && width < columns) return [`  ${bold}mira${reset}`]
  return logo.art.map((line) => `  ${dim}${line}${reset}`)
}

export type SessionEpilogue = { readonly title: string; readonly sessionID?: string }

// Printed after the TUI closes.
export function epilogue(input: {
  readonly session?: SessionEpilogue
  readonly updatedVersion?: string
  readonly width?: number
}) {
  if (!input.session && !input.updatedVersion) return
  const row = (label: string, value: string) => `  ${dim}${label.padEnd(10, " ")}${reset}${bold}${value}${reset}`
  return [
    ...wordmark(input.width),
    "",
    ...(input.updatedVersion
      ? [`  ${dim}Run ${reset}${bold}opencode${reset}${dim} to use ${reset}${bold}${input.updatedVersion}${reset}`, ""]
      : []),
    ...(input.session
      ? [row("Session", input.session.title), row("Continue", `opencode -s ${input.session.sessionID}`), ""]
      : []),
  ].join("\n")
}
