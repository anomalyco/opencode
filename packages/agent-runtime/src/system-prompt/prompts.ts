import {
  flattenTree,
  getLastReadFilePaths,
} from '@codebuff/common/project-file-tree'
import { createMarkdownFileBlock } from '@codebuff/common/util/file'
import { closeXml } from '@codebuff/common/util/xml'

import { truncateFileTreeBasedOnTokenBudget } from './truncate-file-tree'

import type { Logger } from '@codebuff/common/types/contracts/logger'
import type { ProjectFileContext } from '@codebuff/common/util/file'

const compactPrompt = `
User has typed "compact". Summarize the current conversation and prepare it to replace the existing message history.

1. Summarize the entire conversation up to this point (excluding this 'compact' command).
2. The summary should be detailed and must capture the key decisions, analysis, changes, and outcomes.
`.trim()

const exportPrompt = `
User has typed "export". Export the current conversation. (It's ok to proceed even if in "Ask" mode because of user change to "Export" mode).

1. Summarize the entire conversation up to this point from the message history (excluding this 'export' command) into a new file.
2. The summary MUST be in Markdown format.
3. The summary MUST include:
   - All key decisions made during the conversation.
   - All significant file changes. If you have access to write_file blocks from our history, reproduce their paths and content accurately. If you only have diffs or descriptions of changes, summarize those.
   - The reasoning behind those decisions and changes.
4. Use the 'write_file' tool to save this Markdown summary to a new file with a generated name starting with the prefix 'codebuff-export-' like 'codebuff-export-topic-of-conversation.md' in the project root directory.

Write file tool format:

<write_file>
<path>codebuff-export-file-name.md${closeXml('path')}
<content>
[Insert markdown content here]
${closeXml('content')}
${closeXml('write_file')}
`.trim()

const initPrompt = `
User has typed "init". Help them set up project knowledge files for better results.

1. Ensure there is a \`knowledge.md\` file in the project root. If it does not exist, create it.
2. Fill \`knowledge.md\` with concise, high-signal information about this repo:
   - What this project is and where key code lives
   - Commands to run (install/dev/test/lint/build) based on package/tooling files
   - Notable conventions, constraints, and "gotchas"
3. Prefer reading existing docs (e.g. README, package.json, scripts) before writing.
4. Use the \`write_file\` tool to create/update \`knowledge.md\`. Do not mention any deprecated configuration files.
`.trim()

export const additionalSystemPrompts = {
  '/init': initPrompt,
  init: initPrompt,
  '/export': exportPrompt,
  export: exportPrompt,
  '/compact': compactPrompt,
  // The bare word stays ON PURPOSE: the CLI rejects unregistered slash
  // commands locally ("Command not found"), so the bare word is the only
  // spelling a shipped client can actually deliver — dropping it kills manual
  // compaction everywhere. What made it dangerous was run-agent-step's
  // history-replacing branch matching MORE prompts than this map injects the
  // summarize instruction for; that branch now uses isCompactCommandPrompt
  // below, so the two can never diverge.
  compact: compactPrompt,
} as const

/**
 * True when `prompt` is the compact command AND received `compactPrompt` from
 * the map above. run-agent-step's history-replacing branch must use this
 * rather than matching the prompt itself: a trigger that matches prompts the
 * map does not (e.g. `/Compact` under a lowercased comparison) replaces the
 * whole history with an ordinary answer instead of a summary.
 */
export function isCompactCommandPrompt(prompt: string | undefined): boolean {
  return (
    prompt !== undefined &&
    prompt in additionalSystemPrompts &&
    additionalSystemPrompts[prompt as keyof typeof additionalSystemPrompts] ===
      compactPrompt
  )
}

export const getProjectFileTreePrompt = (params: {
  fileContext: ProjectFileContext
  fileTreeTokenBudget: number
  mode: 'search' | 'agent'
  logger: Logger
}) => {
  const { fileContext, fileTreeTokenBudget, mode, logger } = params
  const { projectRoot } = fileContext
  const { printedTree, truncationLevel } = truncateFileTreeBasedOnTokenBudget({
    fileContext,
    tokenBudget: Math.max(0, fileTreeTokenBudget),
    logger,
  })

  const truncationNote =
    truncationLevel === 'none'
      ? ''
      : truncationLevel === 'unimportant-files'
        ? '\nNote: Unimportant files (like build artifacts and cache files) have been removed from the file tree.'
        : truncationLevel === 'tokens'
          ? '\nNote: Selected function, class, and variable names in source files have been removed from the file tree to fit within token limits.'
          : '\nNote: The file tree has been truncated to show a subset of files to fit within token limits.'

  return `
# Project file tree

As Buffy, you have access to all the files in the project.

The following is the path to the project on the user's computer. It is also the current working directory for terminal commands:
<project_path>
${projectRoot}
${closeXml('project_path')}

Within this project directory, here is the file tree.
Note that the file tree:
- Is cached from the start of this conversation. Files created after the start of this conversation will not appear.
- Excludes files that are .gitignored.
${
  mode === 'agent'
    ? `\nThe project file tree below can be ignored unless you need to know what files are in the project.\n`
    : ''
}
<project_file_tree>
${printedTree}
${closeXml('project_file_tree')}
${truncationNote}
`.trim()
}

/**
 * Windows runs whose commands go through Git Bash: the CLI, and Desktop chats
 * on a connected Windows computer (web/src/server/desktop-cloud/agent.ts).
 * The second to fourth points are the failures the daily trace report filed under
 * C5 (the daily trace report, retired 2026-12): PowerShell in bash double quotes, which
 * bash rewrites before PowerShell runs it (`$_` became `/usr/bin/bash`);
 * native `/switch` arguments turned into paths; long scripts broken in a
 * heredoc. Windows-only tasks (services, scheduled tasks, the registry) still
 * need PowerShell, so it says how to run it rather than forbidding it. The
 * Store-placeholder `python` and missing `lsof` failures are handled by the
 * hint on the failed command's result (shell-mismatch-hint.ts), not here.
 */
export const windowsNote = `
Note: terminal commands run in Git Bash on Windows, not cmd.exe or PowerShell.
- Use POSIX syntax — \`ls\`, \`mv\`, \`rm\`, \`cp\`, \`grep\` — never \`dir\`, \`move\`, \`del\`, \`copy\` or \`findstr\`. Write paths with forward slashes: bash treats \`\\\` as an escape, so \`C:\\Users\\me\` becomes \`C:Usersme\`.
- When a Windows-only task needs PowerShell, write the script to a \`.ps1\` file and run \`powershell.exe -NoProfile -ExecutionPolicy Bypass -File script.ps1\`. A short command with no quotes inside it can go in single quotes: \`powershell.exe -NoProfile -Command 'Get-Process node'\`. Never put PowerShell in bash double quotes: bash replaces \`$_\`, \`$env:NAME\` and backticks before PowerShell sees them.
- Git Bash turns an argument that starts with \`/\` into a Windows path, so native switches such as \`/nologo\` break. Run such a command as \`MSYS2_ARG_CONV_EXCL='*' tool /switch\`, or from a \`.cmd\` or \`.ps1\` file.
- Write a script longer than a few lines (Python, SQL, PowerShell) to a file and run the file, not through a heredoc or a \`-c\` one-liner.
`.trim()

/**
 * A host whose terminal broker runs Windows PowerShell 5.1 says so with
 * `systemInfo.shell: 'powershell'` (the sponsored Windows floor, COD-642). It
 * replaces the bash note: telling the model "bash" there turns `a && b`,
 * `rm -rf` and `2>/dev/null` into errors on every command.
 */
export const powershellNote = `
Note: terminal commands run in Windows PowerShell 5.1, not bash or cmd.exe.
- \`&&\` and \`||\` do not exist here. Chain with \`;\` and check the last native command with \`if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }\`.
- Environment variables are \`$env:NAME\` (\`$env:NODE_ENV = 'test'\`), not \`NAME=value cmd\` or \`export\`.
- Remove with \`Remove-Item -Recurse -Force path\`, not \`rm -rf\`. Discard output with \`> $null\` or \`2> $null\`, never \`/dev/null\`.
- Native tools (\`git\`, \`node\`, \`npm\`, \`npx\`) work as usual; quote arguments with single quotes.
`.trim()

export const getSystemInfoPrompt = (fileContext: ProjectFileContext) => {
  const { fileTree, shellConfigFiles, systemInfo } = fileContext
  const flattenedNodes = flattenTree(fileTree)
  const lastReadFilePaths = getLastReadFilePaths(flattenedNodes, 20)
  const shellNote =
    systemInfo.shell === 'powershell'
      ? powershellNote + '\n'
      : systemInfo.platform === 'win32'
        ? windowsNote + '\n'
        : ''

  return `
# System Info

Operating System: ${systemInfo.platform}
${shellNote}
Shell: ${systemInfo.shell}
Chrome: ${systemInfo.chromeAvailable ? 'installed' : 'not found'}

${
  // Left out when empty: an empty block only cost tokens.
  Object.keys(shellConfigFiles).length
    ? `<user_shell_config_files>
${Object.entries(shellConfigFiles)
  .map(([path, content]) => createMarkdownFileBlock(path, content))
  .join('\n')}
${closeXml('user_shell_config_files')}

`
    : ''
}Files read most recently (OS atime, at the start of this conversation):
<recently_read_file_paths_most_recent_first>
${lastReadFilePaths.join('\n')}
${closeXml('recently_read_file_paths_most_recent_first')}
`.trim()
}

/**
 * The files with uncommitted changes, as the conversation starts. Nothing
 * when Git is not available. Repository counts (files, commits, contributors)
 * are not sent to the model: the request metadata carries them
 * (`repo_snapshot`, sdk/src/run.ts) for the prompt classifier.
 */
export const getGitChangesPrompt = (fileContext: ProjectFileContext) => {
  const { gitChanges } = fileContext
  if (!gitChanges) {
    return ''
  }
  const changedFiles = gitChanges.changedFiles ?? []
  const gitAvailable =
    gitChanges.gitAvailable ?? gitChanges.changedFiles !== undefined
  if (!gitAvailable) return ''
  const changedFileCount = gitChanges.changedFileCount ?? changedFiles.length
  const countLabel = gitChanges.changedFileScanTruncated
    ? `at least ${changedFileCount}`
    : `${changedFileCount}`
  const changedFilesLabel =
    changedFiles.length < changedFileCount ||
    gitChanges.changedFileScanTruncated
      ? `showing ${changedFiles.length} of ${countLabel}`
      : `${changedFileCount}`

  return `
Files with uncommitted changes when the conversation started (${changedFilesLabel}):
<changed_file_paths>
${changedFiles.length > 0 ? changedFiles.join('\n') : '(none)'}
${closeXml('changed_file_paths')}
`.trim()
}
