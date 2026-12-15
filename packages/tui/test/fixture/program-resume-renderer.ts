// Creates a real renderer on this process's stdout, without the resume token in the environment, and gives it the
// token the way the TUI does. Then it reports a command and quits the way exit() does: clear, then destroy.
// program-resume.test.ts reads the OSC 7577 reports from stdout.
import { createCliRenderer } from "@opentui/core"
import { destroyRenderer } from "../../src/util/renderer"

const renderer = await createCliRenderer({ exitOnCtrlC: false, useMouse: false, openConsoleOnError: false })
renderer.setProgramResumeToken(process.argv[2])
renderer.setProgramResume({ argv: ["opencode", "--session", "ses_resume"], cwd: process.cwd() })
renderer.clearProgramResume()
destroyRenderer(renderer)
await renderer.closed.catch(() => {})
