import { describe, expect, test } from "bun:test"
import { ShellSelect } from "@opencode/core/shell/select"

const pathext = ".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC"

describe("ShellSelect.windowsEnv", () => {
  test("restores PATHEXT and COMSPEC when the server was started without them", () => {
    expect(ShellSelect.windowsEnv({ SystemRoot: "D:\\Windows" })).toEqual({
      SystemRoot: "D:\\Windows",
      PATHEXT: pathext,
      COMSPEC: "D:\\Windows\\System32\\cmd.exe",
    })
  })

  test("replaces a PATHEXT that only holds the .CPL PowerShell adds, keeping the existing key", () => {
    expect(ShellSelect.windowsEnv({ PathExt: ".CPL", ComSpec: "C:\\cmd.exe" })).toEqual({
      PathExt: pathext,
      ComSpec: "C:\\cmd.exe",
    })
  })

  test("leaves a working environment unchanged", () => {
    const env = { PATHEXT: ".EXE;.PY", ComSpec: "C:\\Windows\\system32\\cmd.exe" }
    expect(ShellSelect.windowsEnv(env)).toEqual(env)
  })
})
