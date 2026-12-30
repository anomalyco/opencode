export * as ShellSpellings from "./spellings.js"

import type { Permission } from "@opencode/schema/permission"
import path from "path"
import { PermissionPolicy } from "../permission/policy.js"
import { Wildcard } from "../util/wildcard.js"
import { ShellScan } from "./scan.js"
import { ShellSelect } from "./select.js"

// Programs that run the command after their options, each with the options that take the next word as their value.
const WRAPPERS = new Map<string, readonly string[]>([
  ["builtin", []],
  ["command", []],
  ["doas", ["-a", "-C", "-u"]],
  ["env", ["-u", "-C", "-P", "--unset", "--chdir"]],
  ["exec", ["-a"]],
  ["gtimeout", ["-k", "-s", "--kill-after", "--signal"]],
  ["nice", ["-n", "--adjustment"]],
  ["nohup", []],
  ["setsid", []],
  ["sudo", ["-u", "-g", "-C", "-D", "-h", "-p", "-r", "-t", "-R", "-T", "-U", "--user", "--group", "--chdir"]],
  ["time", ["-f", "-o", "--format", "--output"]],
  ["timeout", ["-k", "-s", "--kill-after", "--signal"]],
  ["xargs", ["-a", "-d", "-E", "-I", "-J", "-L", "-n", "-P", "-R", "-S", "-s"]],
])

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
    if (!valued || (key === "command" && /^-p*[vV]/.test(words[1] ?? ""))) break
    let index = 1
    while (index < words.length) {
      const word = words[index]
      if (word === "--") {
        index++
        break
      }
      if (valued.includes(word)) index += 2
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
  return {
    spellings,
    evaluate(policy: PermissionPolicy.Policy, layer: Layer = {}) {
      const ordered = layer.unattended
        ? [...rules, ...PermissionPolicy.relevant(PermissionPolicy.fromRules(layer.unattended), "shell")]
        : rules
      return resources.reduce<Permission.Effect>((effect, resource) => {
        const extra = restriction(ordered, resource, spellings(resource))
        const approved =
          extra === "ask" &&
          layer.approvals !== undefined &&
          PermissionPolicy.evaluate(layer.approvals, "shell", resource).effect === "allow"
        const raw = PermissionPolicy.evaluate(policy, "shell", resource).effect
        return stricter(effect, approved ? raw : stricter(raw, extra))
      }, "allow")
    },
  }
}
