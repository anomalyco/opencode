export * as Credential from "./credential.js"

import { Schema } from "effect"
import { optional } from "./schema.js"
import { ephemeral, inventory } from "./event.js"
import { IntegrationID, IntegrationMethodID } from "./integration-id.js"
import { ProjectID } from "./project-id.js"
import { ascending } from "./identifier.js"
import { NonNegativeInt, statics } from "./schema.js"

export const ID = Schema.String.pipe(
  Schema.brand("Credential.ID"),
  Schema.annotate({ identifier: "Credential.ID" }),
  statics((schema) => ({ create: () => schema.make("cred_" + ascending()) })),
)
export type ID = typeof ID.Type

// A login was added, renamed or removed. Every change is to exactly one credential.
const Updated = ephemeral({
  type: "credential.updated",
  schema: { integrationID: IntegrationID, credentialID: ID },
})
const Switched = ephemeral({
  type: "credential.switched",
  schema: { integrationID: IntegrationID, credentialID: Schema.NullOr(ID) },
})
export const Event = {
  Updated,
  Switched,
  Definitions: inventory(Updated, Switched),
}

export interface OAuth extends Schema.Schema.Type<typeof OAuth> {}
export const OAuth = Schema.Struct({
  type: Schema.Literal("oauth"),
  methodID: IntegrationMethodID,
  refresh: Schema.String,
  access: Schema.String,
  expires: NonNegativeInt,
  metadata: optional(Schema.Record(Schema.String, Schema.Unknown)),
}).annotate({ identifier: "Credential.OAuth" })

export interface Key extends Schema.Schema.Type<typeof Key> {}
export const Key = Schema.Struct({
  type: Schema.Literal("key"),
  key: Schema.String,
  metadata: optional(Schema.Record(Schema.String, Schema.Unknown)),
}).annotate({ identifier: "Credential.Key" })

/** References a credential source whose secrets and renewal are managed outside the credential store. */
export interface External extends Schema.Schema.Type<typeof External> {}
export const External = Schema.Struct({
  type: Schema.Literal("external"),
  methodID: IntegrationMethodID,
  metadata: optional(Schema.Record(Schema.String, Schema.Unknown)),
}).annotate({ identifier: "Credential.External" })

export const SecretName = Schema.String.check(
  Schema.isMinLength(1),
  Schema.isMaxLength(128),
  Schema.isPattern(/^[A-Z_][A-Z0-9_]*$/),
).pipe(
  Schema.brand("Credential.SecretName"),
  Schema.annotate({
    identifier: "Credential.SecretName",
    description: "POSIX-style uppercase secret name (for example, SSH_PASSWORD).",
  }),
)
export type SecretName = typeof SecretName.Type

export const SecretScope = Schema.Literals(["global", "project"]).annotate({
  identifier: "Credential.SecretScope",
})
export type SecretScope = typeof SecretScope.Type

export interface SecretValue extends Schema.Schema.Type<typeof SecretValue> {}
export const SecretValue = Schema.Struct({
  type: Schema.Literal("secret"),
  value: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(65536), Schema.isPattern(/^[^\0]+$/)),
}).annotate({ identifier: "Credential.SecretValue" })

/** Stored credential values also include write-only automation secrets. */
export const StoredValue = Schema.Union([OAuth, Key, External, SecretValue])
  .pipe(Schema.toTaggedUnion("type"))
  .annotate({ identifier: "Credential.StoredValue" })
export type StoredValue = Schema.Schema.Type<typeof StoredValue>

export const Value = Schema.Union([OAuth, Key, External])
  .pipe(Schema.toTaggedUnion("type"))
  .annotate({ identifier: "Credential.Value" })
export type Value = Schema.Schema.Type<typeof Value>

/** Write-only metadata returned by the secret API. The value is never included. */
export interface SecretSummary extends Schema.Schema.Type<typeof SecretSummary> {}
export const SecretSummary = Schema.Struct({
  id: ID,
  name: SecretName,
  scope: SecretScope,
  projectID: optional(ProjectID),
  timeCreated: NonNegativeInt,
  timeUpdated: NonNegativeInt,
}).annotate({ identifier: "Credential.SecretSummary" })

export interface SecretSetInput extends Schema.Schema.Type<typeof SecretSetInput> {}
export const SecretSetInput = Schema.Struct({
  name: SecretName,
  value: SecretValue.fields.value,
  scope: SecretScope,
  projectID: optional(ProjectID),
}).annotate({ identifier: "Credential.SecretSetInput" })

export interface SecretRemoveInput extends Schema.Schema.Type<typeof SecretRemoveInput> {}
export const SecretRemoveInput = Schema.Struct({
  name: SecretName,
  scope: SecretScope,
  projectID: optional(ProjectID),
}).annotate({ identifier: "Credential.SecretRemoveInput" })

export interface Entry extends Schema.Schema.Type<typeof Entry> {}
export const Entry = Schema.Struct({
  id: ID,
  integrationID: IntegrationID,
  label: Schema.String,
  active: Schema.Boolean,
  value: Value,
}).annotate({ identifier: "Credential.Entry" })

export interface CreateInput extends Schema.Schema.Type<typeof CreateInput> {}
export const CreateInput = Schema.Struct({
  id: optional(ID),
  integrationID: IntegrationID,
  label: optional(Schema.String),
  value: Value,
  activate: optional(Schema.Boolean),
}).annotate({ identifier: "Credential.CreateInput" })
