import type { SessionInfo } from "@opencode/client/promise"
import type { LocalProject } from "@/shell/state/layout"
import { displayName } from "@opencode/ui/project-avatar"
import { compareSessionTime } from "@/shell/layout/helpers"
import { pathKey } from "@/workspaces/path-key"
import { containsDirectory, getFilename, sameDirectory } from "@opencode/util/path"

export type HomeSessionRecord = {
  session: SessionInfo
  project: LocalProject
  projectName: string
}

export function homeSessionLocation(directory: string, branch?: string) {
  return { worktree: getFilename(directory) || directory, branch }
}

export function buildHomeSessionRecords(input: {
  sessions: () => SessionInfo[]
  projectDirectories: () => string[] | undefined
  projects: () => LocalProject[]
  resolveProject?: (session: SessionInfo) => LocalProject | undefined
}) {
  const selected = input.projectDirectories()

  const sessions = selected
    ? input.sessions().filter((session) => inSelectedDirectories(session, selected, input.projects()))
    : input.sessions()

  return [...new Map(sessions.map((session) => [session.id, session] as const)).values()]
    .sort(compareSessionTime)
    .map((session) => {
      const project = input.resolveProject?.(session) ??
        homeProjectForSession(session, input.projects()) ?? {
          id: session.projectID,
          worktree: session.location.directory,
        }

      return { session, project, projectName: displayName(project) }
    })
}

// A session runs in a selected directory or one of its subfolders, unless a separately added project
// nested between them owns that subfolder.
function inSelectedDirectories(session: SessionInfo, selected: string[], projects: readonly LocalProject[]) {
  const directory = session.location.directory

  const nested = projects
    .flatMap((project) => [project.worktree, ...(project.sandboxes ?? [])])
    .filter((root) => !selected.some((item) => sameDirectory(item, root)))

  return selected.some(
    (root) =>
      containsDirectory(root, directory) &&
      !nested.some((other) => containsDirectory(root, other) && containsDirectory(other, directory)),
  )
}

// Worktree inventories load on demand, so a worktree session may not match any directory yet;
// the session's project ID still identifies its added project.
export function homeProjectForSession<T extends { id?: string; worktree: string; sandboxes?: readonly string[] }>(
  session: SessionInfo,
  projects: readonly T[],
) {
  const directory = pathKey(session.location.directory)

  return (
    projects.find(
      (item) =>
        pathKey(item.worktree) === directory || item.sandboxes?.some((sandbox) => pathKey(sandbox) === directory),
    ) ?? (session.projectID === "global" ? undefined : projects.find((item) => item.id === session.projectID))
  )
}
