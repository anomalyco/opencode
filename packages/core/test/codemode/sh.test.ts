import { describe, expect, test } from "bun:test"
import { CodeMode, Extension } from "@opencode/codemode"
import { CodeModeSh } from "@opencode/core/codemode/sh"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Environment } from "@opencode/core/environment/index"
import { ShellParse } from "@opencode/core/shell/parse"
import { ShellScan } from "@opencode/core/shell/scan"
import { ShellSelect } from "@opencode/core/shell/select"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { CallID } from "@opencode/schema/tool"
import { Effect, Exit } from "effect"
import { permissionService } from "../lib/permission"
import { noToolCalls } from "../lib/tool"

const tag =
  (shell: string) =>
  (strings: TemplateStringsArray, ...values: ReadonlyArray<unknown>) =>
    CodeModeSh.render(shell, [strings, ...values])
const bash = tag("/bin/bash")
const fish = tag("/usr/bin/fish")
const pwsh = tag("pwsh")

const hostile = [
  "",
  "good first issue",
  "it's",
  'say "hi"',
  "$HOME ${HOME}",
  "$(touch evil)",
  "`touch evil`",
  "one\ntwo\n",
  "a | b && c; d > e & f",
  "*.ts ~ {a,b} #x !!",
  "back\\slash\\\\ end\\",
  "\\'; touch evil #",
  "‘; touch evil; ’",
  "=ls",
  "%self",
  "@args",
  "a,b",
  "--%",
  "zażółć",
]

const shellSelect = (shell: string) =>
  ShellSelect.Service.of({
    transform: () => Effect.die("unused"),
    reload: () => Effect.die("unused"),
    resolve: () => Effect.succeed(shell),
  })

const runtime = CodeMode.make({
  tools: {},
  extensions: [
    CodeModeSh.extension,
    Extension.make({ name: "body", globals: { body: () => ({ text: () => "text" }) } }),
  ],
})

const execute = (code: string, shell = "/bin/bash") =>
  Effect.runPromise(runtime.execute(code).pipe(Effect.provideService(ShellSelect.Service, shellSelect(shell))))

const thrown = (expression: string, shell?: string) =>
  execute(
    `try { return ${expression} } catch (error) { return { type: error instanceof TypeError, message: error.message } }`,
    shell,
  )

describe("POSIX quoting", () => {
  test.each([
    ["main", "main"],
    ["--label=a/b:c@1.0,x+y%", "--label=a/b:c@1.0,x+y%"],
    ["", "''"],
    ["two words", "'two words'"],
    ["it's", "'it'\\''s'"],
    ['say "hi"', "'say \"hi\"'"],
    ["$VAR", "'$VAR'"],
    ["$(evil)", "'$(evil)'"],
    ["`evil`", "'`evil`'"],
    ["a\nb", "'a\nb'"],
    ["~", "'~'"],
    ["=ls", "'=ls'"],
  ])("quotes %j", (value, expected) => {
    expect(bash`${value}`).toBe(expected)
  })

  test("takes numbers, booleans, nothing, and nested arrays", () => {
    expect(bash`x ${1} ${-1.5} ${true} [${null}${undefined}${[]}]`).toBe("x 1 -1.5 true []")
    expect(bash`x ${["a b", [1, [false, null, undefined, ""]]]}`).toBe("x 'a b' 1 false ''")
  })

  test("keeps literal text as shell syntax, with its backslashes", () => {
    expect(bash`find . \( -name ${"*.ts"} \) | grep '\.ts$' > ${"out file"}`).toBe(
      "find . \\( -name '*.ts' \\) | grep '\\.ts$' > 'out file'",
    )
  })

  test.skipIf(process.platform === "win32")("a real shell reads back every value", () => {
    for (const [shell, render] of [
      ["sh", tag("/bin/sh")],
      ["bash", bash],
      ["zsh", tag("/bin/zsh")],
      ["fish", fish],
    ] as const) {
      const executable = Bun.which(shell)
      if (!executable) continue
      const result = Bun.spawnSync([executable, "-c", render`printf '%s\0' ${hostile}`])
      expect(result.stderr.toString()).toBe("")
      expect(result.stdout.toString().split("\0").slice(0, -1)).toEqual(hostile)
    }
  })
})

test("fish escapes backslashes, which it reads inside single quotes", () => {
  expect(fish`${"\\'; evil"}`).toBe("'\\\\\\'; evil'")
})

describe("PowerShell quoting", () => {
  test.each([
    ["main", "main"],
    ["--draft", "--draft"],
    ["-Path", "-Path"],
    ["src/app.ts", "src/app.ts"],
    ["12", "12"],
    ["", "''"],
    ["it's", "'it''s'"],
    ["‘x’", "'‘‘x’’'"],
    ["$env:X $(evil)", "'$env:X $(evil)'"],
    ["a`nb", "'a`nb'"],
    ["a\nb", "'a\nb'"],
    // Bare, these are an array, a splat, 1024 and the stop-parsing token.
    ["a,b", "'a,b'"],
    ["@args", "'@args'"],
    ["1kb", "'1kb'"],
    ["--%", "'--%'"],
  ])("quotes %j", (value, expected) => {
    expect(pwsh`${value}`).toBe(expected)
    expect(tag("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe")`${value}`).toBe(expected)
  })

  test.skipIf(!Bun.which("pwsh"))("PowerShell reads back every value", () => {
    const result = Bun.spawnSync([
      "pwsh",
      ...ShellSelect.args(
        "pwsh",
        `ConvertTo-Json -Compress -InputObject @(${hostile.map((value) => pwsh`(Write-Output ${value})`).join(", ")})`,
      ),
    ])
    expect(JSON.parse(result.stdout.toString())).toEqual(hostile)
  })
})

test("refuses shells it cannot quote for", () => {
  expect(() => tag("C:\\Windows\\System32\\cmd.exe")`echo`).toThrow("sh tagged template is not supported for cmd.exe")
  expect(() => tag("nu")`echo`).toThrow("sh tagged template is not supported for nu")
})

test("refuses values that are not arguments, and plain calls", () => {
  for (const value of [{}, () => "x", Symbol("x"), new Date(0), 1n, [["a", {}]], "a\0b"])
    expect(() => bash`echo ${value}`).toThrow(TypeError)
  for (const args of [[], ["echo"], [["echo"]], [{ raw: ["echo"] }]])
    expect(() => CodeModeSh.render("bash", args)).toThrow("sh is a template tag")
})

describe("ShellParse", () => {
  test("reads quoted values as ordinary arguments", async () => {
    for (const value of hostile) {
      const command = bash`gh pr create --title ${value} --base main`
      for (const dialect of ["bash", "zsh", "posix"] as const) {
        const scanned = ShellScan.scan(command, dialect)
        if (scanned.kind === "opaque") throw new Error(`${JSON.stringify(value)} is opaque: ${scanned.reason}`)
        expect(scanned.commands.map((item) => item.words)).toEqual([
          ["gh", "pr", "create", "--title", value, "--base", "main"],
        ])
      }
      expect(await Effect.runPromise(ShellParse.scan(command, "/bin/bash", "/repo"))).toEqual({
        commands: [{ resource: command, save: "gh pr create *" }],
        directories: [],
      })
      // The scanner refuses any PowerShell command with typographic quotes, however they are quoted.
      if (/[‘’]/.test(value)) continue
      const powershell = pwsh`gh pr create --title ${value} --base main`
      expect(await Effect.runPromise(ShellParse.scan(powershell, "pwsh", "/repo"))).toEqual({
        commands: [{ resource: powershell, save: "gh pr create *" }],
        directories: [],
      })
    }
  })

  test("still sees pipes in the literal text", async () => {
    const result = await Effect.runPromise(
      ShellParse.scan(bash`echo ${"a | b"} | grep ${"$(x)"}`, "/bin/bash", "/repo"),
    )
    expect(result.commands.map((item) => item.resource)).toEqual(["echo 'a | b'", "grep '$(x)'"])
  })
})

describe("in Code Mode", () => {
  const pr = `const data = {
    title: "Fix: user's $HOME", base: "dev", draft: true, labels: ["bug", "good first issue"], body: "Line 1\\nLine \`2\`",
  }
  const cmd = (d) => sh\`gh pr create --title \${d.title} --base \${d.base} \${d.draft ? ["--draft"] : []} \${d.labels.flatMap((l) => ["--label", l])} --body \${d.body}\``

  test("builds a command with optional and repeated flags", async () => {
    expect(await execute(`${pr}; return [cmd(data), cmd({ ...data, draft: false, labels: [] })]`)).toMatchObject({
      ok: true,
      value: [
        "gh pr create --title 'Fix: user'\\''s $HOME' --base dev --draft --label bug --label 'good first issue' --body 'Line 1\nLine `2`'",
        "gh pr create --title 'Fix: user'\\''s $HOME' --base dev   --body 'Line 1\nLine `2`'",
      ],
    })
  })

  test("quotes for the session's shell, and its environment's own shell first", async () => {
    const code = 'return sh`echo ${"it\'s"}`'
    expect(await execute(code, "pwsh")).toMatchObject({ ok: true, value: "echo 'it''s'" })
    const environment = { ...Environment.bare(), shell: "/bin/sh" }
    const result = await Effect.runPromise(
      runtime
        .execute(code)
        .pipe(
          Effect.provideService(ShellSelect.Service, shellSelect("pwsh")),
          Effect.provideService(Environment.Service, environment),
        ),
    )
    expect(result).toMatchObject({ ok: true, value: "echo 'it'\\''s'" })
  })

  test("gives the program errors it can catch", async () => {
    expect(await thrown("sh`echo ${{ a: 1 }}`")).toMatchObject({ value: { type: true } })
    expect(await thrown("sh`echo ${body().text}`")).toMatchObject({ value: { type: true } })
    expect(await thrown('sh("echo")')).toMatchObject({
      value: { type: true, message: expect.stringContaining("sh is a template tag") },
    })
    expect(await thrown("sh`echo`", "cmd.exe")).toMatchObject({
      value: { type: false, message: "sh tagged template is not supported for cmd.exe" },
    })
  })

  test("the execute tool has it without full Code Mode, and a program may still declare its own", async () => {
    const run = async (code: string) => {
      const tool = CodeModeTool.create({
        inventory: { tools: new Map() },
        mode: CodeModeTool.plain,
        executeTool: () => Effect.die("unused"),
        permission: permissionService({ assert: () => Effect.void }),
      })
      expect(tool.description).toContain("`sh` template tag")
      const exit = await Effect.runPromiseExit(
        tool
          .execute(
            { code },
            {
              sessionID: Session.ID.make("ses_sh"),
              agent: Agent.ID.make("build"),
              messageID: SessionMessage.ID.make("msg_sh"),
              id: CallID.make("call_sh"),
              progress: () => Effect.void,
              tool: noToolCalls,
            },
          )
          .pipe(Effect.provideService(ShellSelect.Service, shellSelect("bash"))),
      )
      if (Exit.isFailure(exit)) throw new Error(String(exit.cause))
      return exit.value.output
    }
    expect(await run('return sh`echo ${"a b"}`')).toMatchObject({ output: "echo 'a b'", toolCalls: [] })
    expect(await run("const sh = 1; return sh")).toMatchObject({ output: "1" })
  })
})
