import { describe, expect, test } from 'bun:test'

import { shellMismatchHint, withBashOnWindowsHint } from '../shell-mismatch-hint'

const run = (
  platform: string,
  shell: 'bash' | 'powershell',
  command: string,
  stderr: string,
  exitCode: number | null = 1,
) => shellMismatchHint({ platform, shell, command, stderr, exitCode })
const bashWin = (command: string, stderr: string, exitCode?: number | null) =>
  run('win32', 'bash', command, stderr, exitCode)
const ps = (command: string, stderr: string, exitCode?: number | null) =>
  run('win32', 'powershell', command, stderr, exitCode)

describe('bash on Windows', () => {
  test('cmd.exe commands name the POSIX replacement', () => {
    expect(bashWin('dir', 'bash: dir: command not found')).toBe(
      'Hint: this terminal is bash on Windows, not cmd.exe; use ls instead of dir, and forward slashes in paths.',
    )
    expect(
      bashWin('findstr x', '/usr/bin/bash: line 1: findstr: command not found'),
    ).toContain('use grep instead of findstr')
  })

  test('cmdlets', () => {
    expect(
      bashWin('Get-ChildItem', 'bash: Get-ChildItem: command not found'),
    ).toContain('not PowerShell')
  })

  test('a backslash path bash ate, but not one it kept', () => {
    expect(
      bashWin(
        'cd C:\\Users\\me\\project && ls',
        'bash: cd: C:Usersmeproject: No such file or directory',
      ),
    ).toContain('forward slashes')
    expect(
      bashWin(
        "cat 'C:\\Users\\me\\missing.txt'",
        "cat: 'C:\\Users\\me\\missing.txt': No such file or directory",
      ),
    ).toBeUndefined()
  })

  test('a genuinely missing program gets no hint', () => {
    expect(bashWin('pnpm i', 'bash: pnpm: command not found')).toBeUndefined()
  })

  test('the Microsoft Store python placeholder', () => {
    // The placeholder exits 9009; bash keeps the low byte, 49.
    const stub =
      'Python was not found; run without arguments to install from the Microsoft Store, or disable this shortcut from Settings > Manage App Execution Aliases.'
    expect(bashWin('python script.py', stub, 49)).toContain('py -3')
    expect(bashWin('cd app && python3 -m pip install -r req.txt', '', 49)).toContain('Microsoft Store placeholder')
    expect(bashWin('python.exe -c "print(1)"', '', 9009)).toContain('Microsoft Store placeholder')
    // A script that itself fails, and exit 49 from something else, get none.
    expect(bashWin('python script.py', 'Traceback (most recent call last):', 1)).toBeUndefined()
    expect(bashWin('node build.js', '', 49)).toBeUndefined()
    expect(bashWin('./pythonic.sh', '', 49)).toBeUndefined()
  })

  test('Unix tools Git Bash never ships name the Windows way', () => {
    expect(bashWin('lsof -i :3000', 'bash: lsof: command not found', 127)).toContain('netstat -ano')
    expect(bashWin('pkill -f vite', 'bash: pkill: command not found', 127)).toContain('taskkill //F')
    expect(bashWin('python3 x.py', 'bash: python3: command not found', 127)).toContain('py -3')
  })

  test('a PowerShell $env: variable bash expanded is named', () => {
    // trace 76476574 / bad98d59: `$env:USERNAME` reached the command as
    // `:USERNAME`, and the failure named something else entirely.
    expect(
      bashWin(
        'cd $env:USERPROFILE && ls',
        'bash: cd: :USERPROFILE: No such file or directory',
      ),
    ).toContain('$env:NAME expands to :NAME')
    expect(
      bashWin("powershell -Command '$env:NOPE'", 'Cannot find path'),
    ).toBeUndefined()
    // `$_` and `${x}` are bash too.
    expect(bashWin('echo ${HOME} $_', 'x')).toBeUndefined()
    expect(bashWin('powercfg /list', 'Invalid Parameters')).toBeUndefined()
  })
})

describe('PowerShell host', () => {
  test.each([
    ['npm i && npm test', "The token '&&' is not a valid statement separator in this version.", 'it has no &&'],
    ['git status 2>/dev/null', "out-file : Could not find a part of the path 'C:\\dev\\null'.", '> $null'],
    ['rm -rf node_modules', "Remove-Item : A parameter cannot be found that matches parameter name 'rf'.", 'Remove-Item -Recurse -Force'],
    ['ls -la', "Get-ChildItem : A parameter cannot be found that matches parameter name 'la'.", 'take no POSIX flags'],
    ['npm test | tail -5', "tail : The term 'tail' is not recognized as the name of a cmdlet, function, script file, or operable program.", 'use Get-Content -Tail N instead of tail'],
    ['export A=1', "The term 'export' is not recognized as the name of a cmdlet", "$env:NAME = 'value'"],
    ['NODE_ENV=test npm test', "The term 'NODE_ENV=test' is not recognized as the name of a cmdlet", 'set variables with $env:NAME'],
  ])('%s', (command, stderr, expected) => {
    const hint = ps(command, stderr)
    expect(hint).toContain(expected)
    expect(hint).not.toMatch(/\bbash\b/)
    expect(hint!.length).toBeLessThan(160)
  })

  test('a missing program gets no hint', () => {
    expect(
      ps('pnpm i', "The term 'pnpm' is not recognized as the name of a cmdlet"),
    ).toBeUndefined()
  })
})

describe('a heredoc bash never saw the end of', () => {
  const stderr =
    "bash: line 257: warning: here-document at line 1 delimited by end-of-file (wanted `PY')\nFile \"<stdin>\", line 256\nSyntaxError: unterminated triple-quoted string literal"

  test('says the command was cut off, on every platform', () => {
    // trace 76476574 and 718e6d10: a long paste lost its last line, and bash
    // ran the partial script; the error blamed the script instead.
    for (const platform of ['win32', 'darwin', 'linux'])
      expect(run(platform, 'bash', "python3 - <<'PY'\nprint(1)", stderr)).toContain(
        'never reached its closing PY line',
      )
  })

  test('an indented closing line is named instead of truncation', () => {
    expect(run('darwin', 'bash', "python3 - <<'PY'\nprint(1)\n  PY", stderr)).toContain(
      'Put PY alone at the start of its line',
    )
  })

  test('a heredoc that closed gets no hint', () => {
    expect(run('darwin', 'bash', 'cat <<EOF\nx\nEOF', 'x')).toBeUndefined()
    expect(run('linux', 'bash', 'cat <<EOF\nx\nEOF', 'x', 127)).toBeUndefined()
  })
})

describe('never', () => {
  test('on a zero or missing exit code', () => {
    expect(bashWin('dir', 'bash: dir: command not found', 0)).toBeUndefined()
    expect(bashWin('dir', 'bash: dir: command not found', null)).toBeUndefined()
  })

  test('for bash on Linux or macOS', () => {
    for (const platform of ['linux', 'darwin'])
      expect(
        run(platform, 'bash', 'dir', 'bash: dir: command not found', 127),
      ).toBeUndefined()
  })
})

describe("a released Desktop's result", () => {
  const result = (value: Record<string, unknown>) => [{ type: 'json', value }]

  test('gains a hint its own rules lacked', () => {
    const [entry] = withBashOnWindowsHint(
      result({ command: 'python app.py', stdout: '', exitCode: 49 }),
    ) as Array<{ value: Record<string, unknown> }>
    expect(entry!.value).toMatchObject({ command: 'python app.py', stdout: '', exitCode: 49 })
    expect(entry!.value.hint).toContain('Microsoft Store placeholder')
  })

  test('keeps its own hint, and is untouched with nothing to add', () => {
    const own = result({ command: 'dir', stdout: '', stderr: 'bash: dir: command not found', exitCode: 127, hint: 'mine' })
    expect(withBashOnWindowsHint(own)).toBe(own)
    const ok = result({ command: 'python app.py', stdout: 'hi', exitCode: 0 })
    expect(withBashOnWindowsHint(ok)).toBe(ok)
    const background = result({ command: 'python app.py', backgroundProcessStatus: 'running' })
    expect(withBashOnWindowsHint(background)).toBe(background)
    for (const other of [undefined, 'text', [], [{ type: 'text', value: 'x' }]])
      expect(withBashOnWindowsHint(other)).toBe(other)
  })
})
