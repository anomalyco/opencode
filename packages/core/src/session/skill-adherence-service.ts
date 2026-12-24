export * as SessionSkillAdherenceService from "./skill-adherence-service.js"

import { and, asc, eq, sql } from "drizzle-orm"
import { Context, Effect, Layer, Option, Schema } from "effect"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import type { Agent } from "@opencode/schema/agent"
import type { Session } from "@opencode/schema/session"
import { Bus } from "../bus.js"
import { Database } from "../database/database.js"
import { Permission } from "../permission.js"
import { optional } from "../schema.js"
import { Skill } from "../skill.js"
import { SessionEvent } from "./event.js"
import { SessionMessageTable } from "./sql.js"
import { SessionSkillAdherence as A } from "./skill-adherence.js"

/**
 * Why: publishes retained skills as durable synthetic
 * messages after compaction, using the same mechanism as `SessionInstructions`. Runtime opt-outs
 * live in synthetic control messages with `metadata.skillAdherence` - session-local, revert-safe,
 * no new event type, no migration, no inheritance into children and no extra prompt tokens.
 */
export interface Interface {
  readonly afterCompaction: (input: {
    readonly sessionID: Session.Info["id"]
    readonly agent: Agent.Info
    readonly session: Session.Info
    readonly compactionSeq: number
    readonly settings: A.Settings
    readonly ceiling: number
    readonly baseTokens: number
    readonly native: boolean
  }) => Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionSkillAdherence") {}

const Exclusion = Schema.Struct({
  kind: Schema.Literals(["exclude", "include"]),
  skill: Schema.String,
})
const ReinjectMeta = Schema.Struct({
  kind: Schema.Literal("reinject"),
  skill: Schema.String,
  name: Schema.String,
  compactionSeq: Schema.Number,
})
// WHY: `session_message.data` stores the message payload without its `type` column (see `SessionMessageData` in sql.ts).
const SkillRow = Schema.Struct({ skill: Schema.String, name: Schema.String, text: Schema.String })
const UserRow = Schema.Struct({
  skills: Schema.Array(
    Schema.Struct({ id: Schema.String, name: Schema.String, text: Schema.String.pipe(optional) }),
  ).pipe(optional),
})
const SyntheticRow = Schema.Struct({
  text: Schema.String,
  metadata: Schema.Struct({ skillAdherence: ReinjectMeta }).pipe(optional),
})
// WHY (K03): an epoch with only a notice (native/halt) must replay-idempotently too,
// not just epochs with reinject rows.
const EpochMeta = Schema.Struct({ kind: Schema.String, compactionSeq: Schema.Number })

const decode = <S extends Schema.Codec<unknown, unknown, never, never>>(schema: S, value: unknown) =>
  Option.getOrUndefined(Schema.decodeUnknownOption(schema, { errors: "all", onExcessProperty: "ignore" })(value))

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const db = (yield* Database.Service).db
    const skills = yield* Skill.Service

    /** WHY: last control message per skill wins, so re-enabling clears a prior opt-out. */
    const exclusions = Effect.fnUntraced(function* (sessionID: Session.Info["id"]) {
      const found = yield* db
        .select()
        .from(SessionMessageTable)
        .where(
          and(
            eq(SessionMessageTable.session_id, sessionID),
            eq(SessionMessageTable.type, "synthetic"),
            sql`json_extract(${SessionMessageTable.data}, '$.metadata.skillAdherence.kind') in ('exclude', 'include')`,
          ),
        )
        .orderBy(asc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie)
      const result = new Map<string, boolean>()
      for (const row of found) {
        const control = decode(Exclusion, row.data.metadata?.skillAdherence)
        if (control) result.set(control.skill, control.kind === "exclude")
      }
      return result
    })

    /** WHY (§03.5): both durable activation paths (skill messages and user mentions) plus prior injections. */
    const loadedSkills = Effect.fnUntraced(function* (sessionID: Session.Info["id"]) {
      const found = yield* db
        .select()
        .from(SessionMessageTable)
        .where(
          and(
            eq(SessionMessageTable.session_id, sessionID),
            sql`${SessionMessageTable.type} in ('skill', 'user', 'synthetic')`,
          ),
        )
        .orderBy(asc(SessionMessageTable.seq))
        .all()
        .pipe(Effect.orDie)
      const byID = new Map<string, A.LoadedSkill>()
      for (const row of found) {
        if (row.type === "skill") {
          const data = decode(SkillRow, row.data)
          if (data) byID.set(data.skill, { id: data.skill, name: data.name, text: data.text })
        } else if (row.type === "user") {
          const data = decode(UserRow, row.data)
          for (const item of data?.skills ?? []) {
            if (item.text !== undefined) byID.set(item.id, { id: item.id, name: item.name, text: item.text })
          }
        } else {
          const data = decode(SyntheticRow, row.data)
          const meta = data?.metadata?.skillAdherence
          if (meta && data) {
            const prefix = `${A.WRAPPER}\n\n`
            const text = data.text.startsWith(prefix) ? data.text.slice(prefix.length) : data.text
            byID.set(meta.skill, { id: meta.skill, name: meta.name, text })
          }
        }
      }
      return [...byID.values()]
    })

    const injectedFor = Effect.fnUntraced(function* (sessionID: Session.Info["id"], compactionSeq: number) {
      const found = yield* db
        .select()
        .from(SessionMessageTable)
        .where(
          and(
            eq(SessionMessageTable.session_id, sessionID),
            eq(SessionMessageTable.type, "synthetic"),
            sql`json_extract(${SessionMessageTable.data}, '$.metadata.skillAdherence.compactionSeq') = ${compactionSeq}`,
          ),
        )
        .all()
        .pipe(Effect.orDie)
      return found.some((row) => decode(EpochMeta, row.data.metadata?.skillAdherence)?.compactionSeq === compactionSeq)
    })

    const publish = (sessionID: Session.Info["id"], text: string, metadata: Record<string, unknown>, description?: string) =>
      bus.publish(SessionEvent.Synthetic, { sessionID, text, ...(description ? { description } : {}), metadata })

    return Service.of({
      afterCompaction: Effect.fn("SessionSkillAdherence.afterCompaction")(function* (input) {
        const { sessionID, agent, session, compactionSeq, settings, ceiling, baseTokens, native } = input
        if (settings.mode === "off" || !A.agentEnabled(settings, agent)) return
        // WHY (§05.7): replaying the same compaction event must never inject twice.
        if (yield* injectedFor(sessionID, compactionSeq)) return

        const known = A.validateInclude(settings, (yield* skills.list()).map((s) => s.id))
        if (!known.ok) {
          // WHY (§04 C3): an unknown include ID is a visible config error, not silent skill loss.
          yield* Effect.logError("unknown skill in compaction.skills configuration", {
            path: known.path,
            unknown: known.unknown,
          })
          return
        }
        const excluded = new Set(
          [...(yield* exclusions(sessionID))].filter(([, value]) => value).map(([id]) => id),
        )
        const loaded = yield* loadedSkills(sessionID)
        const selected = A.candidates(settings, loaded, excluded)

        if (native) {
          // WHY (§03.7/K03): Paper 2 limits re-injection to summary compaction; native
          // windows are provider-owned. The hint states that factually instead of the
          // generic ceiling STOP (which would misdescribe an empty skill list).
          const names = selected.map((s) => s.name)
          yield* publish(
            sessionID,
            [
              "Skill adherence after compaction:",
              `Skills: ${names.join(", ") || "(none)"}`,
              "Native compaction is provider-managed; the provider replaced the context window.",
              "No skills were re-injected.",
            ].join("\n"),
            { skillAdherence: { kind: "notice", compactionSeq } },
            "Skill adherence",
          )
          return
        }

        if (selected.length === 0) return

        const measurement = A.measure(selected, baseTokens, ceiling, settings.warn)
        const names = selected.map((s) => s.name)
        if (!measurement.inject) {
          // WHY (§03.6): halt is visible to the model so it can call `question`; without permission, fail closed.
          const policy = Permission.Policy.fromRules(agent.permissions, session.permissions ?? [])
          const questionAllowed = Permission.Policy.evaluate(policy, "question", "*").effect !== "deny"
          const outcome = A.haltOutcome(questionAllowed)
          const text = [
            A.notice(measurement, names),
            outcome === "question"
              ? "Call the question tool with multiple: true and the skill names listed above so the user can choose which skills to keep."
              : "The question tool is not permitted for this agent; no skills were re-injected.",
          ].join("\n")
          yield* publish(sessionID, text, { skillAdherence: { kind: "notice", compactionSeq } }, "Skill adherence")
          return
        }

        // WHY (§03.2): one durable synthetic per skill, carrying the full body under the baseline wrapper.
        for (const skill of selected) {
          yield* publish(
            sessionID,
            A.wrap(skill),
            { skillAdherence: { kind: "reinject", skill: skill.id, name: skill.name, compactionSeq } },
          )
        }
        yield* publish(
          sessionID,
          A.notice(measurement, names),
          { skillAdherence: { kind: "notice", compactionSeq } },
          "Skill adherence",
        )
      }),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Bus.node, Database.node, Skill.node],
})
