/**
 * Windows: give the detached background service a console it owns.
 *
 * The service starts without a console (it is spawned `detached` so it survives the app, see
 * `@opencode/client`'s service-contender), and a console-subsystem child of a parent that owns
 * no console allocates a fresh one - which the default-terminal delegation hands to a visible
 * window. The in-service spawns (the vcs/snapshot git probes, plugin `spawnSync`, MCP's
 * `npx.cmd` shims) already pass `windowsHide`, and it cannot converge from there: the flag
 * only steers a console the spawner owns, and the spawner owns none. Attaching a windowless
 * console once at service start makes every later child inherit a console that never paints.
 * This is #52266; the pty daemon's own children are covered separately in
 * `packages/process-daemon/src/service/pipe/windows.rs`.
 *
 * `AllocConsoleWithOptions` with `ALLOC_CONSOLE_MODE_NO_WINDOW` is the first-class path on
 * Windows 11 24H2+ (build 26100). Older builds - Windows 10 included, which the closed PRs
 * for this issue never covered - fall back to `AllocConsole` plus `ShowWindow(SW_HIDE)` on
 * the console window, re-checked in a short retry loop because conhost shows the window
 * asynchronously after `AllocConsole` returns. Even then a child being created on our
 * console can set the show flag back on (measured), so the window is additionally made a
 * tool window and parked off-screen: a re-show has nowhere to appear. The console itself
 * keeps working either way; only the window is neutralised.
 *
 * The three standard handles are saved across the attach: the service may be logging to
 * inherited pipes, and console attachment can otherwise re-point them at the screen buffer.
 */
import { createRequire } from "node:module"

// Loaded lazily through require so this module survives import on runtimes without bun:ffi;
// every entry point is also gated on win32 before the first touch.
let dlopenLib: ((lib: string, symbols: object) => { symbols: Record<string, (...args: any[]) => any>; close(): void }) | undefined
function dlopen(lib: string, symbols: object) {
  dlopenLib ??= (createRequire(import.meta.url)("bun:ffi") as { dlopen: typeof dlopenLib }).dlopen
  return dlopenLib!(lib, symbols)
}

export type AttachStatus = "already-attached" | "no-window" | "hidden" | "unsupported" | "failed"

const STD_INPUT = -10
const STD_OUTPUT = -11
const STD_ERROR = -12
const ALLOC_CONSOLE_MODE_NO_WINDOW = 1
const SW_HIDE = 0

/** Process ids sharing our console; an empty list when we own none. Read from a real buffer:
 *  a zero-size query is ambiguous and `GetLastError` is unreliable across the FFI call. */
function consoleProcessList(): number[] {
  const k = kernel()
  const buffer = new Uint32Array(32)
  const count = k.symbols.GetConsoleProcessList(buffer, buffer.length)
  return Array.from(buffer.subarray(0, Math.min(count, buffer.length)))
}

interface ConsoleApi {
  symbols: {
    GetStdHandle: (n: number) => number
    SetStdHandle: (n: number, h: number) => number
    GetConsoleProcessList: (lpBuffer: Uint32Array, dwNumberOfProcessList: number) => number
  }
  close(): void
}

let api: ConsoleApi | undefined
function kernel(): ConsoleApi {
  api ??= dlopen("kernel32.dll", {
    GetStdHandle: { args: ["i32"], returns: "u64" },
    SetStdHandle: { args: ["i32", "u64"], returns: "i32" },
    GetConsoleProcessList: { args: ["ptr", "u32"], returns: "u32" },
  }) as ConsoleApi
  return api
}

/** Whether this process is attached to a console (any console, headless or painted). */
export function consoleAttached(): boolean {
  if (process.platform !== "win32") return false
  return consoleProcessList().length > 0
}

/** How many processes share our console; 0 when we own none. */
export function consoleProcessCount(): number {
  if (process.platform !== "win32") return 0
  return consoleProcessList().length
}

/** Detach from the current console. Test support for exercising both attach paths. */
export function freeConsole(): void {
  if (process.platform !== "win32") return
  const k = dlopen("kernel32.dll", { FreeConsole: { args: [], returns: "i32" } })
  try {
    k.symbols.FreeConsole()
  } finally {
    k.close()
  }
}

/**
 * Attach a console that never paints. `classic: true` skips the 24H2+ path - used by the
 * tests to exercise the Windows 10 fallback on a machine that supports both.
 */
export function attachHiddenConsole(options: { classic?: boolean } = {}): AttachStatus {
  if (process.platform !== "win32") return "unsupported"
  const k = kernel()
  if (consoleAttached()) return "already-attached"
  const saved = [
    k.symbols.GetStdHandle(STD_INPUT),
    k.symbols.GetStdHandle(STD_OUTPUT),
    k.symbols.GetStdHandle(STD_ERROR),
  ]
  const status = options.classic ? attachClassic() : attachModern() ?? attachClassic()
  // Restore whatever the service was started with, whoever the console host now is.
  k.symbols.SetStdHandle(STD_INPUT, saved[0])
  k.symbols.SetStdHandle(STD_OUTPUT, saved[1])
  k.symbols.SetStdHandle(STD_ERROR, saved[2])
  return status
}

/** Windows build number (e.g. 19045), via RtlGetVersion - GetVersionEx lies on new OSes. */
function osBuild(): number {
  try {
    const ntdll = dlopen("ntdll.dll", {
      RtlGetVersion: {
        args: ["ptr"],
        returns: "i32",
      },
    })
    try {
      // OSVERSIONINFOEXW: the build number is the fourth DWORD (after the struct size and
      // major/minor versions).
      const info = new Uint32Array(23)
      info[0] = info.byteLength
      if (!ntdll.symbols.RtlGetVersion(info)) return 0
      return info[3]
    } finally {
      ntdll.close()
    }
  } catch {
    return 0
  }
}

/** `ALLOC_CONSOLE_MODE_NO_WINDOW` is honoured from Windows 11 24H2 (build 26100) up; on
 *  older builds the export may exist but the call only ever fails, so do not knock there. */
const NO_WINDOW_MIN_BUILD = 26100

function attachModern(): AttachStatus | undefined {
  if (osBuild() < NO_WINDOW_MIN_BUILD) return undefined
  // `ALLOC_CONSOLE_OPTIONS { dwMode; bInheritHandles; dwShell; pShellDispatchCallback }`;
  // NO_WINDOW ignores the shell fields, but the struct must be the real size (24 bytes on
  // x64) and zeroed.
  const options = new ArrayBuffer(24)
  new DataView(options).setInt32(0, ALLOC_CONSOLE_MODE_NO_WINDOW, true)
  try {
    const k = dlopen("kernel32.dll", {
      AllocConsoleWithOptions: { args: ["ptr"], returns: "i32" },
    })
    try {
      return k.symbols.AllocConsoleWithOptions(options) ? "no-window" : undefined
    } finally {
      k.close()
    }
  } catch {
    return undefined
  }
}

/** Whether our console has a window a user could actually see: shown and on-screen. A
 *  headless console (the 24H2+ path), a hidden classic console, and a parked one (moved
 *  off-screen, below) are all false; an accidentally painted one is true. Children being
 *  created on our console can set the show flag back on - measured - which is exactly why
 *  on-screen position, not `IsWindowVisible` alone, is the user-facing question. */
export function consoleWindowVisible(): boolean {
  if (process.platform !== "win32") return false
  try {
    const k = dlopen("kernel32.dll", { GetConsoleWindow: { args: [], returns: "ptr" } })
    const user32 = dlopen("user32.dll", {
      IsWindowVisible: { args: ["ptr"], returns: "i32" },
      GetWindowRect: { args: ["ptr", "ptr"], returns: "i32" },
    })
    try {
      const window = k.symbols.GetConsoleWindow()
      if (!window || user32.symbols.IsWindowVisible(window) === 0) return false
      const rect = new Int32Array(4)
      if (!user32.symbols.GetWindowRect(window, rect)) return false
      const [left, top, right, bottom] = rect
      // Zero-size or parked (moved to the OFFSCREEN sentinel) counts as not user-visible.
      return right - left > 0 && bottom - top > 0 && left > OFFSCREEN / 2 && top > OFFSCREEN / 2
    } finally {
      k.close()
      user32.close()
    }
  } catch {
    return false
  }
}

// Classic-path parking: a console window a child re-shows must have nowhere to appear.
const OFFSCREEN = -32000
const SWP_NOSIZE = 0x1
const SWP_NOZORDER = 0x4
const SWP_NOACTIVATE = 0x10
const GWL_EXSTYLE = -20
const WS_EX_TOOLWINDOW = 0x80

function attachClassic(): AttachStatus {
  try {
    const k = dlopen("kernel32.dll", {
      AllocConsole: { args: [], returns: "i32" },
      GetConsoleWindow: { args: [], returns: "ptr" },
    })
    const user32 = dlopen("user32.dll", {
      ShowWindow: { args: ["ptr", "i32"], returns: "i32" },
      IsWindowVisible: { args: ["ptr"], returns: "i32" },
      SetWindowPos: { args: ["ptr", "ptr", "i32", "i32", "i32", "i32", "u32"], returns: "i32" },
      SetWindowLongPtrW: { args: ["ptr", "i32", "i64"], returns: "i64" },
      GetWindowLongPtrW: { args: ["ptr", "i32"], returns: "i64" },
    })
    try {
      if (!k.symbols.AllocConsole()) return "failed"
      const window = k.symbols.GetConsoleWindow()
      // A null window here is still a console; children inherit it either way.
      if (window) {
        // Conhost shows its window asynchronously after AllocConsole returns: a single
        // SW_HIDE can land first and the window then paints anyway (measured under load).
        // Hide, confirm, and re-hide while it is visible - a few rounds is enough for the
        // host's one show pass, after which SW_HIDE sticks.
        user32.symbols.ShowWindow(window, SW_HIDE)
        for (let round = 0; round < 8 && user32.symbols.IsWindowVisible(window) !== 0; round++) {
          Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 10)
          user32.symbols.ShowWindow(window, SW_HIDE)
        }
        // And park it anyway: a console child being created can set the show flag back on
        // (measured: IsWindowVisible flips true on a plain spawn of a shared console). At
        // an off-screen zero-size position, tool-window style, that re-show has nothing to
        // paint on the user's monitors - while the console itself keeps doing its job.
        user32.symbols.SetWindowLongPtrW(
          window,
          GWL_EXSTYLE,
          user32.symbols.GetWindowLongPtrW(window, GWL_EXSTYLE) | BigInt(WS_EX_TOOLWINDOW)
        )
        user32.symbols.SetWindowPos(window, 0n, OFFSCREEN, OFFSCREEN, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)
      }
      return "hidden"
    } finally {
      k.close()
      user32.close()
    }
  } catch {
    return "failed"
  }
}
