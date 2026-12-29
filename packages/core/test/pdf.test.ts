import { describe, expect, test } from "bun:test"
import path from "node:path"
import { Pdf } from "@opencode/core/pdf"

// Generated with pypdf: `-owner` files have only an owner password (permissions-only), `-user` files need "secret" to
// open. RC4-40 is revision 2, RC4-128 revision 3, AES-128 revision 4 and AES-256 revisions 5 and 6.
const fixture = (name: string) => Bun.file(path.join(import.meta.dir, "fixtures/pdf", `${name}.pdf`)).bytes()

describe("Pdf.needsPassword", () => {
  test.each(["plain", "owner-rc40", "owner-rc4", "owner-aes128", "owner-aes256-r5", "owner-aes256"])(
    "opens %s without a password",
    async (name) => {
      expect(Pdf.needsPassword(await fixture(name))).toBe(false)
    },
  )

  test.each(["user-rc40", "user-rc4", "user-aes128", "user-aes256-r5", "user-aes256"])(
    "needs a password for %s",
    async (name) => {
      expect(Pdf.needsPassword(await fixture(name))).toBe(true)
    },
  )

  test("reads the password hashes from literal strings", async () => {
    // Rewrite the hex /O and /U strings as literal strings with escapes, as other writers store them.
    const literal = (bytes: Uint8Array) =>
      Buffer.from(
        "(" +
          Array.from(bytes, (byte) =>
            byte === 0x28 || byte === 0x29 || byte === 0x5c
              ? "\\" + String.fromCharCode(byte)
              : byte >= 0x20 && byte < 0x7f
                ? String.fromCharCode(byte)
                : "\\" + byte.toString(8).padStart(3, "0"),
          ).join("") +
          ")",
        "latin1",
      )
    const rewrite = async (name: string) =>
      Buffer.from(
        Buffer.from(await fixture(name))
          .toString("latin1")
          .replace(
            /\/([OU]) <([0-9a-f]+)>/g,
            (_, key, hex) => `/${key} ${literal(Buffer.from(hex, "hex")).toString("latin1")}`,
          ),
        "latin1",
      )
    expect(Pdf.needsPassword(await rewrite("owner-rc4"))).toBe(false)
    expect(Pdf.needsPassword(await rewrite("user-rc4"))).toBe(true)
  })

  test("needs a password for public-key encryption", async () => {
    const pdf = Buffer.from(await fixture("owner-rc4"))
      .toString("latin1")
      .replace("/Standard", "/Adobe.PubSec")
    expect(Pdf.needsPassword(Buffer.from(pdf, "latin1"))).toBe(true)
  })

  test("leaves a PDF whose encryption dictionary it cannot find to the provider", () => {
    const pdf = "%PDF-1.4\n1 0 obj<</Type/Catalog>>endobj\ntrailer<</Root 1 0 R/Encrypt 3 0 R>>\n%%EOF\n"
    expect(Pdf.needsPassword(Buffer.from(pdf))).toBe(false)
  })

  test("ignores non-array /ID entries after the trailer", async () => {
    const pdf = Buffer.concat([
      await fixture("owner-aes128"),
      Buffer.from("\n99 0 obj\n<< /Type /StructElem /S /P /ID (elem-1) >>\nendobj\n"),
    ])
    expect(Pdf.needsPassword(pdf)).toBe(false)
  })

  test("ignores deeply nested PDF objects without overflowing the stack", () => {
    const deep = "[".repeat(100_000) + "]".repeat(100_000)
    const pdf = `%PDF-1.4
1 0 obj
<< /Encrypt ${deep} >>
endobj
`
    expect(Pdf.needsPassword(Buffer.from(pdf))).toBe(false)
  })
})
