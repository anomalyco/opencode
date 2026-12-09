import { isProjectId, type ProjectId } from '../kpis/projects'

/**
 * The standard project KPI event (docs/project-kpis.md). Every project tracks
 * through this one event, `project_event`, with `project` and `action`, so the
 * KPI templates in packages/internal/src/kpis can count any project the same
 * way and nobody adds an analytics enum entry per feature.
 *
 * Track a USER INTENT or an outcome (created, opened, deploy_finished), never a
 * render or a poll. Properties stay bounded: enums, booleans, small numbers.
 * Never ids, paths, emails or prompt text.
 *
 * This module is the event's shape only, safe in a browser bundle. The server
 * helper is `trackProjectEvent` in ./project-events; the browser's is
 * freebuff/web/src/lib/project-events.ts.
 */

export type ProjectEventSurface =
  'web' | 'desktop' | 'mobile' | 'cli' | 'server'

export type ProjectEventProperties = {
  /** success | failure, for an action that can fail (successRate reads it). */
  result?: 'success' | 'failure'
  /** Milliseconds the action took, for latency KPIs. */
  duration_ms?: number
} & Record<string, string | number | boolean | null | undefined>

const ACTION = /^[a-z][a-z0-9_]{0,47}$/
const KEY = /^[a-z][a-z0-9_]{0,47}$/
const RESERVED = new Set(['project', 'action', 'surface'])
const MAX_STRING = 64
const MAX_PROPERTIES = 12

/**
 * The properties a `project_event` carries, or an error naming what is wrong.
 * Both helpers (server and browser) send exactly this, so the KPI queries can
 * rely on its shape.
 */
export function buildProjectEvent(
  project: ProjectId,
  action: string,
  surface: ProjectEventSurface,
  properties: ProjectEventProperties = {},
):
  | { ok: true; properties: Record<string, string | number | boolean | null> }
  | { ok: false; error: string } {
  if (!isProjectId(project))
    return { ok: false, error: `unknown project "${project}"` }
  if (!ACTION.test(action))
    return { ok: false, error: `action "${action}" is not snake_case` }
  const out: Record<string, string | number | boolean | null> = {}
  let count = 0
  for (const [key, value] of Object.entries(properties)) {
    if (value === undefined) continue
    if (!KEY.test(key) || RESERVED.has(key))
      return { ok: false, error: `property "${key}" is not allowed` }
    if (typeof value === 'string' && value.length > MAX_STRING)
      return {
        ok: false,
        error: `property "${key}" is longer than ${MAX_STRING}`,
      }
    if (typeof value === 'number' && !Number.isFinite(value))
      return { ok: false, error: `property "${key}" is not a finite number` }
    if (++count > MAX_PROPERTIES)
      return { ok: false, error: `more than ${MAX_PROPERTIES} properties` }
    out[key] = value
  }
  return { ok: true, properties: { ...out, project, action, surface } }
}
