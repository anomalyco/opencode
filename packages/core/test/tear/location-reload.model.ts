/**
 * Location reload vs. in-flight permission checks: the model.
 *
 * POST /api/location/reload evicts every cached Location, shuts each one down
 * (Permission.close included), and rebuilds it. A running step still borrows the
 * old graph until its next boundary, and it can start new checks in the meantime
 * (the next tool call of a Code Mode script, a pending approval prompt). Those
 * checks are not what the reload was about, so a reload must not fail them: an
 * allowed check still succeeds, and a pending ask stays pending until the user
 * replies on the rebuilt Location.
 *
 * This file is pure: the host and the app it drives live in location-reload.host.ts.
 *
 * Run: bunx tear test packages/core/test/tear/location-reload.model.ts --runs 20
 */
import { all, choice, model, satisfies, type Choice } from "@anomaly/tear/mbt"

/** A user's answer to a pending ask. */
export type Reply = "once" | "reject"

export type Action =
  | { op: "borrow" }
  | { op: "release" }
  | { op: "checkBorrowed" }
  | { op: "checkCurrent" }
  | { op: "askBorrowed"; id: string }
  | { op: "askCurrent"; id: string }
  | { op: "reply"; reply: Reply }
  | { op: "reload" }
  | { op: "invalidate" }

export type Ask = { id: string; status: "pending" | "allowed" | "declined" }

export type State = {
  /** 1 while a running call holds the graph it started on. */
  borrows: number
  /** The last permission check that asked the user, and how it is expected to end. */
  ask: Ask | null
  nextAsk: number
}

export type Obs = {
  ok: boolean
  detail?: string
  borrows?: number
  id?: string
  status?: "pending" | "not-registered"
  replied?: "ok" | "not-found" | "no-ask"
  outcome?: "ok" | "declined" | "failed" | "pending"
  /** The last started check, as the reload left it. */
  ask?: "pending" | "ok" | "declined" | "failed" | "none"
}

export const locationReload = model<State, Action, Obs>({
  id: "location-reload-permissions",
  description: "a Location reload keeps a running call's allowed checks and pending asks alive",
  maxSteps: 12,
  initial: (): State => ({ borrows: 0, ask: null, nextAsk: 1 }),

  choices(state): Choice<Action>[] {
    const out: Choice<Action>[] = []
    if (state.borrows === 0) out.push(choice({ op: "borrow" }, 2))
    else out.push(choice({ op: "release" }), choice({ op: "checkBorrowed" }, 3))
    out.push(choice({ op: "checkCurrent" }, 2))
    if (state.ask?.status === "pending") {
      out.push(choice({ op: "reply", reply: "once" }, 3), choice({ op: "reply", reply: "reject" }))
    } else {
      out.push(choice({ op: "askCurrent", id: "per_" + state.nextAsk }, 2))
      if (state.borrows > 0) out.push(choice({ op: "askBorrowed", id: "per_" + state.nextAsk }, 3))
    }
    out.push(choice({ op: "reload" }, 3), choice({ op: "invalidate" }))
    return out
  },

  step(state, action) {
    switch (action.op) {
      case "borrow":
        return {
          next: { ...state, borrows: 1 },
          expect: satisfies<Obs>(
            "borrow-held",
            (reply) => reply.borrows === 1 || "borrowed " + reply.borrows + " graphs",
          ),
        }
      case "release":
        return {
          next: { ...state, borrows: 0 },
          expect: satisfies<Obs>("borrow-released", (reply) => reply.borrows === 0 || "still holds " + reply.borrows),
        }
      // A check the rules allow, made on the graph a running call borrowed before the reload.
      case "checkBorrowed":
        return {
          next: state,
          expect: satisfies<Obs>(
            "reload-keeps-calls",
            (reply) => reply.ok || "an allowed check failed on the borrowed graph: " + (reply.detail ?? "unknown"),
          ),
        }
      case "checkCurrent":
        return {
          next: state,
          expect: satisfies<Obs>(
            "current-check-succeeds",
            (reply) => reply.ok || "an allowed check failed on the current Location: " + (reply.detail ?? "unknown"),
          ),
        }
      case "askBorrowed":
      case "askCurrent":
        return {
          next: { ...state, nextAsk: state.nextAsk + 1, ask: { id: action.id, status: "pending" } },
          expect: satisfies<Obs>(
            "ask-stays-pending",
            (reply) => reply.status === "pending" || "the ask ended before a reply: " + (reply.detail ?? reply.status),
          ),
        }
      case "reply": {
        const declined = action.reply === "reject"
        return {
          next: state.ask ? { ...state, ask: { id: state.ask.id, status: declined ? "declined" : "allowed" } } : state,
          expect: all(
            satisfies<Obs>(
              "reply-reaches-pending-ask",
              (reply) =>
                reply.replied === "ok" ||
                "the asked check was not pending on the current Location (" + (reply.replied ?? "missing") + ")",
            ),
            satisfies<Obs>(
              "reply-settles-ask",
              (reply) =>
                reply.outcome === (declined ? "declined" : "ok") || "the ask ended " + (reply.outcome ?? "unknown"),
            ),
            satisfies<Obs>(
              "no-phantom-decline",
              (reply) => reply.outcome !== "declined" || declined || "the ask was declined without a rejecting reply",
            ),
          ),
        }
      }
      case "reload":
        return {
          next: state,
          expect: all(
            satisfies<Obs>("reload-succeeds", (reply) => reply.ok || "reload failed: " + (reply.detail ?? "unknown")),
            satisfies<Obs>(
              "reload-keeps-pending-ask",
              (reply) =>
                state.ask?.status !== "pending" ||
                reply.ask === "pending" ||
                "the pending ask ended " + (reply.ask ?? "unknown") + " at the reload, without a user reply",
            ),
          ),
        }
      case "invalidate":
        return {
          next: state,
          expect: satisfies<Obs>(
            "invalidate-succeeds",
            (reply) => reply.ok || "invalidate failed: " + (reply.detail ?? "unknown"),
          ),
        }
    }
  },
})
