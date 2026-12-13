import { describe, expect, test } from "bun:test"
import { parseFcList, parseFontFamilyJson, parseNameList } from "./fonts"

describe("font enumeration parsers", () => {
  test("parseFcList splits comma-separated families, trims, de-dupes and sorts", () => {
    expect(
      parseFcList(["DejaVu Sans, DejaVu Sans Light", "  Liberation Mono  ", "DejaVu Sans", ""].join("\n")),
    ).toEqual(["DejaVu Sans", "DejaVu Sans Light", "Liberation Mono"])
  })

  test("parseNameList reads one family per line and handles CRLF", () => {
    expect(parseNameList("Arial\r\nConsolas\r\nArial\r\n\r\nSegoe UI")).toEqual(["Arial", "Consolas", "Segoe UI"])
  })

  test("parseFontFamilyJson returns sorted unique names", () => {
    expect(parseFontFamilyJson('["Menlo","Monaco","Menlo"]')).toEqual(["Menlo", "Monaco"])
  })

  test("parseFontFamilyJson rejects non-string entries and non-arrays", () => {
    expect(parseFontFamilyJson('["Menlo",42]')).toEqual([])
    expect(parseFontFamilyJson("{}")).toEqual([])
    expect(parseFontFamilyJson("")).toEqual([])
  })
})
