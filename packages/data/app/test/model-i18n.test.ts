import { describe, expect, test } from "bun:test"
import { translate, type Key } from "../src/i18n"
import { LOCALES } from "../src/lib/language"

const modelPageKeys = [
  "nav.dataBreadcrumb",
  "nav.chooseLab",
  "nav.chooseModel",
  "compare.usagePeer",
  "compare.sameLabPair",
  "compare.mostUsedLabPair",
  "compare.labAlternative",
  "compare.adjacentLabPair",
  "model.weightsLabel",
  "model.formerly",
  "model.heroListed",
  "model.listedScope",
  "model.heroRankPrefix",
  "model.heroRankPeriod",
  "model.heroUsageWith",
  "model.heroObservedPrefix",
  "model.heroWindowLabel",
  "model.heroVolumeSuffix",
  "model.pending",
  "model.momentumAria",
  "model.compareTitle",
  "model.compareDescription",
] satisfies Key[]

describe("model page i18n", () => {
  test("every locale has non-empty copy for the model page keys and interpolates params", () => {
    for (const locale of LOCALES) {
      for (const key of modelPageKeys) {
        const text = translate(locale, key, { name: "Stealth" })
        expect(text.length, `${locale}:${key}`).toBeGreaterThan(0)
        expect(text.includes("{{"), `${locale}:${key}`).toBe(false)
      }
    }
  })

  test("chinese model page copy uses the dictionary terms", () => {
    expect(translate("zh", "model.weightsLabel")).toBe("模型权重")
    expect(translate("zh", "model.formerly", { name: "Foo" })).toBe("曾用名 Foo。")
    expect(translate("zh", "model.pending")).toBe("待定")
    expect(translate("zh", "model.compareTitle")).toBe("对比此模型")
  })
})
