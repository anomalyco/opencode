import type { ArtifactInfo } from "@opencode/client/promise"
import { artifactLink } from "./artifact-link"

/**
 * The published artifact a tab's address shows, so the pane draws the tab as that artifact rather than a web page: a
 * local artifact by its id, a web one at its page or a page under it.
 */
export function viewedArtifact(address: string, artifacts: readonly ArtifactInfo[], server: string) {
  const page = URL.parse(address)

  if (!page) return undefined

  return artifacts.find((artifact) => {
    const local = artifactLink(artifact.url, server)

    if (local) return page.protocol === "artifact:" && page.host === new URL(local).host

    const base = URL.parse(artifact.url)

    if (!base || base.origin !== page.origin) return false
    // An address that names a file is the artifact's entry page; the artifact is the folder that holds it.

    const folder = /\/[^/]*\.[^/]*$/.test(base.pathname)
      ? base.pathname.replace(/[^/]*$/, "")
      : `${base.pathname.replace(/\/+$/, "")}/`

    return page.pathname === base.pathname || page.pathname.startsWith(folder)
  })
}
