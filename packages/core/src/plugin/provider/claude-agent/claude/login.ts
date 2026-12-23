// Preserve the usual double quotes, but use literal strings for paths with shell metacharacters.
export function loginCommand(configDir?: string, powershell = process.platform === "win32") {
  if (!configDir) return "claude auth login"
  const dir = /^[\w .:/-]+$/.test(powershell ? configDir.replaceAll("\\", "/") : configDir)
    ? `"${configDir}"`
    : powershell
      ? `'${configDir.replace(/['‘’‚‛]/g, "$&$&")}'`
      : `'${configDir.replaceAll("'", "'\\''")}'`
  return powershell
    ? `$env:CLAUDE_CONFIG_DIR = ${dir}; claude auth login`
    : `CLAUDE_CONFIG_DIR=${dir} claude auth login`
}
