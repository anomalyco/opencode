import type { CliRenderer } from "@opentui/core"
import type { Route } from "./route"

export type ProgramResumeInput = Readonly<{
  /** The terminal's OSC7577_TOKEN, taken out of the environment before anything started a child process. */
  token: string
  /** The command this build installs as, such as `opencode`, looked up on PATH when the terminal resumes it. */
  command: string
  /** `--standalone`: the session lives on a private server, so resuming has to start one again. */
  standalone: boolean
}>

// OpenTUI reads OSC7577_TOKEN when it constructs a renderer, but the CLI keeps the token out of process.env so that
// nothing OpenCode starts inherits it. This puts it back only while createCliRenderer runs synchronously, which covers
// the constructor: it runs before the first await.
export function withProgramResumeToken<T>(token: string | undefined, create: () => T): T {
  if (token === undefined) return create()
  process.env.OSC7577_TOKEN = token
  try {
    return create()
  } finally {
    delete process.env.OSC7577_TOKEN
  }
}

// Tells the terminal which command brings this TUI back after the terminal restarts (OSC 7577). OpenTUI keeps the
// report and sends it again at setup and after a suspend. Quitting clears it separately, and a terminal ending OpenCode
// (SIGHUP, SIGTERM) keeps it, because that is when it is needed.
export function createProgramResume(input: {
  command: string
  standalone: boolean
  cwd: string
  renderer: Pick<CliRenderer, "setProgramResume">
  onError: (error: unknown) => void
}) {
  // The command the terminal has. It is only set once OpenTUI queued the report, so a route shown again retries one
  // that did not reach the output.
  let reported: string | undefined
  return (route: Route) => {
    const argv = resumeCommand(input.command, input.standalone, route)
    if (argv === undefined || argv.join("\0") === reported) return
    // OpenTUI clears the record and throws for a command the protocol forbids, such as a cwd with a newline.
    try {
      reported = input.renderer.setProgramResume({ argv, cwd: input.cwd }) ? argv.join("\0") : undefined
    } catch (error) {
      reported = undefined
      input.onError(error)
    }
  }
}

/**
 * The command that reopens `route`, or undefined to keep the last report: a plugin's route is usually opened from a
 * session and goes back to it, and `--continue` opens on a placeholder session until it finds the latest one. Home
 * reports the bare command, so the TUI comes back even with no session open. Nothing else the user started with is
 * repeated: `--prompt` would be sent again, and `--auto` grants permissions the user gives each time.
 */
export function resumeCommand(command: string, standalone: boolean, route: Route) {
  if (route.type === "plugin" || (route.type === "session" && route.sessionID === "dummy")) return
  return [
    command,
    ...(route.type === "session" ? ["--session", route.sessionID] : []),
    ...(standalone ? ["--standalone"] : []),
  ]
}
