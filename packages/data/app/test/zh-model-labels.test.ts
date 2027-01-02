import { describe, expect, test } from "bun:test"
import { translate } from "../src/i18n"

describe("Chinese model labels", () => {
  test("simplified Chinese model efficiency labels are localized", () => {
    expect(translate("zh", "model.totalSpendLabel")).toBe("总花费")
    expect(translate("zh", "model.costInput")).toBe("输入价格")
    expect(translate("zh", "model.costOutput")).toBe("输出价格")
    expect(translate("zh", "model.averageCostSession")).toBe("平均成本 / 会话")
    expect(translate("zh", "model.averageTokensSession")).toBe("平均 Token / 会话")
    expect(translate("zh", "model.totalSpend")).toBe("总花费")
  })

  test("traditional Chinese model efficiency labels are localized", () => {
    expect(translate("zht", "model.totalSpendLabel")).toBe("總花費")
    expect(translate("zht", "model.costInput")).toBe("輸入價格")
    expect(translate("zht", "model.costOutput")).toBe("輸出價格")
    expect(translate("zht", "model.averageCostSession")).toBe("平均成本 / 工作階段")
    expect(translate("zht", "model.averageTokensSession")).toBe("平均 Token / 工作階段")
    expect(translate("zht", "model.totalSpend")).toBe("總花費")
  })

  test.each(["en", "zh", "zht"] as const)("%s provides the model momentum labels", (locale) => {
    expect(translate(locale, "share.title.retention").trim()).not.toBe("")
    expect(translate(locale, "table.rank").trim()).not.toBe("")
  })
})
