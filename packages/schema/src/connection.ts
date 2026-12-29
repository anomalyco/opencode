export * as Connection from "./connection.js"

import { Schema } from "effect"
import { Credential } from "./credential.js"
import { optional } from "./schema.js"

/**
 * Runtime problem an integration reported for a connection. `needs_auth` asks the user to sign in again:
 * at `url` when set (the credential itself stays valid), otherwise by reconnecting the integration.
 */
export interface Status extends Schema.Schema.Type<typeof Status> {}
export const Status = Schema.Struct({
  status: Schema.Literals(["needs_auth"]),
  message: Schema.String,
  url: optional(Schema.String),
}).annotate({ identifier: "Connection.Status" })

export interface CredentialInfo extends Schema.Schema.Type<typeof CredentialInfo> {}
export const CredentialInfo = Schema.Struct({
  type: Schema.Literal("credential"),
  id: Credential.ID,
  label: Schema.String,
  /** Whether the connection stores a key, an OAuth grant, or an external credential-source reference. */
  method: Schema.Literals(["key", "oauth", "external"]),
  status: optional(Status),
  experimental: optional(
    Schema.Struct({
      identity: optional(Schema.String).annotate({
        description:
          "Experimental: may change without compatibility guarantees. The identity this sign-in belongs to, shared by every provider and MCP server that uses it, so removing it signs all of them out.",
      }),
    }),
  ),
}).annotate({ identifier: "Connection.CredentialInfo" })

export interface EnvInfo extends Schema.Schema.Type<typeof EnvInfo> {}
export const EnvInfo = Schema.Struct({
  type: Schema.Literal("env"),
  name: Schema.String,
  status: optional(Status),
}).annotate({ identifier: "Connection.EnvInfo" })

export const Info = Schema.Union([CredentialInfo, EnvInfo])
  .pipe(Schema.toTaggedUnion("type"))
  .annotate({ identifier: "Connection.Info" })
export type Info = typeof Info.Type
