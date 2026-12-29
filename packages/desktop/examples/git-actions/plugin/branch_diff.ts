export interface BranchDiffStats {
  branch: string
  defaultBranch: string
  added: number
  removed: number
  files: number
  truncated: boolean
}

function unwrapData(payload: unknown): unknown {
  return payload && typeof payload === "object" && "data" in payload ? payload.data : payload
}

export function summarizeBranchDiff(vcsPayload: unknown, diffPayload: unknown): BranchDiffStats | null {
  const vcs = unwrapData(vcsPayload)
  const branchInfo = vcs && typeof vcs === "object" && "branch" in vcs ? vcs.branch : null
  if (!branchInfo || typeof branchInfo !== "object") return null
  const branch = "current" in branchInfo && typeof branchInfo.current === "string" ? branchInfo.current.trim() : ""
  if (!branch) return null

  const defaultBranch = "default" in branchInfo && typeof branchInfo.default === "string" ? branchInfo.default.trim() : ""
  const rawItems = unwrapData(diffPayload)
  const items: unknown[] = Array.isArray(rawItems) ? rawItems : []

  let added = 0
  let removed = 0
  let truncated = false
  for (const item of items) {
    if (!item || typeof item !== "object") continue
    if ("additions" in item && typeof item.additions === "number" && Number.isFinite(item.additions)) {
      added += item.additions
    }
    if ("deletions" in item && typeof item.deletions === "number" && Number.isFinite(item.deletions)) {
      removed += item.deletions
    }
    if ("more" in item && item.more === true) {
      truncated = true
    }
  }

  return {
    branch,
    defaultBranch,
    added,
    removed,
    files: items.length,
    truncated,
  }
}

export function formatBranchTooltip(stats: BranchDiffStats): string {
  const fileWord = stats.files === 1 ? "file" : "files"
  const base = stats.defaultBranch && stats.defaultBranch !== stats.branch ? ` vs ${stats.defaultBranch}` : ""
  const suffix = stats.truncated ? " (truncated)" : ""
  return `${stats.branch}${base}\n${stats.files} ${fileWord} changed · +${stats.added} -${stats.removed}${suffix}`
}
