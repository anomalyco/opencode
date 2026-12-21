// P-TUI scenarios (docs/testing.md): one file per scenario, `parity/scenarios/<step>/<name>.sim.ts`, with
// `export default defineSim({...})`. parity/sim/run.ts runs each one through both clients against the simulated
// server.
import type { Frontend } from "@opencode/protocol/simulation"
import type { Deviation, Mask } from "../lib/app"
import type { Reply } from "./backend"

export type { Deviation, Mask, Reply }

export type Step =
  | { type: string }
  | { press: string; modifiers?: Frontend.KeyModifiers }
  | { enter: true }
  | { arrow: "up" | "down" | "left" | "right" }
  // The `ui.mouse` parameters: Rust offers no `ui.click` or `ui.focus` (T14a), so the screen is addressed by cells.
  | { mouse: Frontend.MouseParams }
  | { resize: [number, number] }
  // Waits until the screen shows the text.
  | { until: string }
  // Waits until the screen no longer shows the text.
  | { gone: string }
  // Lets the model reply waiting at `{ hold: name }` stream on (scenario.ts `Reply`).
  | { release: string }
  // Writes an empty file under the working directory, for a shell command that waits for it to end.
  | { touch: string }
  // Waits for a time, for state that has no text to wait for. The scenario says why.
  | { sleep: number }
  | {
      checkpoint: string
      // Text the screen shows once it is ready.
      until?: string
      masks?: Mask[]
      deviation?: Deviation[]
    }

// A screen is drawn only once TS's plugins are ready, but TS keeps "Finishing startup…" over the footer for three
// seconds after that. A checkpoint taken then compares a row Rust never draws (E.8/navigate). `ready` is the text
// the scenario waits for first; both clients are past startup once the notice is gone.
export function started(ready: string): Step[] {
  return [{ until: ready }, { gone: "Finishing startup" }]
}

export type SimScenario = {
  width?: number
  height?: number
  // Merged into the client's cli.json, after the runner's defaults.
  config?: Record<string, unknown>
  // Client arguments before `--server`; `$session:<n>` becomes the ID of `sessions[n]`.
  args?: string[]
  // Sessions the runner creates and prompts on the server directly (not through the recording proxy) before the
  // client starts, in order, each prompt waited on until the session is idle. Their turns take the first model
  // replies. A session with a title gets no title call.
  sessions?: { title?: string; prompts: string[] }[]
  // Rules after the allow-all rule; the last matching rule wins.
  permissions?: { action: string; resource: string; effect: "allow" | "deny" | "ask" }[]
  // The instant, in milliseconds since the epoch, at which a side's simulated clock starts (`sim/clock.ts`); its
  // server and client share that timeline. The runner's fixed default keeps a run's date from choosing what a screen
  // shows; set it only for a screen that must show a particular date.
  now?: number
  // Files under the working directory, written before the server starts.
  files?: Record<string, string>
  // The replies to the session's model calls, in order. Title requests get a fixed title.
  model: Reply[]
  steps: Step[]
  // A deviation that allows the request comparison (P-REQ) to differ.
  requests?: { deviation: string }
}

export function defineSim(scenario: SimScenario) {
  return scenario
}
