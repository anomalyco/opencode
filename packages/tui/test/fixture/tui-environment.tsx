/** @jsxImportSource @opentui/solid */
import {
  TuiAppProvider,
  TuiPathsProvider,
  TuiStartupProvider,
  TuiTerminalEnvironmentProvider,
  type TuiPaths,
} from "../../src/context/runtime"
import { mkdtempSync } from "node:fs"
import os from "node:os"
import path from "node:path"
import type { ParentProps } from "solid-js"
import { LogProvider, type LogSink } from "../../src/context/log"
import { ClipboardProvider, type ClipboardService } from "../../src/context/clipboard"

const workerRoot = mkdtempSync(path.join(os.tmpdir(), "opencode-tui-worker-"))
const defaultHome = path.join(workerRoot, "home")
const defaultState = path.join(workerRoot, "state")

const clipboard: ClipboardService = {
  async read() {
    return undefined
  },
  async write() {},
}

export function TestTuiContexts(
  props: ParentProps<{
    cwd?: string
    directory?: string
    paths?: Partial<TuiPaths>
    log?: LogSink
    clipboard?: ClipboardService
    localServer?: boolean
  }>,
) {
  return (
    <LogProvider log={props.log ?? (() => {})}>
      <TuiPathsProvider
        value={{
          cwd: props.cwd ?? props.directory ?? "/tmp/opencode/packages/tui",
          home: defaultHome,
          state: defaultState,
          worktree: "/tmp/opencode",
          ...props.paths,
        }}
      >
        <TuiAppProvider value={{ name: "test", version: "test", channel: "test" }}>
          <TuiTerminalEnvironmentProvider value={{ platform: "linux", localServer: props.localServer }}>
            <TuiStartupProvider value={{ skipInitialLoading: false }}>
              <ClipboardProvider value={props.clipboard ?? clipboard}>{props.children}</ClipboardProvider>
            </TuiStartupProvider>
          </TuiTerminalEnvironmentProvider>
        </TuiAppProvider>
      </TuiPathsProvider>
    </LogProvider>
  )
}
