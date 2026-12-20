import fs from "node:fs/promises"
import path from "node:path"
import { expect, test } from "bun:test"
import { Effect, Scope } from "effect"
import { OpenCode } from "@opencode/client"
import { initRepo } from "../../core/test/fixture/git"
import { tmpdir } from "../../core/test/fixture/tmpdir"
import { startServer } from "./fixture/server"

const live = <A, E>(name: string, body: () => Effect.Effect<A, E, Scope.Scope>, timeout?: number) =>
  test.concurrent(name, () => Effect.runPromise(Effect.scoped(body())), timeout)

live("PATCH /api/project/:id validates canonical paths and remaps worktrees and sessions", () =>
  Effect.gen(function* () {
    const tmp = yield* Effect.acquireDisposable(Effect.promise(() => tmpdir("opencode-project-update-")))
    const oldDir = path.join(tmp.path, "old-name")
    const subDir = path.join(oldDir, "packages", "app")
    const newDir = path.join(tmp.path, "new-name")
    const otherDir = path.join(tmp.path, "other")
    const file = path.join(tmp.path, "file.txt")
    yield* Effect.promise(async () => {
      await Promise.all([fs.mkdir(oldDir), fs.mkdir(newDir), fs.mkdir(otherDir)])
      await initRepo(oldDir)
      await fs.mkdir(subDir, { recursive: true })
      await Bun.write(file, "not a directory")
    })

    const server = yield* startServer(path.join(tmp.path, "config"))
    const api = OpenCode.make({ baseUrl: server.base, headers: server.headers })
    yield* Effect.promise(async () => {
      const rootSession = await api.session.create({ location: { directory: oldDir } })
      const subSession = await api.session.create({ location: { directory: subDir } })
      const otherSession = await api.session.create({ location: { directory: otherDir } })
      const projectID = rootSession.projectID
      expect(subSession.projectID).toBe(projectID)
      expect(otherSession.projectID).not.toBe(projectID)

      const patch = (id: string, body: Record<string, unknown>) =>
        fetch(`${server.base}/api/project/${id}`, {
          method: "PATCH",
          headers: { ...server.headers, "content-type": "application/json" },
          body: JSON.stringify(body),
        })

      const missingDir = await patch(projectID, { canonical: path.join(tmp.path, "does-not-exist") })
      expect(missingDir.status).toBe(400)
      expect(await missingDir.json()).toMatchObject({ _tag: "InvalidRequestError", field: "canonical" })

      const nonDir = await patch(projectID, { canonical: file })
      expect(nonDir.status).toBe(400)
      expect(await nonDir.json()).toMatchObject({ _tag: "InvalidRequestError", field: "canonical" })

      const relative = await patch(projectID, { canonical: "relative/path" })
      expect(relative.status).toBe(400)
      expect(await relative.json()).toMatchObject({ _tag: "InvalidRequestError", field: "canonical" })

      const collision = await patch(projectID, { canonical: otherDir })
      expect(collision.status).toBe(409)
      expect(await collision.json()).toMatchObject({ _tag: "ConflictError", resource: otherSession.projectID })

      const notFound = await patch("missing-project", { canonical: newDir })
      expect(notFound.status).toBe(404)
      expect(await notFound.json()).toMatchObject({ _tag: "ProjectNotFoundError" })

      const relocated = await api.project.update({ projectID, canonical: newDir })
      expect(relocated.canonical).toBe(newDir)

      expect(await api.worktree.list({ projectID })).toEqual([{ directory: newDir }])

      const atOld = await api.session.list({ directory: oldDir })
      expect(atOld.data).toEqual([])

      const atNew = await api.session.list({ directory: newDir })
      expect(atNew.data.map((item) => item.id)).toEqual([rootSession.id])

      const atNewSub = await api.session.list({ directory: path.join(newDir, "packages", "app") })
      expect(atNewSub.data.map((item) => ({ id: item.id, subpath: item.subpath }))).toEqual([
        { id: subSession.id, subpath: "packages/app" },
      ])

      const otherListed = await api.session.list({ directory: otherDir })
      expect(otherListed.data.map((item) => item.id)).toEqual([otherSession.id])
    })
  }),
)
