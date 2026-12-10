// Creates a real renderer on this process's stdout the way the TUI does, with the resume token taken out of the
// environment, reports a command, then quits the way exit() does: clear, then destroy. program-resume.test.ts reads
// the OSC 7577 reports from stdout.
import { createCliRenderer } from "@opentui/core"
import { withProgramResumeToken } from "../../src/context/program-resume"
import { destroyRenderer } from "../../src/util/renderer"

const renderer = await withProgramResumeToken(process.argv[2], () =>
  createCliRenderer({ exitOnCtrlC: false, useMouse: false, openConsoleOnError: false }),
)
renderer.setProgramResume({ argv: ["opencode", "--session", "ses_resume"], cwd: process.cwd() })
renderer.clearProgramResume()
destroyRenderer(renderer)
await renderer.closed.catch(() => {})
