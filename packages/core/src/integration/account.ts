import { Integration } from "@opencode/schema/integration"
import { Option, Schema } from "effect"
import { ConsoleAccess } from "../console-access.js"
import type { Credential } from "../credential.js"

const decodeConsole = Schema.decodeUnknownOption(
  Schema.Struct({ accountID: Schema.String, orgID: Schema.optional(Schema.String) }),
)
const decodeGoogle = Schema.decodeUnknownOption(Schema.Struct({ sub: Schema.String }))
const decodeCodex = Schema.decodeUnknownOption(Schema.Struct({ accountID: Schema.String, subject: Schema.String }))

/**
 * Names the remote account a built-in sign-in belongs to, so signing in to it again renews the saved credential.
 * Undefined when the credential does not say, which must never match: a wrong match deletes another account.
 * "Sign in with ChatGPT" is left out because its credentials do not record which workspace they belong to.
 */
export function accountKey(integrationID: Integration.ID, credential: Credential.OAuth) {
  const parts = accountParts(integrationID, credential)
  return parts && JSON.stringify([credential.methodID, ...parts])
}

function accountParts(integrationID: Integration.ID, credential: Credential.OAuth) {
  if (integrationID === "opencode") {
    const metadata = Option.getOrUndefined(decodeConsole(credential.metadata))
    // One user can keep a sign-in for each organization.
    return metadata && [ConsoleAccess.server(credential), metadata.accountID, metadata.orgID ?? null]
  }
  if (integrationID === "google-ai-plan") {
    const metadata = Option.getOrUndefined(decodeGoogle(credential.metadata))
    return metadata && [metadata.sub]
  }
  if (integrationID === "openai") {
    const metadata = Option.getOrUndefined(decodeCodex(credential.metadata))
    // `accountID` is the ChatGPT workspace, which several users can share.
    return metadata && [metadata.accountID, metadata.subject]
  }
  return undefined
}
