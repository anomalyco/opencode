import { describe, expect, test } from "bun:test"
import { Token } from "../../src/util/token"

describe("Token.estimate", () => {
  test("returns zero for empty input", () => {
    expect(Token.estimate("")).toBe(0)
  })

  test("keeps the rounded English estimate", () => {
    const input = "The quick brown fox jumps over the lazy dog!!!"
    expect(Token.estimate(input)).toBe(Math.round(input.length / 4))
  })

  test.each([
    ["Chinese", "这是一段用于测试上下文长度估算的中文文本", 44 / 56],
    ["Japanese", "日本語のテキストを使ってトークン数を推定します", 66 / 89],
    ["Korean", "한국어 문장의 토큰 수를 정확하게 추정합니다", 56 / 96],
  ] as const)("approximates the measured %s token ratio", (_, input, ratio) => {
    expect(Math.abs(Token.estimate(input) / input.length - ratio)).toBeLessThan(0.13)
  })

  test("weights English and CJK separately in mixed text", () => {
    const english = "Please summarize the following text in English. "
    const chinese = "这是一段需要总结的中文文本"
    const estimate = Token.estimate(english + chinese)
    expect(estimate).toBeGreaterThanOrEqual(english.length / 4 + chinese.length * 0.6)
    expect(estimate).toBeLessThanOrEqual(english.length / 4 + chinese.length * 0.8)
  })
})
