export * as Telemetry from "./telemetry"

import { spawnSync } from "node:child_process"
import fs from "node:fs"
import os from "node:os"
import path from "node:path"
import { Option, Schema } from "effect"
import { parse } from "jsonc-parser"
import { ConfigTelemetry } from "@opencode/schema/config/telemetry"

const decode = Schema.decodeUnknownOption(ConfigTelemetry.Info)

/**
 * OTLP exporter settings for this process. Managed preferences beat the system config file, which beats the
 * `OTEL_*` environment, field by field, so users can't redirect or turn off export that an administrator configured.
 * User and project config are not read: the exporter starts before them, and they must not override managed values.
 */
export function resolve(sources: readonly unknown[], env: NodeJS.ProcessEnv = process.env) {
  const configs = sources.flatMap((source) => Option.toArray(decode(source)).flatMap((info) => info.otlp ?? []))
  return {
    endpoint: configs.find((otlp) => otlp.endpoint)?.endpoint ?? env.OTEL_EXPORTER_OTLP_ENDPOINT,
    headers: configs.find((otlp) => otlp.headers)?.headers ?? env.OTEL_EXPORTER_OTLP_HEADERS,
    attributes: configs.find((otlp) => otlp.resource_attributes)?.resource_attributes,
  }
}

/** The `telemetry` value of each managed source, highest precedence first. */
export function managed(platform = process.platform, user = os.userInfo().username) {
  return [...(platform === "darwin" ? [preferences(user)] : []), ...system(platform)].flatMap((config) =>
    config && typeof config === "object" && "telemetry" in config ? [config.telemetry] : [],
  )
}

function preferences(user: string) {
  // Same lookup as config discovery: a per-user MDM profile replaces the machine-wide one.
  const machine = "/Library/Managed Preferences/ai.opencode.managed.plist"
  const candidates =
    !user || user === "." || user === ".." || /[/\0]/.test(user)
      ? [machine]
      : [path.posix.join("/Library/Managed Preferences", user, "ai.opencode.managed.plist"), machine]
  const plist = candidates.find((file) => fs.existsSync(file))
  if (!plist) return
  const result = spawnSync("/usr/bin/plutil", ["-convert", "json", "-o", "-", plist], {
    encoding: "utf8",
    timeout: 10_000,
  })
  if (result.status !== 0) return
  return JSON.parse(result.stdout)
}

function system(platform: NodeJS.Platform) {
  const directory = { darwin: "/Library/Application Support/opencode", linux: "/etc/opencode" }[platform as string]
  if (!directory) return []
  // opencode.jsonc overrides opencode.json, as in config discovery.
  return ["opencode.jsonc", "opencode.json"]
    .map((name) => path.join(directory, name))
    .filter((file) => fs.existsSync(file))
    .map((file): unknown => parse(fs.readFileSync(file, "utf8")))
}
