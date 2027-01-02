import { describe, expect, test } from "bun:test"
import { translate, type Key } from "../src/i18n"
import { LOCALES } from "../src/lib/language"

const newModelPageKeys = [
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
  "model.pending",
  "model.momentumAria",
  "model.compareTitle",
  "model.compareDescription",
] satisfies Key[]

const modelPageKeys = [...newModelPageKeys, "model.ranked", "model.observedVolume"] satisfies Key[]

describe("model page i18n", () => {
  test("every locale has non-empty copy for the model page keys and interpolates params", () => {
    for (const locale of LOCALES) {
      for (const key of modelPageKeys) {
        const text = translate(locale, key, { name: "Stealth", rank: "07", share: "1.2%" })
        expect(text.length, `${locale}:${key}`).toBeGreaterThan(0)
        expect(text.includes("{{"), `${locale}:${key}`).toBe(false)
      }
    }
  })

  test("every new model page key is referenced by a route", async () => {
    const sources = await Promise.all(
      ["../src/routes/[lab]/[model].tsx", "../src/routes/[lab]/index.tsx"].map((path) =>
        Bun.file(new URL(path, import.meta.url)).text(),
      ),
    )
    const referenced = new Set(
      sources.flatMap((source) => Array.from(source.matchAll(/i18n\.t\("([^"]+)"/g), (match) => match[1])),
    )
    for (const key of newModelPageKeys) expect(referenced.has(key), key).toBe(true)
  })

  test("japanese listed copy does not reuse the date label", () => {
    expect(translate("ja", "model.listed")).toBe("掲載日")
    expect(translate("ja", "model.heroListed")).toBe("共有モデルカタログに掲載されています。")
  })

  test("chinese model page copy uses complete localized phrases", () => {
    expect(translate("zh", "model.weightsLabel")).toBe("模型权重")
    expect(translate("zh", "model.formerly", { name: "Foo" })).toBe("曾用名 Foo。")
    expect(translate("zh", "model.heroListed")).toBe("已列入共享模型目录。")
    expect(translate("zh", "model.pending")).toBe("待定")
    expect(translate("zh", "model.compareTitle")).toBe("对比此模型")
    expect(translate("zh", "model.compareDescription")).toBe("可与此模型对比的其他模型。")

    expect(translate("zht", "model.weightsLabel")).toBe("模型權重")
    expect(translate("zht", "model.formerly", { name: "Foo" })).toBe("曾用名 Foo。")
    expect(translate("zht", "model.heroListed")).toBe("已列入共享模型目錄。")
    expect(translate("zht", "model.pending")).toBe("待定")
    expect(translate("zht", "model.compareTitle")).toBe("比較此模型")
    expect(translate("zht", "model.compareDescription")).toBe("可與此模型比較的其他模型。")
  })
})
