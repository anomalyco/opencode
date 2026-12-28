import type { GoogleAuthOptions } from "google-auth-library"

const SCOPE = "https://www.googleapis.com/auth/cloud-platform"

/** A Google Application Default Credentials client for Vertex AI, reading `CLOUDSDK_CONFIG` like gcloud. */
export const loadClient = async (project?: string) => {
  const { GoogleAuth } = await import("google-auth-library")
  // google-auth-library 10.5.0 ignores CLOUDSDK_CONFIG during ADC file discovery.
  // Fix this in shipped AI code: a repository-level Bun dependency patch would not
  // reach npm or Bun consumers of the published @opencode/ai package.
  // Override only the well-known-file lookup: keyFilename bypasses ADC's quota-project
  // preparation. Keep explicit credentials and metadata fallback in Google's ADC chain.
  class CloudSDKAuth extends GoogleAuth {
    override async _tryGetApplicationCredentialsFromWellKnownFile(options?: GoogleAuthOptions["clientOptions"]) {
      const config = process.env.CLOUDSDK_CONFIG
      if (!config) return super._tryGetApplicationCredentialsFromWellKnownFile(options)
      // Keep local filesystem helpers lazy for explicitly authenticated Worker callers;
      // this ADC-file lookup itself requires a Node-compatible filesystem.
      const { existsSync } = await import("node:fs")
      const { homedir } = await import("node:os")
      const { join } = await import("node:path")
      const directory = config === "~" ? homedir() : config.startsWith("~/") ? join(homedir(), config.slice(2)) : config
      const file = join(directory, "application_default_credentials.json")
      if (!existsSync(file)) return null
      return this._getApplicationCredentialsFromFilePath(file, options)
    }
  }
  return new CloudSDKAuth({
    projectId: project,
    scopes: [SCOPE],
    // google-auth-library has no timeout by default, so a silent token endpoint would hang the request forever.
    // Callers retry failures without a response, so do not also retry them here. Matches `opencode-ai`.
    clientOptions: { transporterOptions: { timeout: 30_000, retryConfig: { noResponseRetries: 0 } } },
  }).getClient()
}

export * as GoogleADC from "./google-adc.js"
