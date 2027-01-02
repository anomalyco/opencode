import { describe, expect, test } from "bun:test"
import path from "path"
import { pathToFileURL } from "url"
import { Repository } from "@opencode/core/repository"

describe("Repository", () => {
  test("parses github shorthand and builds an explicit-root cache path", () => {
    const reference = Repository.parseRemote("owner/repo")

    expect(reference).toMatchObject({
      host: "github.com",
      path: "owner/repo",
      segments: ["owner", "repo"],
      repo: "repo",
      remote: "https://github.com/owner/repo.git",
      label: "owner/repo",
    })
    expect(Repository.cachePath("/cache", reference)).toBe(path.join("/cache", "github.com", "owner", "repo"))
    expect(Repository.cachePath("/cache", reference, "main")).toBe(
      path.join("/cache", "github.com", "owner", "repo@main"),
    )
    expect(Repository.cachePath("/cache", reference, "feature/x")).toBe(
      path.join("/cache", "github.com", "owner", "repo@feature%2Fx"),
    )
    expect(Repository.cacheIdentity(reference)).toBe("github.com/owner/repo")
  })

  test("parses host path and scp remote references", () => {
    expect(Repository.parseRemote("gitlab.com/group/repo")).toMatchObject({
      host: "gitlab.com",
      path: "group/repo",
      remote: "https://gitlab.com/group/repo.git",
      label: "gitlab.com/group/repo",
    })
    expect(Repository.parseRemote("git@github.com:owner/repo.git")).toMatchObject({
      host: "github.com",
      path: "owner/repo",
      remote: "git@github.com:owner/repo.git",
      label: "owner/repo",
    })
  })

  test("caches a host with a port under a single percent-encoded directory", () => {
    expect(Repository.cachePath("/cache", Repository.parseRemote("ssh://git@example.com:2222/owner/repo"))).toBe(
      path.join("/cache", "example.com%3A2222", "owner", "repo"),
    )
  })

  test("keeps port and IPv6 authorities distinct from numeric path namespaces", () => {
    const port = Repository.parseRemote("https://git.example.com:8443/team/repo.git")
    const scp = Repository.parseRemote("git@git.example.com:8443/team/repo.git")
    const plain = Repository.parseRemote("https://git.example.com/8443/team/repo.git")
    const ipv6Port = Repository.parseRemote("https://[::1]:8443/team/repo.git")
    const ipv6 = Repository.parseRemote("https://[::1]/8443/team/repo.git")
    const percentHost = Repository.parseRemote("git.example.com%3a8443/team/repo")

    expect(Repository.same(port, scp)).toBe(false)
    expect(Repository.same(port, plain)).toBe(false)
    expect(Repository.cachePath("/cache", port)).toBe(path.join("/cache", "git.example.com%3A8443", "team", "repo"))
    expect(Repository.cachePath("/cache", scp)).toBe(path.join("/cache", "git.example.com", "8443", "team", "repo"))
    expect(Repository.cachePath("/cache", plain)).toBe(path.join("/cache", "git.example.com", "8443", "team", "repo"))
    expect(Repository.cachePath("/cache", port, "feature/x")).toBe(
      path.join("/cache", "git.example.com%3A8443", "team", "repo@feature%2Fx"),
    )
    expect(Repository.cachePath("/cache", scp, "feature/x")).toBe(
      path.join("/cache", "git.example.com", "8443", "team", "repo@feature%2Fx"),
    )
    expect(Repository.cachePath("/cache", ipv6Port)).toBe(path.join("/cache", "%5B%3A%3A1%5D%3A8443", "team", "repo"))
    expect(Repository.cachePath("/cache", ipv6)).toBe(path.join("/cache", "%5B%3A%3A1%5D", "8443", "team", "repo"))
    expect(Repository.cachePath("/cache", percentHost)).toBe(
      path.join("/cache", "git.example.com%253a8443", "team", "repo"),
    )
  })

  test("keeps local file repositories distinct from remote repositories", () => {
    const localPath = path.resolve("repo.git")
    const reference = Repository.parse(pathToFileURL(localPath).href)

    expect(reference).toMatchObject({ host: "file", protocol: "file:", label: localPath })
    expect(reference && Repository.isFile(reference)).toBe(true)
    expect(reference && Repository.isRemote(reference)).toBe(false)
    expect(() => Repository.parseRemote(pathToFileURL(localPath).href)).toThrow(
      Repository.UnsupportedLocalRepositoryError,
    )
  })

  test("rejects unsafe remote references and branches with typed errors", () => {
    expect(() => Repository.parseRemote("not-a-repo")).toThrow(Repository.InvalidReferenceError)
    expect(() => Repository.parseRemote("git@github.com:../../../etc/passwd")).toThrow(Repository.InvalidReferenceError)
    expect(() => Repository.validateBranch("feature/docs.v1")).not.toThrow()
    expect(() => Repository.validateBranch("-bad")).toThrow(Repository.InvalidBranchError)
    expect(() => Repository.validateBranch("bad..branch")).toThrow(Repository.InvalidBranchError)
    expect(() => Repository.validateBranch("bad branch")).toThrow(Repository.InvalidBranchError)
  })

  test.each([
    "..:repo",
    "git@..:repo",
    "../owner/repo",
    "ssh://../repo",
    "ssh://..:22/repo",
    "https://%2e%2e/owner/repo",
    ".:repo",
  ])("rejects %s because its host contains a relative path segment", (input) => {
    expect(() => Repository.parseRemote(input)).toThrow(Repository.InvalidReferenceError)
  })

  test("compares cache identity independent of input spelling", () => {
    const shorthand = Repository.parseRemote("owner/repo")

    expect(Repository.same(shorthand, Repository.parseRemote("https://github.com/owner/repo.git"))).toBe(true)
    expect(Repository.same(shorthand, Repository.parseRemote("github.com/owner/repo"))).toBe(true)
  })
})
