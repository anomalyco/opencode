import { NodeFileSystem } from "@effect/platform-node"
import { Effect, FileSystem, Layer, PlatformError } from "effect"
import { FSUtil } from "@opencode/util/fs-util"

// WinFsp mounts such as Cryptomator and rclone fail every realpath with EUNKNOWN while other I/O works.
export const unknown = Object.assign(new Error("EUNKNOWN"), { code: "EUNKNOWN" })

export const unresolvableVolume = FSUtil.layer.pipe(
  Layer.provide(
    Layer.effect(
      FileSystem.FileSystem,
      Effect.map(FileSystem.FileSystem, (fs) => ({
        ...fs,
        realPath: (target: string) =>
          Effect.fail(
            PlatformError.systemError({
              _tag: "Unknown",
              module: "FileSystem",
              method: "realPath",
              pathOrDescriptor: target,
              cause: unknown,
            }),
          ),
      })),
    ),
  ),
  Layer.provide(NodeFileSystem.layer),
)
