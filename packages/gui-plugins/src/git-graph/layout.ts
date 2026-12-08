import type { VcsGraphCommit } from "@opencode/client/promise"

/** How many lane colours the palette cycles through. */
export const LANE_COLORS = 8

/** The colour index reserved for the repository's default branch, so its lane keeps the primary blue. */
export const PRIMARY_COLOR = 0

export type GraphLane = {
  readonly lane: number
  readonly color: number
}

/** One commit row and the lane segments drawn in its vertical band. */
export type GraphRow = {
  readonly commit: VcsGraphCommit
  /** The lane the commit's node sits in. */
  readonly lane: number
  /** The node's colour, from the branch identity of its lane. */
  readonly color: number
  /** Lines running from the previous row's bottom edge into the node. */
  readonly upper: readonly GraphLane[]
  /** Lines running from the node to the next row's top edge. */
  readonly lower: readonly GraphLane[]
  /** Lanes that merge into this commit, drawn as curves from the top edge to the node. */
  readonly merges: readonly GraphLane[]
  /** Lanes born at this commit (a second parent), drawn as curves from the node to the bottom edge. */
  readonly branches: readonly GraphLane[]
  /** How many lanes this row draws, for its width. */
  readonly width: number
}

/**
 * Assigns lanes to commits listed newest first, from their parent hashes alone. A lane waits for the parent it expects;
 * when a commit's hash is awaited by several lanes they merge into the lowest, and a commit no lane awaits starts a new
 * one. A lane's colour follows its branch identity — the branch, remote or tag at the tip that started it — so it stays
 * the same when lanes move, and appending older commits never repaints the rows above. The repository's default branch is
 * always the primary colour, as in VS Code's Git Graph.
 */
export function layoutGraph(commits: readonly VcsGraphCommit[], defaultBranch?: string): GraphRow[] {
  const refs = new Map(commits.map((commit) => [commit.hash, commit.refs]))
  const waiting: Array<string | undefined> = []
  const identities: Array<string | undefined> = []
  const rows: GraphRow[] = []

  for (const commit of commits) {
    const incoming = waiting.flatMap((hash, lane) => (hash === commit.hash ? [lane] : []))
    const lane = incoming[0] ?? firstFree(waiting)

    // The commit that carries the default branch pins the lane from here down, so the main line turns blue at its tip
    // even when a branch ahead of it started the lane.
    const root = rootRef(commit.refs, defaultBranch)

    // A lane keeps the identity of the ref that started it; a commit's own ref names a new lane, or fills one that has
    // no identity yet. An intermediate commit carrying another branch therefore never repaints a running lane.
    const identity =
      root ??
      (incoming.length === 0
        ? refIdentity(commit.refs, defaultBranch)
        : (identities[lane] ?? refIdentity(commit.refs, defaultBranch)))

    const merges = incoming
      .slice(1)
      .map((index) => ({ lane: index, color: laneColor(identities[index], index, defaultBranch) }))

    const merging = new Set(merges.map((item) => item.lane))
    const upper = active(waiting, identities, defaultBranch).filter((item) => !merging.has(item.lane))

    for (const index of incoming) {
      waiting[index] = undefined
      identities[index] = undefined
    }

    waiting[lane] = undefined

    const [first, ...rest] = commit.parents

    if (first !== undefined) {
      waiting[lane] = first
      identities[lane] = identity
    } else {
      identities[lane] = undefined
    }

    const born = rest.map((parent) => {
      const index = firstFree(waiting)

      waiting[index] = parent
      identities[index] = refIdentity(refs.get(parent) ?? [], defaultBranch)

      return { lane: index, color: laneColor(identities[index], index, defaultBranch) }
    })

    const bornLanes = new Set(born.map((item) => item.lane))
    const lower = active(waiting, identities, defaultBranch).filter((item) => !bornLanes.has(item.lane))
    trim(waiting, identities)

    const width =
      Math.max(lane, ...upper.map((item) => item.lane), ...merges.map((item) => item.lane), ...born.map((item) => item.lane), ...lower.map((item) => item.lane)) + 1

    rows.push({
      commit,
      lane,
      color: laneColor(identity, lane, defaultBranch),
      upper,
      lower,
      merges,
      branches: born,
      width,
    })
  }

  return rows
}

/** The default branch's ref on a commit, local or remote (`origin/main`). */
const rootRef = (refs: VcsGraphCommit["refs"], defaultBranch?: string) =>
  defaultBranch
    ? refs.find((ref) => ref.name === defaultBranch || ref.name.endsWith(`/${defaultBranch}`))?.name
    : undefined

/** The ref a lane takes its identity from: the default branch first, then its branch, the checked-out branch, its remote,
 * or its tag. */
const refIdentity = (refs: VcsGraphCommit["refs"], defaultBranch?: string) =>
  rootRef(refs, defaultBranch) ??
  refs.find((ref) => ref.kind === "branch")?.name ??
  refs.find((ref) => ref.kind === "head")?.name ??
  refs.find((ref) => ref.kind === "remote")?.name ??
  refs.find((ref) => ref.kind === "tag")?.name

/** A lane's colour by its identity, so a branch keeps its colour however its lane moves. The default branch, local or
 * remote (`origin/main`), always takes the primary colour. */
const laneColor = (identity: string | undefined, lane: number, defaultBranch?: string) =>
  defaultBranch && isDefaultBranch(identity, defaultBranch)
    ? PRIMARY_COLOR
    : colorOf(identity ?? `lane:${lane}`)

const isDefaultBranch = (identity: string | undefined, defaultBranch: string) =>
  identity === defaultBranch || identity?.endsWith(`/${defaultBranch}`) === true

const colorOf = (key: string) => {
  let hash = 2166136261

  for (let index = 0; index < key.length; index++) {
    hash ^= key.charCodeAt(index)
    hash = Math.imul(hash, 16777619)
  }

  return (hash >>> 0) % LANE_COLORS
}

const active = (
  waiting: ReadonlyArray<string | undefined>,
  identities: ReadonlyArray<string | undefined>,
  defaultBranch?: string,
) =>
  waiting.flatMap((hash, lane) =>
    hash === undefined ? [] : [{ lane, color: laneColor(identities[lane], lane, defaultBranch) }],
  )

/** The first lane with no parent waiting, or a new lane at the end. */
const firstFree = (waiting: ReadonlyArray<string | undefined>) => {
  const free = waiting.indexOf(undefined)

  return free >= 0 ? free : waiting.length
}

/** Drops idle lanes at the end so the graph keeps only the width it draws. */
const trim = (waiting: Array<string | undefined>, identities: Array<string | undefined>) => {
  let last = waiting.length - 1

  while (last >= 0 && waiting[last] === undefined) last -= 1
  waiting.length = last + 1
  identities.length = last + 1
}
