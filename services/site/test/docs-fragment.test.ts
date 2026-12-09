import { expect, test } from "bun:test"
import { fragmentId } from "../src/component/site/contents-spy"

test("docs fragments resolve encoded heading ids and tolerate incomplete escapes", () => {
  expect(fragmentId("#r%C3%A9sum%C3%A9")).toBe("résumé")
  expect(fragmentId("#C%2B%2B")).toBe("C++")
  expect(fragmentId("#100%25")).toBe("100%")
  expect(fragmentId("#100%")).toBe("100%")
  expect(fragmentId("#%E0%A4")).toBe("%E0%A4")
})
