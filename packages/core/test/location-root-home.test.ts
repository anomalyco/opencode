import fs from "fs/promises"
import path from "path"
import { describe, expect } from "bun:test"
import { Context, Effect, Layer } from "effect"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { tmpdirScoped } from "./fixture/tmpdir"
import { testEffect } from "./lib/effect"

const it = testEffect(Layer.empty)

// Boots a Location in a fresh database whose home directory is `home`.
const boot = Effect.fn(function* (home: string, directory: string) {
  const context = yield* Layer.build(
    AppNodeBuilder.build(
      LayerNode.group([
        Location.boundNode(Location.Ref.make({ directory: AbsolutePath.make(directory) })),
        Project.node,
      ]),
      [
        Global.node.replace(
          Global.layerWith({
            home,
            data: path.join(home, ".data"),
            cache: path.join(home, ".cache"),
            config: path.join(home, ".config"),
            state: path.join(home, ".state"),
            tmp: path.join(home, ".tmp"),
            bin: path.join(home, ".cache", "bin"),
            log: path.join(home, ".data", "log"),
            repos: path.join(home, ".data", "repos"),
          }),
        ),
      ],
    ),
  )
  return {
    location: Context.get(context, Location.Service),
    projects: yield* Context.get(context, Project.Service).list({ archived: true }),
  }
})

describe("Location project persistence", () => {
  it.live("does not register the home directory as a project", () =>
    Effect.gen(function* () {
      const home = yield* tmpdirScoped()
      const booted = yield* boot(home.path, home.path)

      expect(booted.location.project.canonical).toBe(AbsolutePath.make(home.path))
      expect(booted.projects.map((project) => project.canonical)).toEqual([])
    }),
  )

  it.live("does not register the filesystem root as a project", () =>
    Effect.gen(function* () {
      const home = yield* tmpdirScoped()
      const booted = yield* boot(home.path, path.parse(home.path).root)

      expect(booted.projects.map((project) => project.canonical)).toEqual([])
    }),
  )

  it.live("registers a directory inside home as a project", () =>
    Effect.gen(function* () {
      const home = yield* tmpdirScoped()
      const directory = path.join(home.path, "project")
      yield* Effect.promise(() => fs.mkdir(directory))
      const booted = yield* boot(home.path, directory)

      expect(booted.projects.map((project) => project.canonical)).toEqual([AbsolutePath.make(directory)])
    }),
  )
})
