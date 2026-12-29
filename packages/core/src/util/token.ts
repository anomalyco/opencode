export * as Token from "./token.js"

const CHARS_PER_TOKEN = 4
const CJK_TOKENS_PER_CHAR = 0.7
const CJK = /[\p{Script=Han}\p{Script=Hangul}\p{Script=Hiragana}\p{Script=Katakana}]/gu

export const estimate = (input: string) => {
  let remaining = input.length
  let cjk = 0
  for (const match of input.matchAll(CJK)) {
    remaining -= match[0].length
    cjk++
  }
  return Math.round(remaining / CHARS_PER_TOKEN + cjk * CJK_TOKENS_PER_CHAR)
}
