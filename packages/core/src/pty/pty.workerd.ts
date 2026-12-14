import type { Proc } from "./pty.js"

export type { Disp, Exit, Opts, Proc } from "./pty.js"

// workerd cannot spawn processes; Pty.create gates on EnvironmentHost and
// fails with UnavailableError before reaching this stub.
export function spawn(): Proc {
  throw new Error("Pseudo-terminals are unavailable on the workerd runtime")
}
