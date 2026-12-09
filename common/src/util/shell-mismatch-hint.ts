/**
 * A one-line hint for a failed terminal command whose output shows a shell
 * dialect mismatch: cmd.exe or PowerShell commands sent to bash on Windows, or
 * bash syntax sent to a PowerShell 5.1 host (the sponsored Windows floor).
 *
 * The system prompt already names the shell, yet traces keep showing `dir` or
 * `&&` retried several times. A hint next to the error is where the model looks.
 *
 * Conservative: only on a non-zero exit and only for exact signatures, so a
 * genuinely missing program (`pnpm: command not found`) never gets a hint. A
 * Unix tool Git Bash never ships (`lsof`) is a mismatch, not a missing install.
 */

/** cmd.exe commands and their bash replacements. */
const CMD_TO_POSIX: Record<string, string> = {
  dir: 'ls',
  del: 'rm',
  copy: 'cp',
  move: 'mv',
  findstr: 'grep',
  type: 'cat',
  where: 'command -v',
}

/** Unix tools Git Bash lacks, and the Windows way (`//F`: Git Bash rewrites `/F` to a path). */
const UNIX_TO_WINDOWS: Record<string, string> = {
  lsof: 'netstat -ano | grep :PORT (the last column is the PID)',
  fuser: 'netstat -ano | grep :PORT (the last column is the PID)',
  pkill: 'taskkill //F //IM name.exe, or taskkill //F //PID n',
  killall: 'taskkill //F //IM name.exe',
  python3: 'py -3, or python',
}

/** POSIX tools PowerShell 5.1 lacks (it aliases ls, cat, rm, cp, mv). */
const POSIX_TO_POWERSHELL: Record<string, string> = {
  grep: 'Select-String',
  touch: 'New-Item -ItemType File',
  which: 'Get-Command',
  head: 'Select-Object -First N',
  tail: 'Get-Content -Tail N',
  export: "$env:NAME = 'value'",
  sed: "(Get-Content f) -replace 'a','b'",
  wc: 'Measure-Object',
}

// Git Bash: `bash: dir: command not found` or `/usr/bin/bash: line 1: dir: ...`.
const BASH_NOT_FOUND =
  /(?:^|\n)(?:\S*\/)?bash(?:: line \d+)?: ([A-Za-z][\w-]*): command not found/g

// An unquoted Windows drive path; bash strips each `\`, so `C:\Users\me`
// reaches the program as `C:Usersme`.
const DRIVE_PATH = /(?:^|[\s=])([A-Za-z]:\\[^\s'"`;|&<>()]+)/g

const PS_TERM_NOT_RECOGNIZED =
  /The term '([^'\r\n]+)' is not recognized as (?:the|a) name of a cmdlet/g

const PS_AND_OR = /The token '(&&|\|\|)' is not a valid statement separator/

const PS = 'Hint: this terminal is Windows PowerShell 5.1;'

// `$env:NAME` is PowerShell only: bash expands `$env` to nothing and leaves
// `:NAME`, so the command fails somewhere unrelated.
const POWERSHELL_ENV = /\$env:[A-Za-z_]/

// A heredoc that never ends: bash ran the partial script, so the error blames
// the script. Either the closing line is indented or has trailing spaces (it
// must be exactly the delimiter), or the command was cut off.
const UNTERMINATED_HEREDOC =
  /here-document at line \d+ delimited by end-of-file \(wanted [`'"]([^`'"]+)[`'"]\)/

function bashHeredoc(command: string, output: string): string | undefined {
  const delimiter = UNTERMINATED_HEREDOC.exec(output)?.[1]
  if (!delimiter)
    return undefined
  if (command.split('\n').some((line) => line !== delimiter && line.trim() === delimiter))
    return `Hint: the heredoc's closing ${delimiter} line has spaces around it, so bash never saw it and ran the rest as script. Put ${delimiter} alone at the start of its line.`
  return `Hint: the heredoc never reached its closing ${delimiter} line, so bash ran a cut-off script (the command was probably truncated). Write the script to a file, then run that file.`
}

// The Microsoft Store's `python`/`python3` placeholder: it prints this and
// exits 9009, which bash reports as 49 (the low byte). About 9% of Windows
// users hit it on a given day (Axiom `desktop.terminal_command_timing`, 2026-12).
const PYTHON_STORE_STUB = /Python was not found; run without arguments to install from the Microsoft Store/
const RUNS_PYTHON = /(?:^|[\s;&|(])python3?(?:\.exe)?(?=\s|$)/m

function bashOnWindows(command: string, output: string, exitCode: number): string | undefined {
  if (PYTHON_STORE_STUB.test(output) || ((exitCode === 49 || exitCode === 9009) && RUNS_PYTHON.test(command)))
    return 'Hint: python here is the Microsoft Store placeholder, not an installed Python. Try py -3; if that is missing too, Python is not installed: use node or bun, or ask the user before installing it.'
  // Single quotes keep it from bash: `powershell -Command '$env:PATH'` is fine.
  if (POWERSHELL_ENV.test(command.replace(/'[^']*'/g, '')))
    return 'Hint: this terminal is bash, not PowerShell, so $env:NAME expands to :NAME. Use $NAME, or put the PowerShell in a .ps1 file and run it.'
  for (const [, name] of output.matchAll(BASH_NOT_FOUND)) {
    const replacement = CMD_TO_POSIX[name!.toLowerCase()]
    if (replacement)
      return `Hint: this terminal is bash on Windows, not cmd.exe; use ${replacement} instead of ${name}, and forward slashes in paths.`
    if (/^(?:Get|Set|New|Remove)-[A-Za-z]+$/.test(name!))
      return 'Hint: this terminal is bash on Windows, not PowerShell; use POSIX commands (ls, cat, rm -rf, mkdir -p) instead of cmdlets.'
    const windows = UNIX_TO_WINDOWS[name!]
    if (windows) return `Hint: Git Bash on Windows has no ${name}; use ${windows}.`
  }
  for (const [, path] of command.matchAll(DRIVE_PATH)) {
    const eaten = path!.replace(/\\(.)/g, '$1')
    // Only a path that visibly lost its backslashes in the output.
    if (eaten !== path && eaten.length >= 5 && output.includes(eaten))
      return 'Hint: this terminal is bash on Windows, where \\ is an escape character; write paths with forward slashes (C:/Users/me).'
  }
  return undefined
}

function powershellHost(command: string, output: string): string | undefined {
  const andOr = output.match(PS_AND_OR)?.[1]
  if (andOr)
    return `${PS} it has no ${andOr}; chain commands with ; and check $LASTEXITCODE.`
  if (command.includes('/dev/null') && /dev[\\/]null/i.test(output))
    return `${PS} discard output with > $null or 2> $null, not /dev/null.`
  // `rm -rf x`, `ls -la`: the aliases are cmdlets that take no POSIX flags.
  if (
    /\b(?:ls|rm|cp|mv|cat)\s+-[a-z]/.test(command) &&
    /A parameter cannot be found that matches parameter name '[a-z]{1,3}'/.test(
      output,
    )
  )
    return `${PS} ls, rm, cp take no POSIX flags; use e.g. Remove-Item -Recurse -Force, Get-ChildItem -Force.`
  for (const [, term] of output.matchAll(PS_TERM_NOT_RECOGNIZED)) {
    if (/^[A-Za-z_]\w*=/.test(term!))
      return `${PS} set variables with $env:NAME = 'value'; then run the command.`
    const replacement = POSIX_TO_POWERSHELL[term!.toLowerCase()]
    if (replacement) return `${PS} use ${replacement} instead of ${term}.`
  }
  return undefined
}

export function shellMismatchHint({
  platform,
  shell,
  command,
  stdout,
  stderr,
  exitCode,
}: {
  platform: string
  shell: 'bash' | 'powershell'
  command: string
  stdout?: string
  stderr?: string
  exitCode?: number | null
}): string | undefined {
  if (typeof exitCode !== 'number' || exitCode === 0) return undefined
  const output = `${stderr ?? ''}\n${stdout ?? ''}`
  if (shell === 'powershell') return powershellHost(command, output)
  // A cut-off heredoc is bash on every platform: Termux and macOS hit it too.
  const heredoc = bashHeredoc(command, output)
  if (heredoc) return heredoc
  if (platform === 'win32') return bashOnWindows(command, output, exitCode)
  return undefined
}

/**
 * A computer's run_terminal_command result (`[{ type: 'json', value }]`) with
 * the hint today's rules give it. Released Desktops hint with the rules they
 * shipped with, so Cloud adds a newer rule's hint (the Store python
 * placeholder) without a Desktop release. A result with a hint keeps it.
 */
export function withBashOnWindowsHint(result: unknown): unknown {
  if (!Array.isArray(result) || result.length !== 1) return result
  const entry = result[0] as { type?: unknown; value?: unknown } | null
  const value = entry?.type === 'json' ? entry.value : undefined
  if (!value || typeof value !== 'object' || 'hint' in value) return result
  const { command, stdout, stderr, exitCode } = value as Record<string, unknown>
  if (typeof command !== 'string') return result
  const hint = shellMismatchHint({
    platform: 'win32',
    shell: 'bash',
    command,
    stdout: typeof stdout === 'string' ? stdout : undefined,
    stderr: typeof stderr === 'string' ? stderr : undefined,
    exitCode: typeof exitCode === 'number' ? exitCode : undefined,
  })
  return hint ? [{ ...entry, value: { ...value, hint } }] : result
}
