/**
 * Session Paths - Where sessions live and where their GIF exports go by default
 */

import path from 'path'

import type { SessionData } from './types'

export const SESSIONS_DIR = 'debug/tmux-sessions'

/**
 * Reduce a session name to one safe path segment. The name comes from
 * session-info.yaml unchecked, so it must never carry a path out of its folder.
 */
export function toSafeSegment(name: unknown): string {
  const segment = path.basename(String(name ?? '')).replace(/[^A-Za-z0-9._-]/g, '_')
  return segment === '' || segment === '.' || segment === '..' ? 'session' : segment
}

/**
 * Get suggested output filename based on session name.
 * Returns a path inside the session folder (debug/tmux-sessions/{session}/).
 */
export function getSuggestedFilename(sessionData: SessionData): string {
  const sessionName = toSafeSegment(sessionData.sessionInfo.session)
  const timestamp = new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19)
  return `${SESSIONS_DIR}/${sessionName}/${sessionName}-${timestamp}.gif`
}

/**
 * Whether target resolves to a path strictly inside dir
 */
export function isInsideDir(target: string, dir: string): boolean {
  const relative = path.relative(path.resolve(dir), path.resolve(target))
  return (
    relative !== '' &&
    relative !== '..' &&
    !relative.startsWith(`..${path.sep}`) &&
    !path.isAbsolute(relative)
  )
}
