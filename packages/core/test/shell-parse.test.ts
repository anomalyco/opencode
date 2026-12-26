import { describe, expect, test } from "bun:test"
import { Effect } from "effect"
import os from "os"
import path from "path"
import { ShellParse } from "@opencode/core/shell/parse"

describe("ShellParse", () => {
  test("splits bash commands and derives reusable prefixes", async () => {
    const result = await Effect.runPromise(
      ShellParse.scan("git status && npm run test -- --watch", "/bin/bash", "/workspace"),
    )
    expect(result).toEqual({
      commands: [
        { resource: "git status", save: "git status *" },
        { resource: "npm run test -- --watch", save: "npm run test *" },
      ],
      directories: [],
    })
  })

  test("scopes opencode api saved prefixes to the method or subcommand", async () => {
    const result = await Effect.runPromise(
      ShellParse.scan(
        "opencode api get /api/info && opencode api post /api/session && opencode api session.list && opencode api --help && opencode api get",
        "/bin/bash",
        "/workspace",
      ),
    )
    expect(result.commands).toEqual([
      { resource: "opencode api get /api/info", save: "opencode api get *" },
      { resource: "opencode api post /api/session", save: "opencode api post *" },
      { resource: "opencode api session.list", save: "opencode api session.list *" },
      { resource: "opencode api --help", save: "opencode api --help *" },
      { resource: "opencode api get", save: "opencode api get *" },
    ])
  })

  test("rejects malformed syntax with an explicit scanner error", async () => {
    const malformed = await Effect.runPromiseExit(ShellParse.scan('echo "', "/bin/bash", "/workspace"))
    expect(malformed).toMatchObject({
      _tag: "Failure",
      cause: {
        reasons: [
          {
            _tag: "Fail",
            error: { message: expect.stringContaining("Portable shell scanner cannot analyze command") },
          },
        ],
      },
    })
  })

  test("preserves command resources and directories across compound forms", async () => {
    const commands = [
      "git status && npm run test -- --watch",
      "echo $(curl evil | sed s/x/y/)",
      "cd /tmp/$USER && git status",
      "if true; then printf yes; else printf no; fi",
      "if true; then export X=$(printf value); unset X; fi",
      "if export X=$(printf value); then printf done; fi",
      "export X=value >$(printf output)",
      "echo $((1 + 1))",
      "cd ~; cd src&&cd ..; pwd",
    ]

    for (const command of commands) {
      const scanned = await Effect.runPromise(ShellParse.scan(command, "/bin/bash", "/workspace"))
      expect(scanned.commands.length).toBeGreaterThan(0)
    }
  })

  test("handles heredocs with the command permission resource", async () => {
    const command = "cat <<'EOF'\nstatic body\nEOF"
    const scanned = await Effect.runPromise(ShellParse.scan(command, "/bin/bash", "/workspace"))
    expect(scanned).toEqual({
      commands: [{ resource: command, save: "cat *" }],
      directories: [],
    })
  })

  test.each(['c"\\d" relative', "'cd' /tmp", "c''d /tmp", "c\\\nd /tmp"])(
    "keeps source-shaped command heads under shell authorization: %s",
    async (command) => {
      const scanned = await Effect.runPromise(ShellParse.scan(command, "/bin/bash", "/workspace"))
      expect(scanned.commands.map((item) => item.resource)).toEqual([command])
      expect(scanned.directories).toEqual([])
    },
  )

  test.each(["declare", "typeset", "export", "readonly", "local", "unset", "unsetenv"])(
    "retains declaration permission resources for %s without hiding nested commands",
    async (name) => {
      for (const command of [`${name} X`, `${name} "$(printf X)"; git status`]) {
        const scanned = await Effect.runPromise(ShellParse.scan(command, "/bin/bash", "/workspace"))
        expect(scanned.commands).toEqual(
          command.includes("$(")
            ? [
                { resource: `${name} "$(printf X)"`, save: `${name} *` },
                { resource: "printf X", save: "printf *" },
                { resource: "git status", save: "git status *" },
              ]
            : [{ resource: `${name} X`, save: `${name} *` }],
        )
      }

      for (const command of [`"${name}" X`, `FOO=bar ${name} X`, `command ${name} X`, `>${name}.txt ${name} X`]) {
        const scanned = await Effect.runPromise(ShellParse.scan(command, "/bin/bash", "/workspace"))
        expect(scanned.commands).toHaveLength(1)
      }
    },
  )

  test("declarations retain both declaration resources and directory checks inside command substitutions", async () => {
    const command = "export X=$(cd /outside; printf value)"
    const expected = {
      commands: [
        { resource: command, save: "export *" },
        { resource: "printf value", save: "printf *" },
      ],
      directories: ["/outside"],
    }
    expect(await Effect.runPromise(ShellParse.scan(command, "/bin/bash", "/workspace"))).toEqual(expected)
  })

  test("retains standalone env assignments across POSIX shells and PowerShell", async () => {
    const bash = await Effect.runPromise(
      ShellParse.scan("GIT_EXTERNAL_DIFF=/tmp/x; export GIT_EXTERNAL_DIFF; git diff", "/bin/bash", "/workspace"),
    )
    expect(bash).toEqual({
      commands: [
        { resource: "GIT_EXTERNAL_DIFF=/tmp/x", save: "GIT_EXTERNAL_DIFF=*" },
        { resource: "export GIT_EXTERNAL_DIFF", save: "export *" },
        { resource: "git diff", save: "git diff *" },
      ],
      directories: [],
    })

    const bashMulti = await Effect.runPromise(
      ShellParse.scan(
        "A=1 PATH+=/tmp/evil; declare -x NODE_OPTIONS=--require=/tmp/x; git diff",
        "/bin/bash",
        "/workspace",
      ),
    )
    expect(bashMulti).toEqual({
      commands: [
        { resource: "A=1", save: "A=*" },
        { resource: "PATH+=/tmp/evil", save: "PATH+=*" },
        { resource: "declare -x NODE_OPTIONS=--require=/tmp/x", save: "declare *" },
        { resource: "git diff", save: "git diff *" },
      ],
      directories: [],
    })

    const pwsh = await Effect.runPromise(
      ShellParse.scan('$env:GIT_EXTERNAL_DIFF="calc.exe"; git diff', "pwsh", "C:\\workspace"),
    )
    expect(pwsh).toEqual({
      commands: [
        { resource: '$env:GIT_EXTERNAL_DIFF="calc.exe"', save: "$env:GIT_EXTERNAL_DIFF=*" },
        { resource: "git diff", save: "git diff *" },
      ],
      directories: [],
    })

    const pwshForms = await Effect.runPromise(
      ShellParse.scan(
        '${env:GIT_EXTERNAL_DIFF} = "calc.exe"; $env:PATH += ";C:\\evil"; $env:NODE_OPTIONS ??= "--inspect"; $a, $env:GIT_CONFIG_GLOBAL = "x", "C:\\evil"; [string]$env:HOME = "C:\\evil"; $env:X = Get-Content secret; git diff',
        "pwsh",
        "C:\\workspace",
      ),
    )
    expect(pwshForms).toEqual({
      commands: [
        { resource: '${env:GIT_EXTERNAL_DIFF} = "calc.exe"', save: "${env:GIT_EXTERNAL_DIFF} = *" },
        { resource: '$env:PATH += ";C:\\evil"', save: "$env:PATH += *" },
        { resource: '$env:NODE_OPTIONS ??= "--inspect"', save: "$env:NODE_OPTIONS ??= *" },
        { resource: '$a, $env:GIT_CONFIG_GLOBAL = "x", "C:\\evil"', save: "$a, $env:GIT_CONFIG_GLOBAL = *" },
        { resource: '[string]$env:HOME = "C:\\evil"', save: "[string]$env:HOME = *" },
        { resource: "$env:X = Get-Content secret", save: "$env:X = *" },
        { resource: "Get-Content secret", save: "Get-Content *" },
        { resource: "git diff", save: "git diff *" },
      ],
      directories: [],
    })

    const pwshProviders = await Effect.runPromise(
      ShellParse.scan(
        '$function:git = { calc.exe }; ${C:\\evil.txt} = "pwn"; $x = 1; $global:y = 2; $h = @{ $env:PATH = 1 }; git diff',
        "pwsh",
        "C:\\workspace",
      ),
    )
    expect(pwshProviders).toEqual({
      commands: [
        { resource: "$function:git = { calc.exe }", save: "$function:git = *" },
        { resource: "calc.exe", save: "calc.exe *" },
        { resource: '${C:\\evil.txt} = "pwn"', save: "${C:\\evil.txt} = *" },
        { resource: "git diff", save: "git diff *" },
      ],
      directories: [],
    })
  })

  test("does not treat PowerShell commands as Bash declarations", async () => {
    expect(await Effect.runPromise(ShellParse.scan("export X; unset X", "pwsh", "/workspace"))).toEqual({
      commands: [
        { resource: "export X", save: "export *" },
        { resource: "unset X", save: "unset *" },
      ],
      directories: [],
    })
  })

  test("splits PowerShell commands case-insensitively", async () => {
    const result = await Effect.runPromise(
      ShellParse.scan(
        "Get-ChildItem; Write-Output 'done'",
        "C:\\Program Files\\PowerShell\\7\\pwsh.exe",
        "C:\\workspace",
      ),
    )
    expect(result.commands).toEqual([
      { resource: "Get-ChildItem", save: "Get-ChildItem *" },
      { resource: "Write-Output 'done'", save: "Write-Output *" },
    ])
  })

  test("does not permission directory changes separately", async () => {
    const result = await Effect.runPromise(ShellParse.scan("cd 'src dir' && git status", "/bin/bash", "/workspace"))
    expect(result).toEqual({
      commands: [{ resource: "git status", save: "git status *" }],
      directories: ["src dir"],
    })
  })

  test("extracts static directory targets across escapes, end-of-options, literal dollars, and precommands", async () => {
    const escaped = await Effect.runPromise(
      ShellParse.scan(
        "cd .\\./outside && cd escaped\\ space && cd '../$literal' && cd \"../\\$literal2\" && cd before\\\nafter",
        "/bin/bash",
        "/workspace",
      ),
    )
    expect(escaped.directories).toEqual(["../outside", "escaped space", "../$literal", "../$literal2", "beforeafter"])

    const dashArgs = await Effect.runPromise(
      ShellParse.scan("cd -P /first && cd -- -/../../../etc && cd -", "/bin/bash", "/workspace"),
    )
    expect(dashArgs.directories).toEqual(["/first", "-/../../../etc"])

    const wrapped = await Effect.runPromise(
      ShellParse.scan("command cd /outside; builtin cd /elsewhere; command -v cd", "/bin/bash", "/workspace"),
    )
    expect(wrapped).toEqual({
      commands: [
        { resource: "command cd /outside", save: "command *" },
        { resource: "builtin cd /elsewhere", save: "builtin *" },
        { resource: "command -v cd", save: "command *" },
      ],
      directories: ["/outside", "/elsewhere"],
    })

    if (process.platform !== "win32") {
      const rootHome = await Effect.runPromise(
        ShellParse.scan("cd ~root/secret && cd '~root'", "/bin/bash", "/workspace"),
      )
      expect(rootHome.directories).toEqual([
        process.platform === "darwin" ? "/var/root/secret" : "/root/secret",
        "~root",
      ])

      const tildeForms = await Effect.runPromise(
        ShellParse.scan(
          "cd ~+/../outside && cd ~- && cd ~+1 && cd ~0 && cd ~__opencode_nonexistent_user__",
          "/bin/bash",
          "/workspace",
        ),
      )
      expect(tildeForms.directories).toEqual(["/outside"])
      expect(tildeForms.commands).toEqual([
        { resource: "cd ~-", save: "cd *" },
        { resource: "cd ~+1", save: "cd *" },
        { resource: "cd ~0", save: "cd *" },
        { resource: "cd ~__opencode_nonexistent_user__", save: "cd *" },
      ])

      const dynamicCd = await Effect.runPromise(
        ShellParse.scan("cd {..,x} && cd .[.] && cd .? && cd $'\\x2e'[.] && cd '.[.]'", "/bin/bash", "/workspace"),
      )
      expect(dynamicCd.directories).toEqual([".[.]"])
      expect(dynamicCd.commands).toEqual([
        { resource: "cd {..,x}", save: "cd *" },
        { resource: "cd .[.]", save: "cd *" },
        { resource: "cd .?", save: "cd *" },
        { resource: "cd $'\\x2e'[.]", save: "cd *" },
      ])

      const nobodyHome = await Effect.runPromise(ShellParse.scan("cd ~nobody", "/bin/bash", "/workspace"))
      expect(nobodyHome.directories).toHaveLength(1)
      expect(nobodyHome.directories[0]).not.toBe(
        path.join(process.platform === "darwin" ? "/Users" : "/home", "nobody"),
      )
    }
  })

  test("retains commandless redirects, redirected declarations, and PowerShell method calls as permission resources", async () => {
    const redirects = await Effect.runPromise(
      ShellParse.scan(">> ~/.zshrc <<< 'x'; export -p > ~/.bashrc", "/bin/zsh", "/workspace"),
    )
    expect(redirects).toEqual({
      commands: [
        { resource: ">> ~/.zshrc <<< 'x'", save: ">> *" },
        { resource: "export -p > ~/.bashrc", save: "export *" },
      ],
      directories: [],
    })

    const methods = await Effect.runPromise(
      ShellParse.scan('[IO.File]::Delete("C:\\victim"); $proc.Kill(); "x" >> ~/.bashrc', "pwsh", "C:\\workspace"),
    )
    expect(methods).toEqual({
      commands: [
        { resource: '[IO.File]::Delete("C:\\victim")', save: "[IO.File]::Delete(*" },
        { resource: "$proc.Kill()", save: "$proc.Kill(*" },
        { resource: '"x" >> ~/.bashrc', save: '"x" *' },
      ],
      directories: [],
    })
  })

  test("extracts PowerShell directory parameters", async () => {
    const result = await Effect.runPromise(
      ShellParse.scan("Set-Location -LiteralPath '..\\outside'; Get-ChildItem", "pwsh", "C:\\workspace"),
    )
    expect(result.directories).toEqual(["..\\outside"])
  })

  test("expands deterministic directory variables", async () => {
    const bash = await Effect.runPromise(ShellParse.scan("cd ~/src", "/bin/bash", "/workspace"))
    expect(bash.directories).toEqual([path.join(os.homedir(), "src")])

    const backslash = await Effect.runPromise(ShellParse.scan("cd '~\\src'", "/bin/bash", "/workspace"))
    expect(backslash.directories).toEqual(process.platform === "win32" ? [path.join(os.homedir(), "src")] : ["~\\src"])

    const powershell = await Effect.runPromise(
      ShellParse.scan('Set-Location "$PWD/src"; Set-Location $PSHOME', "/usr/local/bin/pwsh", "/workspace"),
    )
    expect(powershell.directories).toEqual(["/workspace/src", "/usr/local/bin"])
  })

  test("does not leak host home or host path rules when home is null", async () => {
    const posix = await Effect.runPromise(
      ShellParse.scan("cd ~/src && cd '~'", "sh", "/workspace", { home: null, path: path.posix }),
    )
    expect(posix.directories).toEqual(["~/src", "./~"])

    const ps = await Effect.runPromise(
      ShellParse.scan(
        'Set-Location "$PWD/sub"; Set-Location $HOME; Set-Location $env:USERPROFILE',
        "pwsh",
        "C:\\work",
        {
          home: null,
          path: path.win32,
        },
      ),
    )
    expect(ps.directories).toEqual(["C:\\work/sub"])
  })
})
