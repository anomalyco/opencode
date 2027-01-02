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

  test("maps shell filenames to the registered bash parser", () => {
    const languages = ["script.sh", "script.bash", "script.zsh", "script.ksh"].map(filetype)
    expect(languages).toEqual(["bash", "bash", "bash", "bash"])
    expect(parsers.parsers.some((parser) => languages.every((language) => language === parser.filetype))).toBe(true)
  })

  test("maps bare filenames and uppercase extensions to registered parsers", () => {
    const languages = ["Makefile", "src/makefile", "analysis.R", "analysis.r"].map(filetype)
    expect(languages).toEqual(["makefile", "makefile", "r", "r"])
    expect(filetype("COMPONENT.TSX")).toBe("typescript")
    expect(
      languages.every((language) =>
        parsers.parsers.some((parser) => parser.filetype === language || parser.aliases?.includes(language)),
      ),
    ).toBe(true)
  })

  test("ignores object prototype keys in filenames", () => {
    expect(filetype("constructor")).toBeUndefined()
    expect(filetype("__proto__")).toBeUndefined()
    expect(filetype("src/toString")).toBeUndefined()
  })

  test("uses none for missing filenames", () => {
    expect(filetype()).toBe("none")
    expect(filetype("")).toBe("none")
  })
})
