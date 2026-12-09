/**
 * The core projects on the KPI wall (`/web/admin/kpis`), one per project in the
 * engineering standup. A project's KPIs live in
 * packages/internal/src/kpis/projects/<id>.ts (listed in kpis/registry.ts); this list is only who owns what,
 * kept in common so `trackProjectEvent` can type-check the project id on every
 * surface. How to add one: docs/project-kpis.md.
 */
export const PROJECTS = [
  { id: 'artifacts', name: 'Artifacts', owner: 'Owen' },
  { id: 'notifications', name: 'Notifications', owner: 'Josh' },
  { id: 'ultra', name: 'Ultra', owner: 'James' },
  {
    id: 'infra_costs',
    name: 'Cost optimizations & Stability on Inference & Infrastructure',
    owner: 'Victor',
  },
  {
    id: 'sites',
    name: 'Freebuff Sites / Templates / Community portal',
    owner: 'Victor',
  },
  { id: 'cloud', name: 'Cloud Projects and Sandboxes', owner: 'Victor' },
  {
    id: 'reliability',
    name: 'Reliability, errors, trace successes',
    owner: 'Victor',
  },
  { id: 'security_abuse', name: 'Security and Abuse', owner: 'Victor' },
  { id: 'agent_harness', name: 'Agent harness', owner: 'Obada' },
  { id: 'ui_latency', name: 'UI latency', owner: 'Obada' },
  { id: 'buffy', name: 'Buffy', owner: 'Sam' },
  { id: 'ios', name: 'iOS', owner: 'Josh' },
  { id: 'android', name: 'Android', owner: 'Josh' },
  { id: 'xp', name: 'XP', owner: 'Henry' },
  { id: 'wrapped', name: 'Freebuff Wrapped', owner: 'Henry' },
  { id: 'ads', name: 'Ads', owner: 'Charles' },
] as const satisfies readonly ProjectInfo[]

export type ProjectInfo = {
  /** snake_case; the `project` property on every `project_event`. Never renamed. */
  id: string
  /** As the standup names it. */
  name: string
  /** Who answers for the numbers. */
  owner: string
}

export type ProjectId = (typeof PROJECTS)[number]['id']

const IDS: ReadonlySet<string> = new Set(PROJECTS.map((p) => p.id))

export function isProjectId(value: unknown): value is ProjectId {
  return typeof value === 'string' && IDS.has(value)
}

export function projectInfo(id: ProjectId): ProjectInfo {
  return PROJECTS.find((p) => p.id === id)!
}
