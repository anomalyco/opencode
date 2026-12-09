import { createRequire } from 'module'

import { Argument, Command } from 'commander'

import { getCliEnv } from './utils/env'

const require = createRequire(import.meta.url)

export type ParsedArgs = {
  command?: string
  continue: boolean
  continueId?: string | null
  cwd?: string
  /** Load repository `.agents` content without the trust prompt (CI opt-in). */
  trustAgents: boolean
}

export function loadPackageVersion(): string {
  const env = getCliEnv()
  if (env.CODEBUFF_CLI_VERSION) {
    return env.CODEBUFF_CLI_VERSION
  }

  try {
    const pkg = require('../package.json') as { version?: string }
    if (pkg.version) {
      return pkg.version
    }
  } catch {
    // Continue to dev fallback
  }

  return 'dev'
}

export function parseArgs({
  argv = process.argv,
  version = loadPackageVersion(),
}: {
  argv?: string[]
  version?: string
} = {}): ParsedArgs {
  const program = new Command()

  program
    .name('freebuff')
    .description('Freebuff - Free AI coding assistant')
    .version(version, '-v, --version', 'Print the CLI version')
    .option(
      '--continue [conversation-id]',
      'Continue from a previous conversation (optionally specify a conversation id)',
    )
    .option(
      '--cwd <directory>',
      'Set the working directory (default: current directory)',
    )
    .option(
      '--trust-agents',
      "Load this repository's .agents files and mcp.json without asking (for CI)",
    )
    .addArgument(
      new Argument('[command]', 'Command to run: login, doctor, or /import to review your local setup').choices(['login', 'doctor', '/import']),
    )
    .helpOption('-h, --help', 'Show this help message')

  program.parse(argv)

  const options = program.opts()
  const args = program.args

  const continueFlag = options.continue

  return {
    command: args[0],
    continue: Boolean(continueFlag),
    continueId:
      typeof continueFlag === 'string' && continueFlag.trim().length > 0
        ? continueFlag.trim()
        : null,
    cwd: options.cwd,
    trustAgents: Boolean(options.trustAgents),
  }
}
