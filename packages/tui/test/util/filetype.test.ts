import { describe, expect, test } from "bun:test"
import parsers from "../../src/parsers-config"
import { filetype } from "../../src/util/filetype"

describe("util.filetype", () => {
  test("maps filenames to presentation languages", () => {
    expect(filetype("component.tsx")).toBe("typescript")
    expect(filetype("script.js")).toBe("typescript")
    expect(filetype("main.py")).toBe("python")
    expect(filetype("README.unknown")).toBeUndefined()
  })

  test("ignores extension case", () => {
    expect(filetype("component.TSX")).toBe("typescript")
    expect(filetype("main.PY")).toBe("python")
    expect(filetype("README.MD")).toBe("markdown")
  })

  test("maps filenames without an extension", () => {
    expect(filetype("Makefile")).toBe("makefile")
    expect(filetype("src/Makefile")).toBe("makefile")
    expect(filetype("Dockerfile")).toBe("dockerfile")
    expect(filetype(".gitcommit")).toBe("git-commit")
    expect(["go", "LICENSE", "constructor"].map(filetype)).toEqual([undefined, undefined, undefined])
  })

  test("maps shell filenames to the registered bash parser", () => {
    const languages = ["script.sh", "script.bash", "script.zsh", "script.ksh"].map(filetype)
    expect(languages).toEqual(["bash", "bash", "bash", "bash"])
    expect(parsers.parsers.some((parser) => languages.every((language) => language === parser.filetype))).toBe(true)
  })

  test("uses none for missing filenames", () => {
    expect(filetype()).toBe("none")
    expect(filetype("")).toBe("none")
  })
})
