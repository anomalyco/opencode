import { expect, test } from "bun:test"
import { pairPageLink } from "@opencode/util/pairing-link"
import { renderUnicodeCompact } from "@opencode/util/qr"
import { EOL } from "os"
import { qrLines } from "../src/commands/handlers/pair"

test("pair prints an opencode.ai/pair QR code for reachable addresses, even with many container bridges", () => {
  const bridges = Array.from({ length: 84 }, (_, i) => `http://172.${17 + (i % 15)}.${i}.1:4096`)
  const lines = qrLines(
    "abc_DEF-123_4567890123",
    ["http://127.0.0.1:4096", "http://192.168.1.2:4096", ...bridges],
    "Workstation",
  )

  expect(lines).toEqual([
    "",
    renderUnicodeCompact(
      pairPageLink({ code: "abc_DEF-123_4567890123", urls: ["http://192.168.1.2:4096"], name: "Workstation" }),
      { border: 2 },
    )
      .split("\n")
      .map((line) => "  " + line)
      .join(EOL),
  ])
})

test("pair leaves the QR code out when no address fits one, and says why", () => {
  expect(qrLines("abc", ["http://127.0.0.1:4096", "http://localhost.:4096", "http://[::1]:4096"])).toEqual([])
  expect(qrLines("abc", ["http://127.0.0.1:4096", `http://${"a".repeat(400)}.example:4096`])).toEqual([
    "",
    "  The addresses are too long for a QR code; open a link instead.",
  ])
})
