export * as CodeModePropose from "./propose.js"

import { ToolFailure } from "@opencode/ai/effect"
import { Extension, Host } from "@opencode/codemode"
import { Context, Effect, Option, Result, Schema } from "effect"
import { Environment } from "../environment/index.js"
import type { Flag } from "../flag.js"
import { Form } from "../form.js"
import { Permission } from "../permission.js"
import { Propose } from "../propose.js"
import { ShellParse } from "../shell/parse.js"
import { ShellSelect } from "../shell/select.js"
import { CodeModeExecution } from "./execution.js"
import type { ProposeMacro } from "./propose-macro.js"

/** The most tool calls one approval lets its block make, since nothing else stops a loop of approved calls. */
export const CALL_BUDGET = 100

/** What the user approved for one run of a block. Saved with a suspended run, so its token stays the same on resume. */
export const Approval = Schema.Struct({
  token: Schema.String,
  blockID: Schema.String,
  /** The tools the block may call, by the path a program calls them at. */
  paths: Schema.Array(Schema.String),
  /** The permission rules each of those calls gets for itself. */
  rules: Permission.Ruleset,
  /** How many calls the block may still make. */
  remaining: Schema.Number,
  data: Schema.Record(Schema.String, Propose.Value),
  /** Whether the block may still run: false once it returned or threw. */
  active: Schema.Boolean,
  /** What the user changed, for the model. */
  note: Schema.optionalKey(Schema.String),
})
export interface Approval extends Schema.Schema.Type<typeof Approval> {}

/** A run's approvals, by the key of the `approve` call each settled. */
export const makeApprovals = (saved: Readonly<Record<string, Approval>> = {}) => {
  const settled = new Map(Object.entries(saved))
  const live = new Map(
    Array.from(settled).flatMap(([key, approval]) => (approval.active ? [[approval.token, key] as const] : [])),
  )
  const find = (token: string) => {
    const key = live.get(token)
    const approval = key === undefined ? undefined : settled.get(key)
    return key === undefined || approval === undefined ? undefined : { key, approval }
  }
  return {
    get: (key: string) => settled.get(key),
    settle: (key: string, approval: Approval) => {
      settled.set(key, approval)
      live.set(approval.token, key)
    },
    /** Counts a block's call to `path` and gives the rules for that call alone, or says why it can't run. */
    admit: (token: string, path: string): Result.Result<Permission.Ruleset, string> => {
      const found = find(token)
      if (!found) return Result.fail(`tools.${path} can't run: its propose block has already ended.`)
      if (!found.approval.paths.includes(path))
        return Result.fail(`tools.${path} is not one of the tools this propose block was approved for.`)
      if (found.approval.remaining <= 0)
        return Result.fail(
          `This propose block exceeded its limit of ${CALL_BUDGET} tool calls for one approval. Propose the rest separately.`,
        )
      settled.set(found.key, { ...found.approval, remaining: found.approval.remaining - 1 })
      return Result.succeed(found.approval.rules)
    },
    /** The rules of a call admitted before: none once its block ended. */
    rules: (token: string): Permission.Ruleset => find(token)?.approval.rules ?? [],
    /** Ends a block's rights. Safe to repeat. */
    end: (token: string) => {
      const found = find(token)
      if (found) settled.set(found.key, { ...found.approval, active: false })
      live.delete(token)
    },
    /** Ends every block's rights with the run, leaving what a suspend saves as it was. */
    revoke: () => live.clear(),
    state: () => Object.fromEntries(settled),
    notes: () =>
      Array.from(settled.values()).flatMap((approval) => (approval.note === undefined ? [] : [approval.note])),
    /** The engine names a block's calls by their token in some errors. */
    redact: (text: string) =>
      Array.from(settled.values()).reduce(
        (text, approval) => text.replaceAll(`__scoped.${approval.token}.`, "tools."),
        text,
      ),
  }
}

/** What `propose` needs of the run it is called in. */
export interface Run {
  readonly forms: Form.Interface
  readonly flags: Flag.Interface
  readonly approvals: ReturnType<typeof makeApprovals>
  /** The cards still waiting for the user, which a run that ends without its program running has to remove. */
  readonly cards: Set<Form.ID>
  /** The offered tool at a path, and the permission it asks for first. */
  readonly resolve: (path: string) => { readonly path: string; readonly action: string } | undefined
  /** Ends the whole call as a declined permission does. The program never sees it. */
  readonly stop: (defect: Permission.DeclinedError) => Effect.Effect<never>
}

export const Current = Context.Reference<Run | undefined>("@opencode/CodeModePropose", {
  defaultValue: () => undefined,
})

const Descriptor = Schema.Struct({
  id: Schema.String,
  tools: Schema.Array(Schema.String),
  sh: Schema.Array(Schema.Array(Schema.String)),
  source: Schema.String,
  line: Schema.Number,
}) satisfies Schema.Schema<ProposeMacro.Descriptor>
const decodeDescriptor = Schema.decodeUnknownEffect(Descriptor)
const decodeSpec = Schema.decodeUnknownEffect(Propose.Input)

// Saved in Code Mode snapshots: any change must bump `RUN_STATE_FORMAT` (tool.ts). The rules are saved with the actions
// the card showed, so an approval never gives more than the user saw.
const Saved = Schema.Struct({
  formID: Form.ID,
  spec: Propose.Input,
  fields: Form.Fields,
  paths: Schema.Array(Schema.String),
  rules: Permission.Ruleset,
  actions: Schema.Array(Propose.Action),
})
type Saved = typeof Saved.Type
const decodeSaved = Schema.decodeUnknownEffect(Saved)

const current = Effect.flatMap(Current, (run) =>
  run === undefined ? Effect.fail(new ToolFailure({ message: "propose is not available here." })) : Effect.succeed(run),
)

/**
 * The host half of `propose(spec, block)`, which only the code ProposeMacro writes can name: `approve` shows the card
 * and gives the approved data with a token for the block's calls, and `end` takes the token back.
 */
export const extension = Extension.make({
  name: "propose",
  globals: {
    __propose: {
      approve: Host.durableFn<Schema.Json, Permission.Service | CodeModeExecution.Service>({
        start: (args, call) =>
          Effect.gen(function* () {
            const run = yield* current
            const context = yield* CodeModeExecution.Service
            const permission = yield* Permission.Service
            if (!(yield* run.flags.enabled("propose")))
              return yield* new ToolFailure({ message: "propose(spec, block) is not enabled here." })
            if (context.automation !== undefined)
              return yield* new ToolFailure({ message: "Nobody can approve a proposal while an automation runs" })
            // Only a deny matters: the card is the question an `ask` rule would put.
            yield* permission
              .assertNotDenied({ action: "propose", resources: ["*"], ...Permission.invocation(context) })
              .pipe(Effect.mapError((error) => new ToolFailure({ message: "Permission denied: propose", error })))
            const descriptor = yield* decodeDescriptor(args[0]).pipe(Effect.orDie)
            const spec = yield* decodeSpec(args[1]).pipe(
              Effect.mapError((error) => new ToolFailure({ message: `Invalid proposal: ${error.message}` })),
            )
            const invalid = Propose.validate(spec)
            if (invalid) return yield* new ToolFailure({ message: `Invalid proposal: ${invalid}` })
            const saved: Saved = {
              formID: Form.ID.create(),
              spec,
              fields: Propose.toFormFields(spec),
              ...(yield* plan(run, descriptor)),
            }
            return yield* show(run, descriptor, saved).pipe(
              Effect.as(Schema.encodeSync(Saved)(saved)),
              // The engine cancels only a call whose start returned.
              Effect.onInterrupt(() => (call.suspending() ? Effect.void : discard(run, saved.formID))),
            )
          }),
        wait: (data, call) =>
          Effect.gen(function* () {
            const run = yield* current
            // Approved before a suspend that landed before the program took the result: never ask twice.
            const known = run.approvals.get(call.key)
            if (known) return { token: known.token, data: known.data }
            const saved = yield* decodeSaved(data).pipe(
              Effect.mapError(() => new ToolFailure({ message: "The saved proposal can't be read." })),
            )
            const descriptor = yield* decodeDescriptor(call.args[0]).pipe(Effect.orDie)
            return yield* Effect.uninterruptibleMask((restore) =>
              Effect.gen(function* () {
                const state = yield* restore(
                  run.forms.wait(saved.formID).pipe(
                    // Forms live in memory, so a script resumed after a server handoff shows its card again.
                    Effect.catchTag("Form.NotFoundError", () =>
                      show(run, descriptor, saved).pipe(
                        Effect.andThen(run.forms.wait(saved.formID).pipe(Effect.orDie)),
                      ),
                    ),
                  ),
                )
                run.cards.delete(saved.formID)
                if (state.status === "cancelled" && state.message !== undefined)
                  return yield* new ToolFailure({ message: state.message })
                if (state.status === "cancelled") return yield* restore(run.stop(new Permission.DeclinedError()))
                const { data: approved, note } = Propose.apply(saved.spec, saved.fields, state.answer)
                const token = Buffer.from(crypto.getRandomValues(new Uint8Array(16))).toString("hex")
                run.approvals.settle(call.key, {
                  token,
                  blockID: descriptor.id,
                  paths: saved.paths,
                  rules: saved.rules,
                  remaining: CALL_BUDGET,
                  data: approved,
                  active: true,
                  ...(note === undefined ? {} : { note }),
                })
                return { token, data: approved }
              }),
            )
          }),
        cancel: (data) =>
          Effect.gen(function* () {
            const run = yield* Current
            const saved = Option.getOrUndefined(Schema.decodeUnknownOption(Saved)(data))
            if (run && saved) yield* discard(run, saved.formID)
          }),
      }),
      end: Host.fn(
        (args) =>
          Effect.map(Current, (run) => {
            if (typeof args[0] === "string") run?.approvals.end(args[0])
          }),
        { type: "async", idempotent: true },
      ),
    },
  },
})

const discard = (run: Run, id: Form.ID) =>
  run.forms.cancel(id).pipe(
    Effect.ignore,
    Effect.tap(() => Effect.sync(() => void run.cards.delete(id))),
  )

const show = Effect.fnUntraced(function* (run: Run, descriptor: ProposeMacro.Descriptor, saved: Saved) {
  const context = yield* CodeModeExecution.Service
  const message = Propose.plainMessage(saved.spec, { actions: saved.actions, source: descriptor.source })
  run.cards.add(saved.formID)
  yield* run.forms
    .create({
      id: saved.formID,
      sessionID: context.sessionID,
      title: saved.spec.title,
      metadata: {
        kind: "propose",
        tool: { messageID: context.messageID, id: context.id },
        block: { source: descriptor.source, line: descriptor.line },
        actions: saved.actions,
        ...(message === "" ? {} : { message, plainFallback: true }),
      },
      fields: saved.fields,
    })
    .pipe(
      Effect.tapError(() => Effect.sync(() => run.cards.delete(saved.formID))),
      Effect.mapError((error) => new ToolFailure({ message: `Invalid proposal: ${error.message}`, error })),
    )
})

/** What the block may call, what each call's permission will do once approved, and the rules that make it so. */
const plan = Effect.fnUntraced(function* (run: Run, descriptor: ProposeMacro.Descriptor) {
  const context = yield* CodeModeExecution.Service
  const permission = yield* Permission.Service
  const tools = new Map<string, string>()
  for (const path of descriptor.tools) {
    const tool = run.resolve(path)
    if (!tool)
      return yield* new ToolFailure({
        message: `The block calls tools.${path}, which is not available. Use search to find available tools.`,
      })
    tools.set(tool.path, tool.action)
  }
  const preview = (action: string, resources?: ReadonlyArray<string>) =>
    permission.preview({ sessionID: context.sessionID, agent: context.agent, action, resources }).pipe(
      Effect.mapError((error) => new ToolFailure({ message: "The session's permissions can't be read.", error })),
      Effect.map((effect) => ({ effect, ...(effect === "asks" ? { note: "needs approval per call by policy" } : {}) })),
    )
  const actions = yield* Effect.forEach(Array.from(tools), ([tool, action]) =>
    Effect.gen(function* () {
      if (action !== "shell") return [{ tool, action, ...(yield* preview(action)) }]
      const templates = yield* shellPatterns(descriptor.sh)
      const patterns = yield* Effect.forEach(new Set(templates.flatMap((template) => template ?? [])), (resource) =>
        Effect.map(preview(action, [resource]), (result) => ({ resource, ...result })),
      )
      const grouped = (["granted", "allowed", "asks", "denied"] as const).flatMap((effect): Propose.Action[] => {
        const group = patterns.filter((item) => item.effect === effect)
        if (group.length === 0) return []
        const note = group[0].note
        return [
          {
            tool,
            action,
            resources: group.map((item) => item.resource),
            effect,
            ...(note === undefined ? {} : { note }),
          },
        ]
      })
      // A command written without `sh`, or whose program is a value, is only known when it runs.
      if (templates.length > 0 && !templates.includes(undefined)) return grouped
      const other = yield* preview(action)
      return [
        ...grouped,
        other.effect === "granted"
          ? { tool, action, effect: "asks" as const, note: "dynamic command" }
          : { tool, action, ...other },
      ]
    }),
  )
  return {
    paths: Array.from(tools.keys()),
    actions: actions.flat(),
    rules: actions
      .flat()
      .flatMap((item) =>
        item.effect === "granted"
          ? (item.resources ?? ["*"]).map((resource) => ({ action: item.action, resource, effect: "allow" as const }))
          : [],
      ),
  }
})

// Mirrors the `sh` tag, which quotes for the same shell the shell tool runs.
const sessionShell = Effect.gen(function* () {
  const environment = yield* Effect.serviceOption(Environment.Service)
  if (Option.isSome(environment) && environment.value.shell !== undefined) return environment.value.shell
  const select = yield* Effect.serviceOption(ShellSelect.Service)
  if (Option.isSome(select)) return yield* select.value.resolve({ priority: "compat" })
  return ShellSelect.resolve({ priority: "compat" })
})

/**
 * The permission resources each `sh` template's commands will have, a value standing for anything that follows it.
 * Undefined for a template that can't be told in advance. The shell tool still checks every subcommand of the real
 * command against these patterns, so a wrong one costs a prompt and gives no other command.
 */
const shellPatterns = Effect.fnUntraced(function* (templates: ProposeMacro.Descriptor["sh"]) {
  const shell = yield* sessionShell
  // The `sh` tag supports neither.
  if (["cmd", "nu"].includes(ShellSelect.name(shell))) return templates.map(() => undefined)
  const powershell = ShellSelect.ps(shell)
  return yield* Effect.forEach(templates, (template) =>
    // Only the commands are used, so the directory `cd` arguments resolve against does not matter.
    ShellParse.scan(
      template.map((literal, index) => (index === 0 ? literal : `__OC_ARG_${index - 1}__${literal}`)).join(""),
      shell,
      "/",
      { home: null },
    ).pipe(
      Effect.map((scanned) => {
        const patterns = scanned.commands.map((command) => shellPattern(command, powershell))
        return patterns.every((pattern) => pattern !== undefined) ? patterns : undefined
      }),
      Effect.catchTag("ShellParse.OpaqueError", () => Effect.succeed(undefined)),
    ),
  )
})

// Programs that run what their arguments say: `sudo -u root ${x}` or `sh -c ${x}` runs whatever the value holds.
const RUNNERS = new Set([
  ".",
  "ash",
  "bash",
  "builtin",
  "busybox",
  "chroot",
  "chrt",
  "cmd",
  "command",
  "coproc",
  "csh",
  "dash",
  "doas",
  "env",
  "eval",
  "exec",
  "fish",
  "flock",
  "ionice",
  "ksh",
  "nice",
  "nohup",
  "nu",
  "parallel",
  "powershell",
  "pwsh",
  "runuser",
  "setsid",
  "sh",
  "source",
  "stdbuf",
  "su",
  "sudo",
  "taskset",
  "tcsh",
  "time",
  "timeout",
  "unshare",
  "watch",
  "xargs",
  "zsh",
])

function shellPattern(command: ShellParse.Result["commands"][number], powershell: boolean) {
  const index = command.resource.indexOf("__OC_ARG_")
  const literal = index === -1 ? command.resource : command.resource.slice(0, index)
  // Rules have no escape for these, so the rule would allow more than the block says.
  if (/[*?]/.test(literal)) return undefined
  if (index === -1) return literal
  // The value must come after the program's name, which `save` starts with whatever assignments or redirects precede it.
  const program = command.save.split(/\s/)[0]
  if (!literal.split(/\s+/).slice(0, -1).includes(program)) return undefined
  // A quoted, escaped, or expanded name does not say which program it is.
  if ((powershell ? /["'`$]/ : /["'`$\\]/).test(program)) return undefined
  const name = program
    .replace(powershell ? /^.*[/\\]/ : /^.*\//, "")
    .toLowerCase()
    .replace(/\.exe$/, "")
  if (RUNNERS.has(name)) return undefined
  return `${literal}*`
}
