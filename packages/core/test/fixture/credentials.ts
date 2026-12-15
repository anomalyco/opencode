/** Provider credentials and settings in the developer's environment that tests must not see. */
export function leaksCredentials(name: string) {
  if (process.env.RECORD === "true" && name === "OPENAI_API_KEY") return false
  if (
    /^(?:AWS|AZURE|GOOGLE|GCP|GCLOUD|VERTEX|OPENAI|ANTHROPIC|GEMINI|XAI|CLOUDFLARE|CF_AIG|SNOWFLAKE|AICORE|GITLAB|NPM_CONFIG)_/i.test(
      name,
    )
  )
    return true
  return /(?:^|_)(?:API_KEY|AUTHORIZATION|TOKEN|SECRET|PASSWORD|CREDENTIALS?)$/i.test(name)
}
