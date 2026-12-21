import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { Artifact } from "../src/artifact.js"
import { Automation } from "../src/automation.js"
import { EnvSecret } from "../src/env-secret.js"
import { Event } from "../src/event.js"
import { Form } from "../src/form.js"
import { Permission } from "../src/permission.js"
import { Pty } from "../src/pty.js"
import { SessionID } from "../src/session-id.js"
import { SessionMessage } from "../src/session-message.js"
import { Shell } from "../src/shell.js"
import { PermissionV1 } from "../src/v1/permission.js"
import { SessionV1 } from "../src/v1/session.js"

const cases = [
  { name: "SessionID", schema: SessionID, prefix: "ses_", create: () => SessionID.create() },
  { name: "Shell.ID", schema: Shell.ID, prefix: "sh_", create: () => Shell.ID.create() },
  { name: "Pty.ID", schema: Pty.ID, prefix: "pty_", create: () => Pty.ID.create() },
  { name: "Session.Message.ID", schema: SessionMessage.ID, prefix: "msg_", create: () => SessionMessage.ID.create() },
  { name: "Event.ID", schema: Event.ID, prefix: "evt_", create: () => Event.ID.create() },
  { name: "Permission.ID", schema: Permission.ID, prefix: "per_", create: () => Permission.ID.create() },
  { name: "Form.ID", schema: Form.ID, prefix: "frm_", create: () => Form.ID.create() },
  { name: "EnvSecret.ID", schema: EnvSecret.ID, prefix: "sec_", create: () => EnvSecret.ID.create() },
  { name: "Automation.ID", schema: Automation.ID, prefix: "aut_", create: () => Automation.ID.create() },
  { name: "Artifact.ID", schema: Artifact.ID, prefix: "art_", create: () => Artifact.ID.create() },
  { name: "SessionV1.MessageID", schema: SessionV1.MessageID, prefix: "msg_", create: () => SessionV1.MessageID.ascending() },
  { name: "SessionV1.PartID", schema: SessionV1.PartID, prefix: "prt_", create: () => SessionV1.PartID.ascending() },
  { name: "PermissionV1.ID", schema: PermissionV1.ID, prefix: "per_", create: () => PermissionV1.ID.ascending() },
]

describe.each(cases)("generated ID patterns ($name)", ({ schema, prefix, create }) => {
  const isID = Schema.is(schema)

  test("accepts generated and short fixture IDs", () => {
    expect(isID(create())).toBe(true)
    expect(isID(`${prefix}test`)).toBe(true)
    expect(isID(`${prefix}01Test-Upper_Case`)).toBe(true)
  })

  test("rejects values a prefix-only check would let through", () => {
    const bare = prefix.slice(0, -1)
    for (const invalid of [
      bare,
      prefix,
      bare + "abc",
      `${prefix}a.b`,
      `${prefix}a/b`,
      `${prefix}a:b`,
      `${prefix}a b`,
      `${prefix}a\n${prefix}a`,
      `${prefix}a\tb`,
      `${prefix}a%b`,
    ]) {
      expect(isID(invalid)).toBe(false)
      expect(() => Schema.decodeUnknownSync(schema)(invalid)).toThrow()
    }
  })
})
