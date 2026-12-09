import { AnalyticsEvent } from '../constants/analytics-events'
import { buildProjectEvent } from './project-event-shape'

import type {
  ProjectEventProperties,
  ProjectEventSurface,
} from './project-event-shape'
import type { ProjectId } from '../kpis/projects'
import type { Logger } from '../types/contracts/logger'

/** The event's shape, re-exported for server callers. Browser code imports
 *  ./project-event-shape directly: this module loads the server analytics
 *  client. */
export * from './project-event-shape'

/**
 * Server-side `project_event` (web, freebuff/web and jobs servers; Desktop's
 * server sends the same properties through its own `analytics.track`). The
 * user is the canonical user id, as for every server event. A bad call is
 * logged and dropped, never thrown: tracking must not break the feature.
 */
export async function trackProjectEvent(params: {
  project: ProjectId
  action: string
  userId: string
  properties?: ProjectEventProperties
  surface?: ProjectEventSurface
  logger: Logger
}): Promise<void> {
  const built = buildProjectEvent(
    params.project,
    params.action,
    params.surface ?? 'server',
    params.properties,
  )
  if (!built.ok) {
    params.logger.warn(
      { project: params.project, action: params.action, error: built.error },
      'project_event dropped',
    )
    return
  }
  // Loaded on first use: the analytics client validates the server env when it
  // loads, and importing this module (for the re-exported shape) must not.
  const { trackEvent } = await import('../analytics')
  trackEvent({
    event: AnalyticsEvent.PROJECT_EVENT,
    userId: params.userId,
    properties: built.properties,
    logger: params.logger,
  })
}
