export * as ShellSpellings from "./spellings.js"

import type { Permission } from "@opencode/schema/permission"
import path from "path"
import { PermissionPolicy } from "../permission/policy.js"
import { Wildcard } from "../util/wildcard.js"
import { ShellScan } from "./scan.js"
import { ShellSelect } from "./select.js"

// Programs that run the command after their options. Each lists the options that take a value: short letters, then
// long names.
const WRAPPERS = new Map([
  ["builtin", ""],
  ["command", ""],
  ["doas", "aCu"],
  ["env", "uCP --unset --chdir"],
  ["exec", "a"],
  ["gtimeout", "ks --kill-after --signal"],
  ["nice", "n --adjustment"],
  ["nohup", ""],
  ["setsid", ""],
  [
    "sudo",
    "ugCDhprtRTU --user --group --chdir --chroot --close-from --host --prompt --role --type --other-user --command-timeout",
  ],
  ["time", "fo --format --output"],
  ["timeout", "ks --kill-after --signal"],
  ["xargs", "adEIJLnPRSs --arg-file --delimiter --max-args --max-procs --max-chars --process-slot-var"],
])

// Whether the option's value is the next word: `--user root` and `-nu root`, but not `-uroot`.
function takesNext(option: string, valued: string) {
  const [short, ...long] = valued.split(" ")
  if (option.startsWith("--")) return long.includes(option)
  const at = [...option.slice(1)].findIndex((letter) => short.includes(letter))
  return at >= 0 && at === option.length - 2
}

/** Equivalent spellings, one group for the command itself and one for each command a wrapper in it runs. */
type Spellings = readonly (readonly string[])[]

/**
 * Other ways to write `resource`: without leading assignments, redirects, quotes or extra spaces, with the program's
 * bare name, and without wrappers. `FOO=1 timeout 5 /usr/bin/git push` gives `timeout 5 /usr/bin/git push`, then
 * `/usr/bin/git push` and `git push` together.
 */
export function of(resource: string, shell = "sh"): Spellings {
  const powershell = ShellSelect.ps(shell)
  const dialect = ShellSelect.name(shell)
  const scanned = powershell
    ? ShellScan.scanPowerShell(resource)
    : ShellScan.scan(resource, dialect === "bash" || dialect === "zsh" ? dialect : "posix")
  const command = scanned.kind === "scanned" ? scanned.commands[0] : undefined
  if (!command || command.redirectPrefixEnd !== undefined) return []
  const groups: string[][] = []
  let start = 0
  while (start < command.words.length) {
    const words = command.words.slice(start)
    const raw = command.rawWords.slice(start)
    const name = powershell ? path.win32.basename(words[0]).replace(/\.exe$/i, "") : path.posix.basename(words[0])
    const forms = new Set([
      words.join(" "),
      raw.join(" "),
      ...(name ? [[name, ...words.slice(1)].join(" "), [name, ...raw.slice(1)].join(" ")] : []),
    ])
    forms.delete(resource)
    if (forms.size > 0) groups.push([...forms])
    const key = powershell ? name.toLowerCase() : name
    const valued = WRAPPERS.get(key)
    // `command -v git` only looks git up.
    if (valued === undefined || (key === "command" && /^-p*[vV]/.test(words[1] ?? ""))) break
    let index = 1
    while (index < words.length) {
      const word = words[index]
      if (word === "--") {
        index++
        break
      }
      if (word.startsWith("-") && takesNext(word, valued)) index += 2
      else if (word.startsWith("-") || /^[A-Za-z_]\w*=/.test(word)) index++
      else break
    }
    start += key === "timeout" || key === "gtimeout" ? index + 1 : index
  }
  return groups
}

const RANK = { allow: 0, ask: 1, deny: 2 }

function stricter(left: Permission.Effect, right: Permission.Effect) {
  return RANK[right] > RANK[left] ? right : left
}

/**
 * The strictest effect `rules` give the other spellings of `resource`. Only rules after the one deciding `resource`
 * count. Each group takes the last of them matching any of its spellings, so an allow exception after a deny holds.
 */
function restriction(rules: Permission.Ruleset, resource: string, spellings: Spellings) {
  if (spellings.length === 0) return "allow"
  const later = rules.slice(rules.findLastIndex((rule) => Wildcard.match(resource, rule.resource)) + 1)
  if (later.every((rule) => rule.effect === "allow")) return "allow"
  return spellings.reduce<Permission.Effect>(
    (effect, group) =>
      stricter(
        effect,
        later.findLast((rule) => group.some((spelling) => Wildcard.match(spelling, rule.resource)))?.effect ?? "allow",
      ),
    "allow",
  )
}

/** What was layered on the base policy: saved approvals that settle an ask, or rules for unattended work. */
export interface Layer {
  readonly approvals?: PermissionPolicy.Policy
  readonly unattended?: Permission.Ruleset
}

/** Judges shell resources so their other spellings can tighten, never loosen, an outcome. */
export function judge(base: PermissionPolicy.Policy, resources: readonly string[], shell: string, managed: boolean) {
  if (resources.length === 0) return undefined
  if (!managed && PermissionPolicy.scopedRules(base, "shell").every((rule) => rule.effect === "allow")) return undefined
  const found = new Map(resources.map((resource) => [resource, of(resource, shell)]))
  const spellings = (resource: string): Spellings => found.get(resource) ?? []
  const rules = PermissionPolicy.relevant(base, "shell")
  const restrict = (ordered: Permission.Ruleset) =>
    resources.map((resource) => restriction(ordered, resource, spellings(resource)))
  const restricted = restrict(rules)
  return {
    spellings,
    evaluate(policy: PermissionPolicy.Policy, layer: Layer = {}) {
      const extra = layer.unattended
        ? restrict([...rules, ...PermissionPolicy.relevant(PermissionPolicy.fromRules(layer.unattended), "shell")])
        : restricted
      if (extra.every((effect) => effect === "allow")) return PermissionPolicy.evaluateAll(policy, "shell", resources)
      return resources.reduce<Permission.Effect>((effect, resource, index) => {
        const raw = PermissionPolicy.evaluate(policy, "shell", resource).effect
        const approved =
          extra[index] === "ask" &&
          layer.approvals !== undefined &&
          PermissionPolicy.evaluate(layer.approvals, "shell", resource).effect === "allow"
        return stricter(effect, approved ? raw : stricter(raw, extra[index]))
      }, "allow")
    },
  }
}
