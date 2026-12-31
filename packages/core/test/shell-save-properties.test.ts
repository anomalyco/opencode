import { expect } from "bun:test"
import { gen, property } from "@anomaly/tear/pbt"
import { propTest } from "@anomaly/tear/pbt/bun"
import { Effect, Result } from "effect"
import { ShellParse } from "@opencode/core/shell/parse"
import { ShellScan } from "@opencode/core/shell/scan"
import { Wildcard } from "@opencode/core/util/wildcard"

// How many words a save kept before wrappers, git options and quoting were considered.
function legacy(words: readonly string[]) {
  const pair = words.slice(0, 2).join(" ")
  const length =
    pair === "git remote" || pair === "npm run" || words[0] === "gh" ? 3 : /^(git|npm)$/.test(words[0] ?? "") ? 2 : 1
  return `${words.slice(0, length).join(" ")} *`
}

const args = gen.array(
  gen.constantFrom("status", "run", "remote", "add", "-C", "repo", "--no-pager", "'a b'", "'q?x=1'", "'*'", "$V"),
  { maxLength: 4 },
)
const posix = gen
  .record({
    lead: gen.constantFrom("", "", "FOO=1 ", "FOO='a b' ", "2>/dev/null "),
    wrapper: gen.constantFrom(
      "",
      "",
      "env A=1 ",
      "env -i ",
      "timeout -k 2 5 ",
      "sudo -u root ",
      "xargs -n 1 ",
      "/usr/bin/nice ",
    ),
    program: gen.constantFrom("git", '"git"', "npm", "gh", "rm", "env", "timeout 5"),
    args,
    gap: gen.constantFrom(" ", " ", "  ", "\t", " > mid "),
    tail: gen.constantFrom("", "", " > out", " 2>&1", ">out"),
  })
  .map((c) => c.lead + c.wrapper + [c.program, ...c.args].join(c.gap) + c.tail)
const powershell = gen
  .record({
    program: gen.constantFrom("git", "& 'git'", "npm", "gh", "Remove-Item", "sudo git", "?", "[IO.File]::Delete('x')"),
    args,
    gap: gen.constantFrom(" ", " ", "  ", "\t", " `\n "),
  })
  .map((c) => (c.program.endsWith(")") ? c.program : [c.program, ...c.args].join(c.gap)))

propTest(
  "a saved shell pattern matches its own command and grants no more than the legacy prefix",
  { seed: 20261230, maxRuns: 500 },
  property(
    gen.oneOf(
      gen.tuple(gen.constantFrom("bash", "zsh"), gen.array(posix, { minLength: 1, maxLength: 3 })),
      gen.tuple(gen.constant("pwsh"), gen.array(powershell, { minLength: 1, maxLength: 3 })),
    ),
    ([shell, parts]) => {
      const command = parts.join("; ")
      const parsed = Effect.runSync(Effect.result(ShellParse.scan(command, shell, "/workspace")))
      const scanned = shell === "pwsh" ? ShellScan.scanPowerShell(command) : ShellScan.scan(command, shell)
      if (Result.isFailure(parsed) || scanned.kind !== "scanned") return
      for (const { resource, save } of parsed.success.commands) {
        if (save === undefined) continue
        expect(Wildcard.match(resource, save), `${resource} => ${save}`).toBe(true)
        const stem = save.endsWith("*") ? save.slice(0, -1) : save
        expect(stem).not.toMatch(/[*?]/)
        expect(stem).not.toMatch(/(?:^|\s)(?:FOO|A)=/)
        if (shell !== "pwsh" && save.endsWith("*") && /^(?:env|timeout|sudo|xargs|\/usr\/bin\/nice) /.test(save))
          expect(stem).not.toMatch(/\$V\s*$/)
        const item = scanned.commands.find((candidate) => candidate.resource === resource)
        if (!item || item.redirectPrefixEnd !== undefined) continue
        const before = legacy(item.rawWords.slice(0, item.redirectWordCount))
        // Where the legacy prefix missed its own command, the new one deliberately covers it.
        if (!Wildcard.match(resource, before)) continue
        for (const probe of [resource, stem.trimEnd(), `${stem}other args`, `${resource} --more`])
          if (Wildcard.match(probe, save)) expect(Wildcard.match(probe, before), `${before} => ${save}`).toBe(true)
      }
    },
  ),
)
