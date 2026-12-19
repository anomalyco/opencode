import { RendererControlState, type CliRenderer } from "@opentui/core"

type TitleRenderer = Pick<CliRenderer, "isDestroyed" | "controlState" | "setTerminalTitle">

// OpenTUI rejects terminal control from suspend() until resume() completes, e.g. while $EDITOR runs.
export function setTerminalTitle(renderer: TitleRenderer, title: string) {
  if (renderer.isDestroyed || renderer.controlState === RendererControlState.EXPLICIT_SUSPENDED) return
  renderer.setTerminalTitle(title.replace(/[\u0000-\u001f\u007f-\u009f]+/g, " "))
}

export function destroyRenderer(renderer: TitleRenderer & Pick<CliRenderer, "destroy">) {
  if (renderer.isDestroyed) return
  setTerminalTitle(renderer, "")
  renderer.destroy()
}


type ResizeRenderer = Pick<CliRenderer, "isDestroyed" | "controlState" | "terminalWidth" | "terminalHeight" | "resize">
type TerminalOutput = Pick<NodeJS.WriteStream, "getWindowSize"> & {
  isTTY?: boolean
  _refreshSize?: () => void
}

export function watchTerminalSize(renderer: ResizeRenderer, output: TerminalOutput) {
  if (!output.isTTY) return () => {}
  // A process can inherit a TTY without a controlling terminal, so SIGWINCH may never arrive.
  const timer = setInterval(() => {
    if (renderer.isDestroyed || renderer.controlState === RendererControlState.EXPLICIT_SUSPENDED) return
    // Bun's getWindowSize() returns cached dimensions until the stream refreshes.
    output._refreshSize?.()
    const [width, height] = output.getWindowSize()
    if (width <= 0 || height <= 0 || (width === renderer.terminalWidth && height === renderer.terminalHeight)) return
    renderer.resize(width, height)
  }, 1000)
  timer.unref()
  return () => clearInterval(timer)
}
