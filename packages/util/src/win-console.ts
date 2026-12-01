/**
 * Windows hidden-console bootstrap.
 *
 * Why this exists: `windowsHide` (CREATE_NO_WINDOW) only hides the *direct*
 * child. When that child is a shell (powershell/cmd) and the shell spawns a
 * console-subsystem grandchild (python.exe, git.exe, node.exe, ...), the
 * grandchild inherits *no console* and Windows pops a brand-new **visible**
 * console window for it — one flash per spawned exe. No plugin or config can
 * change this; the flag does not propagate through the shell.
 *
 * Fix: own a console. If the process already has one (user terminal or
 * inherited), descendants attach to it — no new window either. If it has
 * none, allocate one and hide it immediately. Either way, after this runs,
 * console-subsystem descendants inherit *a* console and never flash.
 *
 * Safety: a console we did not create is NEVER hidden (that would steal the
 * user's terminal). Only a freshly allocated console gets SW_HIDE.
 */

let state: { ready: boolean } | undefined

/** Whether spawned descendants can inherit a console (visible or hidden). */
export function hiddenConsoleReady(): boolean {
  return state?.ready === true
}

/**
 * Ensure this process owns a console; hide it only when we allocated it.
 * Returns true when descendants can inherit a console without flashing.
 * No-op (false) on non-Windows and when bun:ffi is unavailable.
 */
export async function ensureHiddenConsole(): Promise<boolean> {
  if (process.platform !== "win32") return false
  if (state) return state.ready
  state = { ready: false }
  try {
    const ffi = (await import("bun:ffi")) as typeof import("bun:ffi")
    // GetConsoleWindow/AllocConsole live in kernel32; ShowWindow lives in user32.
    // (A single dlopen validates every symbol up front, so they must be split.)
    const kernel = ffi.dlopen("kernel32.dll", {
      GetConsoleWindow: { args: [], returns: "ptr" },
      AllocConsole: { args: [], returns: "bool" },
    })
    try {
      const existing = kernel.symbols.GetConsoleWindow() as unknown as number | null
      if (existing) {
        // Already have a console (user terminal or inherited): descendants
        // attach to it, so no new window flashes. Do NOT hide it.
        state.ready = true
      } else if ((kernel.symbols.AllocConsole() as unknown as boolean) === true) {
        const created = kernel.symbols.GetConsoleWindow() as unknown as number | null
        if (created) {
          const user32 = ffi.dlopen("user32.dll", {
            ShowWindow: { args: ["ptr", "i32"], returns: "bool" },
          })
          try {
            const SW_HIDE = 0
            user32.symbols.ShowWindow(created as never, SW_HIDE)
            state.ready = true
          } finally {
            user32.close()
          }
        }
      }
    } finally {
      kernel.close()
    }
  } catch {
    // bun:ffi unavailable (plain node) or kernel call failed: callers fall
    // back to windowsHide (CREATE_NO_WINDOW) as before.
  }
  return state.ready
}
