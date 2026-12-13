import { Database } from "bun:sqlite"
import { afterEach, expect, setSystemTime, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"
import path from "node:path"
import { parse } from "yaml"
import worker, { admin, allowedChannels, configureRollout, markArtifact, validGitHubClaims } from "../src/index"

type Env = Parameters<typeof worker.fetch>[1]

const migrations = path.join(import.meta.dir, "../migrations")

afterEach(() => setSystemTime())

// Runs the real schema and queries through bun:sqlite and records every statement sent to D1.
function database() {
  const sqlite = new Database(":memory:")
  readdirSync(migrations)
    .sort()
    .forEach((file) => sqlite.exec(readFileSync(path.join(migrations, file), "utf8")))
  const queries: string[] = []
  const statement = (sql: string, values: unknown[] = []) => ({
    first: async () => {
      queries.push(sql)
      return sqlite.query(sql).get(...(values as never[])) ?? null
    },
    all: async () => {
      queries.push(sql)
      return { results: sqlite.query(sql).all(...(values as never[])) }
    },
    run: async () => {
      queries.push(sql)
      sqlite.query(sql).run(...(values as never[]))
      return { success: true }
    },
  })
  const DB = {
    prepare: (sql: string) => ({
      ...statement(sql),
      bind: (...values: unknown[]) => statement(sql, values),
    }),
  }
  const env = { DB, EVENTS: { send: () => Promise.resolve() } } as unknown as Env
  const insert = (input: {
    channel: string
    name?: string
    distribution?: string
    version: string
    metadata?: unknown
    time: number
    active?: boolean
    minimum?: boolean
  }) =>
    sqlite
      .query(
        "INSERT INTO artifact (channel, name, distribution, version, metadata, active, minimum, time_created, time_updated) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
      )
      .run(
        input.channel,
        input.name ?? "cli",
        input.distribution ?? "opencode",
        input.version,
        JSON.stringify(input.metadata ?? {}),
        input.active ? 1 : 0,
        input.minimum ? 1 : 0,
        input.time,
        input.time,
      )
  return { sqlite, env, queries, insert }
}

function lookup(env: Env, pathname: string, headers?: HeadersInit) {
  return worker.fetch(new Request(`https://opencode.ai/update/api/${pathname}`, { headers }), env, {
    waitUntil: () => {},
  })
}

async function version(response: Response) {
  expect(response.status).toBe(200)
  const body = (await response.json()) as { version: string }
  return body.version
}

test("returns a retryable 503 when D1 rejects a lookup", async () => {
  const overloaded = new Error("D1_ERROR: D1 DB is overloaded. Requests queued for too long.")
  const env = {
    DB: { prepare: () => ({ bind: () => ({ first: () => Promise.reject(overloaded) }) }) },
    EVENTS: { send: () => Promise.resolve() },
  } as unknown as Env
  const response = await worker.fetch(
    new Request("https://opencode.ai/update/api/latest/desktop/opencode/opencode-desktop-win-x64.exe"),
    env,
    { waitUntil: () => {} },
  )
  expect(response.status).toBe(503)
  expect(response.headers.get("Retry-After")).toBe("60")
  expect(response.headers.get("Cache-Control")).toBe("no-store")
  expect(await response.json()).toEqual({ error: "Update service temporarily unavailable" })
})

test("reuses D1 reads across lookups for 1 minute", async () => {
  const db = database()
  db.insert({ channel: "reuse", version: "1.0.0", time: 1, active: true })
  setSystemTime(new Date("2026-10-13T00:00:00Z"))

  expect(await version(await lookup(db.env, "reuse/cli/opencode"))).toBe("1.0.0")
  expect(await version(await lookup(db.env, "reuse/cli/opencode"))).toBe("1.0.0")
  expect(db.queries).toHaveLength(2)

  db.sqlite.query("UPDATE artifact SET active = 0").run()
  db.insert({ channel: "reuse", version: "1.0.1", time: 2, active: true })
  setSystemTime(new Date("2026-10-13T00:00:59Z"))
  expect(await version(await lookup(db.env, "reuse/cli/opencode"))).toBe("1.0.0")
  expect(db.queries).toHaveLength(2)

  setSystemTime(new Date("2026-10-13T00:01:01Z"))
  expect(await version(await lookup(db.env, "reuse/cli/opencode"))).toBe("1.0.1")
  expect(db.queries).toHaveLength(4)
})

// Workers rejects a request that reads a D1 result stream another request started.
test("does not share in-flight D1 reads between concurrent lookups", async () => {
  const db = database()
  db.insert({ channel: "concurrent", version: "1.0.0", time: 1, active: true })
  setSystemTime(new Date("2026-10-13T02:00:00Z"))

  expect(
    await Promise.all([lookup(db.env, "concurrent/cli/opencode"), lookup(db.env, "concurrent/cli/opencode")]).then(
      (responses) => Promise.all(responses.map(version)),
    ),
  ).toEqual(["1.0.0", "1.0.0"])
  expect(db.queries).toHaveLength(4)
})

test("evicts stale and cold entries without clearing hot reads", async () => {
  const db = database()
  db.insert({ channel: "hot", version: "1.0.0", time: 1, active: true })
  setSystemTime(new Date("2026-10-13T01:00:00Z"))

  expect(await version(await lookup(db.env, "hot/cli/opencode"))).toBe("1.0.0")
  expect(db.queries).toHaveLength(2)

  for (let i = 0; i < 600; i++) {
    expect((await lookup(db.env, `cold-${i}/cli/opencode`)).status).toBe(404)
    expect(await version(await lookup(db.env, "hot/cli/opencode"))).toBe("1.0.0")
  }
  expect(db.queries).toHaveLength(1202)
})

test("retries D1 on the next lookup after a failed read", async () => {
  const db = database()
  db.insert({ channel: "retry", version: "1.0.0", time: 1, active: true })
  const prepare = db.env.DB.prepare
  let fail = true
  db.env.DB.prepare = ((sql: string) =>
    fail
      ? { bind: () => ({ first: () => Promise.reject(new Error("overloaded")) }) }
      : prepare.call(db.env.DB, sql)) as typeof prepare

  expect((await lookup(db.env, "retry/cli/opencode")).status).toBe(503)
  fail = false
  expect(await version(await lookup(db.env, "retry/cli/opencode"))).toBe("1.0.0")
})

test("selects the minimum and active artifacts from the partial indexes", async () => {
  const db = database()
  db.insert({ channel: "latest", version: "1.0.0", time: 1, minimum: true })
  db.insert({ channel: "latest", version: "1.5.0", time: 2 })
  db.insert({ channel: "latest", version: "2.0.0", time: 3, active: true })

  expect(await version(await lookup(db.env, "latest/cli/opencode?current=0.9.0"))).toBe("1.0.0")
  expect(await version(await lookup(db.env, "latest/cli/opencode?current=1.0.0"))).toBe("2.0.0")
  expect(await version(await lookup(db.env, "latest/cli/opencode"))).toBe("2.0.0")

  // A release that is both active and minimum is listed once.
  db.insert({ channel: "both", version: "3.0.0", time: 1, active: true, minimum: true })
  const response = await lookup(db.env, "both")
  expect(response.status).toBe(200)
  const body = (await response.json()) as { artifacts: { version: string }[] }
  expect(body.artifacts.map((artifact) => artifact.version)).toEqual(["3.0.0"])
})

// Dev build numbers reset, so a stray dev minimum kept sending clients to a build they had already passed.
test("ignores minimum artifacts outside the latest channel", async () => {
  const db = database()
  db.insert({ channel: "dev", version: "0.0.0-dev-20000", time: 1, minimum: true })
  db.insert({ channel: "dev", version: "0.0.0-dev-18952", time: 2, active: true })

  expect(
    await version(await lookup(db.env, "dev/cli/opencode", { "User-Agent": "opencode/dev/0.0.0-dev-18952/cli" })),
  ).toBe("0.0.0-dev-18952")
  expect(await version(await lookup(db.env, "dev/cli/opencode?current=garbage"))).toBe("0.0.0-dev-18952")
})

test("rejects setting a minimum outside the latest channel", async () => {
  const db = database()
  const response = await markArtifact(
    new Request("https://opencode.ai/update/admin/minimum", {
      method: "POST",
      body: new URLSearchParams({ channel: "dev", name: "cli", distribution: "opencode", version: "0.0.0-dev-18952" }),
    }),
    db.env,
    "minimum",
  )
  expect(response.status).toBe(400)
  expect(await response.json()).toEqual({ error: "Minimum is only supported on the latest channel" })
})

function request(url: string, init?: RequestInit) {
  return worker.fetch(new Request(url, init), database().env, { waitUntil: () => {} })
}

test.each([
  ["GET", "https://opencode.ai/update/admin", {}],
  ["POST", "https://opencode.ai/update/admin/activate", {}],
  ["POST", "https://opencode.ai/update/admin/minimum", { "Cf-Access-Jwt-Assertion": "invalid" }],
  ["POST", "https://opencode.ai./update/admin/rollout", { Cookie: "CF_Authorization=invalid" }],
  ["GET", "https://OPENCODE.AI./update/admin/", {}],
] as const)("rejects %s %s without a valid Access identity", async (method, url, headers) => {
  const response = await request(url, { method, headers })
  expect(response.status).toBe(403)
})

test.each([
  "https://update.opencode.ai/admin",
  "https://update.opencode.ai./update/admin",
  "https://update.opencode.ai/api/latest/cli/npm",
  "https://example.com/update/admin",
  "https://opencode.ai/admin",
])("does not serve %s", async (url) => {
  expect((await request(url)).status).toBe(404)
})

test("serves the public API without an Access identity", async () => {
  const db = database()
  db.insert({ channel: "public", version: "1.0.0", time: 1, active: true })
  expect(await version(await lookup(db.env, "public/cli/opencode"))).toBe("1.0.0")
  const trailing = await worker.fetch(new Request("https://opencode.ai./update/api/public/cli/opencode"), db.env, {
    waitUntil: () => {},
  })
  expect(await version(trailing)).toBe("1.0.0")
})

test("answers HEAD lookups like GET", async () => {
  const db = database()
  db.sqlite
    .query(
      "INSERT INTO artifact (channel, name, distribution, version, metadata, active, minimum, time_created, time_updated) VALUES ('head', 'desktop', 'opencode', '1.0.0', ?, 1, 0, 1, 1)",
    )
    .run(
      JSON.stringify({
        files: { "opencode-desktop-win-x64.exe": { url: "https://example.com/opencode-desktop-win-x64.exe" } },
        manifests: { "desktop.yml": { path: "opencode-desktop-win-x64.exe" } },
      }),
    )
  const send = (method: string, pathname: string) =>
    worker.fetch(new Request(`https://opencode.ai/update/api/head/desktop/opencode${pathname}`, { method }), db.env, {
      waitUntil: () => {},
    })

  for (const pathname of ["/opencode-desktop-win-x64.exe", "/latest.yml", "", "/missing.dmg"]) {
    const [get, head] = await Promise.all([send("GET", pathname), send("HEAD", pathname)])
    expect(head.status).toBe(get.status)
    expect(head.headers.get("Location")).toBe(get.headers.get("Location"))
    expect(head.headers.get("Content-Type")).toBe(get.headers.get("Content-Type"))
  }
  const file = await send("HEAD", "/opencode-desktop-win-x64.exe")
  expect(file.status).toBe(302)
  expect(file.headers.get("Location")).toBe("https://example.com/opencode-desktop-win-x64.exe")
})

test.each([
  ["HEAD", "https://opencode.ai/update/admin", 403],
  ["HEAD", "https://opencode.ai/update/admin/activate", 403],
  ["PUT", "https://opencode.ai/update/api/latest/cli/opencode", 405],
  ["DELETE", "https://opencode.ai/update/api/latest/cli/opencode", 405],
] as const)("keeps %s %s answering %p", async (method, url, status) => {
  expect((await request(url, { method })).status).toBe(status)
})

test("logs the data lake send error", async () => {
  const db = database()
  const error = new Error("pipeline unavailable")
  let pending: Promise<unknown> | undefined
  const logged: unknown[][] = []
  const original = console.error
  console.error = (...args: unknown[]) => logged.push(args)
  try {
    await worker.fetch(
      new Request("https://opencode.ai/update/"),
      { ...db.env, EVENTS: { send: () => Promise.reject(error) } } as unknown as Env,
      { waitUntil: (promise) => (pending = promise) },
    )
    await pending
  } finally {
    console.error = original
  }
  expect(logged).toEqual([["Failed to send update request event to the data lake", error]])
})

test("caches rollout fallback reads across caller IPs and overlapping releases", async () => {
  const db = database()
  const base = Date.parse("2026-10-13T00:00:00Z")
  db.sqlite.query("INSERT INTO channel_rollout (channel, duration_hours) VALUES ('rollout', 6)").run()
  db.insert({ channel: "rollout", version: "1.0.0", time: base })
  db.insert({ channel: "rollout", version: "1.1.0", time: base + 5 * 3_600_000 })
  db.insert({ channel: "rollout", version: "1.2.0", time: base + 7 * 3_600_000, active: true })
  setSystemTime(new Date(base + 7 * 3_600_000 + 1_000))

  // Missing IP waits for full 6h rollout -> cutoff is base + 1h + 1s, selects 1.0.0.
  expect(await version(await lookup(db.env, "rollout/cli/opencode"))).toBe("1.0.0")
  expect(db.queries).toHaveLength(3)

  // Different caller IPs evaluate different cutoffs against the cached rollout history without extra D1 reads.
  const versions = await Promise.all(
    Array.from({ length: 20 }, (_, i) =>
      lookup(db.env, "rollout/cli/opencode", { "CF-Connecting-IP": `203.0.113.${i + 1}` }).then(version),
    ),
  )
  expect(new Set(versions)).toEqual(new Set(["1.0.0", "1.1.0"]))
  expect(db.queries).toHaveLength(3)
})

function publishClaims(ref: string, event_name = "push", environment = "release") {
  return {
    repository: "anomalyco/opencode",
    repository_id: "975734319",
    repository_owner_id: "66570915",
    workflow_ref: `anomalyco/opencode/.github/workflows/release.yml@${ref}`,
    ref,
    event_name,
    environment,
    sha: "0".repeat(40),
    run_id: "1",
    run_attempt: "1",
    actor: "opencode",
  }
}

// Pushes to dev ship 0.0.0-dev-N to "dev". Only a dispatch with a bump or version may ship a release to "latest".
test.each([
  ["refs/heads/dev", "push", ["dev"]],
  ["refs/heads/dev", "schedule", ["dev"]],
  ["refs/heads/dev", "workflow_dispatch", ["dev", "latest"]],
  ["refs/heads/beta", "push", ["beta"]],
  ["refs/heads/beta", "workflow_dispatch", ["beta"]],
  // These branches no longer publish (v2 was merged into dev).
  ["refs/heads/v1", "push", []],
  ["refs/heads/v2", "push", []],
  ["refs/heads/ci", "push", []],
  ["refs/heads/snapshot-otui", "workflow_dispatch", []],
] as const)("allows %s on %s to publish to %p", (ref, event, channels) => {
  expect(allowedChannels({ ref, event_name: event })).toEqual([...channels])
})

// Build jobs run repository code and hold no environment, so their tokens must never publish.
test.each([
  ["release", true],
  ["", false],
  ["production", false],
])("accepts publish tokens from environment %p: %p", (environment, valid) => {
  expect(validGitHubClaims(publishClaims("refs/heads/dev", "push", environment))).toBe(valid)
})

test("emits desktop stagingPercentage below 100, omits it at 100, and leaves JSON and 302 redirects unaffected", async () => {
  const db = database()
  const metadata = {
    files: {
      "opencode-desktop-win-x64.exe": { url: "https://opencode.ai/files/bin/2.6.0/opencode-desktop-win-x64.exe" },
    },
    manifests: {
      "desktop.yml": { path: "opencode-desktop-win-x64.exe", stagingPercentage: 42 },
      "desktop-mac.yml": { path: "opencode-desktop-darwin-arm64.zip", stagingPercentage: 42 },
      "desktop-linux.yml": { path: "opencode-desktop-linux-x64.AppImage" },
      "desktop-linux-arm64.yml": { path: "opencode-desktop-linux-arm64.AppImage" },
    },
  }
  db.insert({ channel: "stage-default", name: "desktop", version: "2.6.0", metadata, time: 1, active: true })
  db.insert({ channel: "stage-100", name: "desktop", version: "2.6.0", metadata, time: 1, active: true })
  db.insert({ channel: "stage-0", name: "desktop", version: "2.6.0", metadata, time: 1, active: true })
  db.insert({ channel: "stage-5", name: "desktop", version: "2.6.0", metadata, time: 1, active: true })

  db.sqlite
    .query("INSERT INTO channel_rollout (channel, duration_hours, staging_percentage) VALUES ('stage-100', 0, 100)")
    .run()
  db.sqlite
    .query("INSERT INTO channel_rollout (channel, duration_hours, staging_percentage) VALUES ('stage-0', 0, 0)")
    .run()
  db.sqlite
    .query("INSERT INTO channel_rollout (channel, duration_hours, staging_percentage) VALUES ('stage-5', 0, 5)")
    .run()

  // Absent rollout row defaults to 100 and omits stagingPercentage (stripping any stale value in metadata).
  const defaultYml = parse(await (await lookup(db.env, "stage-default/desktop/opencode/latest.yml")).text())
  expect(defaultYml).toEqual({ path: "opencode-desktop-win-x64.exe", version: "2.6.0" })
  expect("stagingPercentage" in defaultYml).toBe(false)

  // Explicit 100% also omits stagingPercentage so electron-updater never excludes UUID 0xffffffff.
  const fullYml = parse(await (await lookup(db.env, "stage-100/desktop/opencode/latest-mac.yml")).text())
  expect(fullYml).toEqual({ path: "opencode-desktop-darwin-arm64.zip", version: "2.6.0" })
  expect("stagingPercentage" in fullYml).toBe(false)

  // 0% emits stagingPercentage: 0 to halt auto-updates across desktop YAML feeds.
  const haltYml = parse(await (await lookup(db.env, "stage-0/desktop/opencode/latest.yml")).text())
  expect(haltYml).toEqual({ path: "opencode-desktop-win-x64.exe", version: "2.6.0", stagingPercentage: 0 })

  // Minimum releases bypass stagingPercentage even when the channel is halted at 0%.
  await configureRollout(
    new Request("https://opencode.ai/update/admin/rollout", {
      method: "POST",
      body: new URLSearchParams({ channel: "latest", duration_hours: "0", staging_percentage: "0" }),
    }),
    db.env,
  )
  setSystemTime(new Date(Date.now() + 120_000))
  db.insert({ channel: "latest", name: "desktop", version: "2.5.1", metadata, time: 1, minimum: true })
  db.insert({ channel: "latest", name: "desktop", version: "2.6.0", metadata, time: 2, active: true })
  const minYml = parse(
    await (
      await lookup(db.env, "latest/desktop/opencode/latest.yml", { "User-Agent": "opencode/latest/2.4.0/desktop" })
    ).text(),
  )
  expect(minYml).toEqual({ path: "opencode-desktop-win-x64.exe", version: "2.5.1" })
  expect("stagingPercentage" in minYml).toBe(false)
  const activeHaltedYml = parse(
    await (
      await lookup(db.env, "latest/desktop/opencode/latest.yml", { "User-Agent": "opencode/latest/2.5.1/desktop" })
    ).text(),
  )
  expect(activeHaltedYml).toEqual({ path: "opencode-desktop-win-x64.exe", version: "2.6.0", stagingPercentage: 0 })

  // A latest release that is simultaneously active and minimum must also bypass a 0% halt.
  const activeMinDb = database()
  setSystemTime(new Date(Date.now() + 120_000))
  activeMinDb.sqlite
    .query("INSERT INTO channel_rollout (channel, duration_hours, staging_percentage) VALUES ('latest', 0, 0)")
    .run()
  activeMinDb.insert({
    channel: "latest",
    name: "desktop",
    version: "2.6.0",
    metadata,
    time: 1,
    active: true,
    minimum: true,
  })
  const activeMinYml = parse(
    await (
      await lookup(activeMinDb.env, "latest/desktop/opencode/latest.yml", {
        "User-Agent": "opencode/latest/2.4.0/desktop",
      })
    ).text(),
  )
  expect(activeMinYml).toEqual({ path: "opencode-desktop-win-x64.exe", version: "2.6.0" })
  expect("stagingPercentage" in activeMinYml).toBe(false)

  // A retained minimum marker on an active preview release (outside latest) must NOT bypass a 0% halt.
  db.sqlite
    .query("INSERT INTO channel_rollout (channel, duration_hours, staging_percentage) VALUES ('beta', 0, 0)")
    .run()
  db.insert({
    channel: "beta",
    name: "desktop",
    version: "0.0.0-beta-20100",
    metadata,
    time: 1,
    active: true,
    minimum: true,
  })
  const previewHaltedYml = parse(await (await lookup(db.env, "beta/desktop/opencode/latest.yml")).text())
  expect(previewHaltedYml).toEqual({
    path: "opencode-desktop-win-x64.exe",
    version: "0.0.0-beta-20100",
    stagingPercentage: 0,
  })

  // 5% emits stagingPercentage: 5 across all desktop YAML manifest filenames.
  for (const manifest of ["latest.yml", "latest-mac.yml", "latest-linux.yml", "latest-linux-arm64.yml"]) {
    const parsed = parse(await (await lookup(db.env, `stage-5/desktop/opencode/${manifest}`)).text())
    expect(parsed.version).toBe("2.6.0")
    expect(parsed.stagingPercentage).toBe(5)
  }

  // With duration_hours = 0, staging_percentage does not affect 3-segment JSON or 4-segment direct file 302 redirects.
  for (const ch of ["stage-0", "stage-5"]) {
    const jsonRes = await lookup(db.env, `${ch}/desktop/opencode`)
    expect(jsonRes.status).toBe(200)
    const body = (await jsonRes.json()) as { version: string; stagingPercentage?: number }
    expect(body.version).toBe("2.6.0")
    expect(body.stagingPercentage).toBeUndefined()

    const fileRes = await lookup(db.env, `${ch}/desktop/opencode/opencode-desktop-win-x64.exe`)
    expect(fileRes.status).toBe(302)
    expect(fileRes.headers.get("Location")).toBe("https://opencode.ai/files/bin/2.6.0/opencode-desktop-win-x64.exe")
  }
})

test("desktop direct file redirects still follow channel duration_hours when nonzero", async () => {
  const db = database()
  const base = Date.parse("2026-10-13T03:00:00Z")
  setSystemTime(new Date(base + 1_000))
  db.sqlite
    .query("INSERT INTO channel_rollout (channel, duration_hours, staging_percentage) VALUES ('stage-ramp', 6, 5)")
    .run()
  db.insert({
    channel: "stage-ramp",
    name: "desktop",
    version: "2.5.1",
    metadata: {
      files: {
        "opencode-desktop-win-x64.exe": { url: "https://opencode.ai/files/bin/2.5.1/opencode-desktop-win-x64.exe" },
      },
    },
    time: base - 10 * 3_600_000,
  })
  db.insert({
    channel: "stage-ramp",
    name: "desktop",
    version: "2.6.0",
    metadata: {
      files: {
        "opencode-desktop-win-x64.exe": { url: "https://opencode.ai/files/bin/2.6.0/opencode-desktop-win-x64.exe" },
      },
    },
    time: base,
    active: true,
  })

  // Missing IP waits for the full 6h time ramp and falls back to 2.5.1.
  const fileRes = await lookup(db.env, "stage-ramp/desktop/opencode/opencode-desktop-win-x64.exe")
  expect(fileRes.status).toBe(302)
  expect(fileRes.headers.get("Location")).toBe("https://opencode.ai/files/bin/2.5.1/opencode-desktop-win-x64.exe")
})

test("configureRollout validates staging_percentage, preserves existing value when omitted, and invalidates local isolate cache", async () => {
  const db = database()
  setSystemTime(new Date("2026-10-13T04:00:00Z"))
  db.insert({
    channel: "stage-cache",
    name: "desktop",
    version: "2.6.0",
    metadata: { manifests: { "desktop.yml": { path: "opencode-desktop-win-x64.exe" } } },
    time: 1,
    active: true,
  })

  // Prime the rollout cache with default (100% -> omitted).
  const initial = parse(await (await lookup(db.env, "stage-cache/desktop/opencode/latest.yml")).text())
  expect("stagingPercentage" in initial).toBe(false)

  // Duration-only POST on a brand-new channel row inserts with DB default staging_percentage = 100.
  const createDurationOnly = await configureRollout(
    new Request("https://opencode.ai/update/admin/rollout", {
      method: "POST",
      body: new URLSearchParams({ channel: "stage-cache", duration_hours: "0" }),
    }),
    db.env,
  )
  expect(createDurationOnly.status).toBe(303)
  expect(
    db.sqlite.query("SELECT duration_hours, staging_percentage FROM channel_rollout WHERE channel = 'stage-cache'").get(),
  ).toEqual({ duration_hours: 0, staging_percentage: 100 })

  // Updating staging_percentage to 5 invalidates this isolate's rollout cache immediately (other isolates refresh within 60s).
  const save5 = await configureRollout(
    new Request("https://opencode.ai/update/admin/rollout", {
      method: "POST",
      body: new URLSearchParams({ channel: "stage-cache", duration_hours: "0", staging_percentage: "5" }),
    }),
    db.env,
  )
  expect(save5.status).toBe(303)
  const staged = parse(await (await lookup(db.env, "stage-cache/desktop/opencode/latest.yml")).text())
  expect(staged.stagingPercentage).toBe(5)

  // Admin page renders persisted staging_percentage and propagation guidance.
  const adminRes = await admin(new Request("https://opencode.ai/update/admin"), db.env)
  expect(adminRes.status).toBe(200)
  const html = await adminRes.text()
  expect(html).toContain('name="staging_percentage"')
  expect(html).toContain('value="5"')
  expect(html).toContain("60 seconds")

  // Omitting staging_percentage (e.g. from a stale pre-deploy form) updates duration_hours only and preserves 5%.
  const omitAt5 = await configureRollout(
    new Request("https://opencode.ai/update/admin/rollout", {
      method: "POST",
      body: new URLSearchParams({ channel: "stage-cache", duration_hours: "2" }),
    }),
    db.env,
  )
  expect(omitAt5.status).toBe(303)
  expect(
    db.sqlite.query("SELECT duration_hours, staging_percentage FROM channel_rollout WHERE channel = 'stage-cache'").get(),
  ).toEqual({ duration_hours: 2, staging_percentage: 5 })
  const stillStaged = parse(await (await lookup(db.env, "stage-cache/desktop/opencode/latest.yml")).text())
  expect(stillStaged.stagingPercentage).toBe(5)

  // Omitting staging_percentage on a halted 0% channel also preserves the 0% halt.
  const save0 = await configureRollout(
    new Request("https://opencode.ai/update/admin/rollout", {
      method: "POST",
      body: new URLSearchParams({ channel: "stage-cache", duration_hours: "0", staging_percentage: "0" }),
    }),
    db.env,
  )
  expect(save0.status).toBe(303)
  const omitAt0 = await configureRollout(
    new Request("https://opencode.ai/update/admin/rollout", {
      method: "POST",
      body: new URLSearchParams({ channel: "stage-cache", duration_hours: "1" }),
    }),
    db.env,
  )
  expect(omitAt0.status).toBe(303)
  expect(
    db.sqlite.query("SELECT duration_hours, staging_percentage FROM channel_rollout WHERE channel = 'stage-cache'").get(),
  ).toEqual({ duration_hours: 1, staging_percentage: 0 })
  const stillHalted = parse(await (await lookup(db.env, "stage-cache/desktop/opencode/latest.yml")).text())
  expect(stillHalted.stagingPercentage).toBe(0)

  // Explicitly blank or invalid staging_percentage values are rejected with 400 and leave 0% intact.
  for (const invalid of ["", "   ", "-1", "101", "12.5", "abc"]) {
    const res = await configureRollout(
      new Request("https://opencode.ai/update/admin/rollout", {
        method: "POST",
        body: new URLSearchParams({ channel: "stage-cache", duration_hours: "0", staging_percentage: invalid }),
      }),
      db.env,
    )
    expect(res.status).toBe(400)
  }
  const afterInvalid = parse(await (await lookup(db.env, "stage-cache/desktop/opencode/latest.yml")).text())
  expect(afterInvalid.stagingPercentage).toBe(0)

  // Explicit 100 reopens the halted channel and invalidates the local isolate cache.
  const reopen = await configureRollout(
    new Request("https://opencode.ai/update/admin/rollout", {
      method: "POST",
      body: new URLSearchParams({ channel: "stage-cache", duration_hours: "0", staging_percentage: "100" }),
    }),
    db.env,
  )
  expect(reopen.status).toBe(303)
  const full = parse(await (await lookup(db.env, "stage-cache/desktop/opencode/latest.yml")).text())
  expect("stagingPercentage" in full).toBe(false)
})

test("parses opencode/<channel>/<version>/desktop User-Agent without pinning to minimum", async () => {
  const db = database()
  setSystemTime(new Date(Date.now() + 360_000))
  db.insert({ channel: "latest", name: "desktop", version: "2.5.1", time: 1, minimum: true })
  db.insert({ channel: "latest", name: "desktop", version: "2.6.0", time: 2, active: true })

  // Desktop at or above minimum receives active release.
  expect(
    await version(
      await lookup(db.env, "latest/desktop/opencode", { "User-Agent": "opencode/latest/2.6.0/desktop" }),
    ),
  ).toBe("2.6.0")
  expect(
    await version(
      await lookup(db.env, "latest/desktop/opencode", { "User-Agent": "opencode/latest/2.5.1/desktop" }),
    ),
  ).toBe("2.6.0")

  // Desktop below minimum receives minimum.
  expect(
    await version(
      await lookup(db.env, "latest/desktop/opencode", { "User-Agent": "opencode/latest/2.5.0/desktop" }),
    ),
  ).toBe("2.5.1")

  // Desktop switching channels from beta to latest receives active release.
  expect(
    await version(
      await lookup(db.env, "latest/desktop/opencode", { "User-Agent": "opencode/beta/0.0.0-beta-100/desktop" }),
    ),
  ).toBe("2.6.0")
})

test("exempts browser-engine and office-engine from channel_rollout time ramps", async () => {
  const db = database()
  const base = Date.parse("2026-10-13T06:00:00Z")
  setSystemTime(new Date(base + 1_000))
  db.sqlite
    .query("INSERT INTO channel_rollout (channel, duration_hours, staging_percentage) VALUES ('engine-ramp', 24, 5)")
    .run()

  db.insert({
    channel: "engine-ramp",
    name: "browser-engine",
    version: "1.0.0",
    metadata: { files: { "browser-engine.tar.gz": { url: "https://opencode.ai/files/bin/1.0.0/browser-engine.tar.gz" } } },
    time: base,
    active: true,
  })
  db.insert({
    channel: "engine-ramp",
    name: "office-engine",
    version: "1.0.0",
    metadata: { files: { "office-engine.tar.gz": { url: "https://opencode.ai/files/bin/1.0.0/office-engine.tar.gz" } } },
    time: base,
    active: true,
  })
  db.insert({
    channel: "engine-ramp",
    name: "cli",
    version: "2.6.0",
    time: base,
    active: true,
  })

  // Missing IP waits for full 24h ramp: CLI has no fallback and 404s, while engines serve immediately.
  expect((await lookup(db.env, "engine-ramp/cli/opencode")).status).toBe(404)
  expect(await version(await lookup(db.env, "engine-ramp/browser-engine/opencode"))).toBe("1.0.0")
  expect(await version(await lookup(db.env, "engine-ramp/office-engine/opencode"))).toBe("1.0.0")

  const fileRes = await lookup(db.env, "engine-ramp/browser-engine/opencode/browser-engine.tar.gz")
  expect(fileRes.status).toBe(302)
  expect(fileRes.headers.get("Location")).toBe("https://opencode.ai/files/bin/1.0.0/browser-engine.tar.gz")

  const channelRes = await lookup(db.env, "engine-ramp")
  expect(channelRes.status).toBe(200)
  const channelBody = (await channelRes.json()) as { artifacts: { name: string; version: string }[] }
  expect(channelBody.artifacts.map((a) => a.name)).toEqual(["browser-engine", "office-engine"])
})

test("cachedRead measures TTL from read start and prevents stale in-flight reads from overwriting invalidations or newer results", async () => {
  const metadata = { manifests: { "desktop.yml": { path: "opencode-desktop-win-x64.exe" } } }

  // 1. Expiry is measured from read start, not completion.
  const ttlDb = database()
  ttlDb.insert({ channel: "ttl-start", name: "desktop", version: "2.6.0", metadata, time: 1, active: true })
  const base = Date.parse("2026-10-13T08:00:00Z")
  setSystemTime(new Date(base))
  const origPrepare = ttlDb.env.DB.prepare
  let releaseFirst!: () => void
  let holdFirst = true
  ttlDb.env.DB.prepare = ((sql: string) => {
    const stmt = origPrepare.call(ttlDb.env.DB, sql)
    if (!holdFirst || !sql.includes("channel_rollout")) return stmt
    holdFirst = false
    return {
      ...stmt,
      bind: (...values: unknown[]) => ({
        ...stmt.bind(...values),
        first: async () => {
          await new Promise<void>((resolve) => (releaseFirst = resolve))
          return stmt.bind(...values).first()
        },
      }),
    }
  }) as typeof origPrepare

  const slowLookup = lookup(ttlDb.env, "ttl-start/desktop/opencode/latest.yml")
  // Advance 30s while the D1 read is still in flight, then let it finish.
  setSystemTime(new Date(base + 30_000))
  releaseFirst()
  const firstYml = parse(await (await slowLookup).text())
  expect("stagingPercentage" in firstYml).toBe(false)

  // Write 0% directly to D1 (simulating another isolate's write). At base + 59_000ms the entry is still cached,
  // but at base + 60_001ms it must be expired even though only 30_001ms passed since the slow read completed.
  ttlDb.sqlite
    .query("INSERT INTO channel_rollout (channel, duration_hours, staging_percentage) VALUES ('ttl-start', 0, 0)")
    .run()
  setSystemTime(new Date(base + 59_000))
  const cachedYml = parse(await (await lookup(ttlDb.env, "ttl-start/desktop/opencode/latest.yml")).text())
  expect("stagingPercentage" in cachedYml).toBe(false)
  setSystemTime(new Date(base + 60_001))
  const refreshedYml = parse(await (await lookup(ttlDb.env, "ttl-start/desktop/opencode/latest.yml")).text())
  expect(refreshedYml.stagingPercentage).toBe(0)

  // 2. An in-flight pre-write read that resolves after configureRollout invalidation must not repopulate stale 100%.
  const raceDb = database()
  raceDb.insert({ channel: "ttl-race", name: "desktop", version: "2.6.0", metadata, time: 1, active: true })
  setSystemTime(new Date(base + 120_000))
  const racePrepare = raceDb.env.DB.prepare
  let releaseStale!: () => void
  let holdStale = true
  raceDb.env.DB.prepare = ((sql: string) => {
    const stmt = racePrepare.call(raceDb.env.DB, sql)
    if (!holdStale || !sql.includes("channel_rollout")) return stmt
    holdStale = false
    return {
      ...stmt,
      bind: (...values: unknown[]) => ({
        ...stmt.bind(...values),
        first: async () => {
          const preWrite = await stmt.bind(...values).first()
          await new Promise<void>((resolve) => (releaseStale = resolve))
          return preWrite
        },
      }),
    }
  }) as typeof racePrepare

  const preWriteLookup = lookup(raceDb.env, "ttl-race/desktop/opencode/latest.yml")
  await Promise.resolve()
  const haltRes = await configureRollout(
    new Request("https://opencode.ai/update/admin/rollout", {
      method: "POST",
      body: new URLSearchParams({ channel: "ttl-race", duration_hours: "0", staging_percentage: "0" }),
    }),
    raceDb.env,
  )
  expect(haltRes.status).toBe(303)
  releaseStale()
  const preWriteYml = parse(await (await preWriteLookup).text())
  expect("stagingPercentage" in preWriteYml).toBe(false)

  // Next lookup must see the 0% halt rather than stale 100% repopulated by the pre-write read.
  const postHaltYml = parse(await (await lookup(raceDb.env, "ttl-race/desktop/opencode/latest.yml")).text())
  expect(postHaltYml.stagingPercentage).toBe(0)

  // 3. An older slower read finishing after a newer read must not overwrite the newer cached result.
  const orderDb = database()
  orderDb.insert({ channel: "ttl-order", name: "desktop", version: "2.6.0", metadata, time: 1, active: true })
  setSystemTime(new Date(base + 240_000))
  const orderPrepare = orderDb.env.DB.prepare
  let releaseOlder!: () => void
  let holdOlder = true
  orderDb.env.DB.prepare = ((sql: string) => {
    const stmt = orderPrepare.call(orderDb.env.DB, sql)
    if (!holdOlder || !sql.includes("channel_rollout")) return stmt
    holdOlder = false
    return {
      ...stmt,
      bind: (...values: unknown[]) => ({
        ...stmt.bind(...values),
        first: async () => {
          const older = await stmt.bind(...values).first()
          await new Promise<void>((resolve) => (releaseOlder = resolve))
          return older
        },
      }),
    }
  }) as typeof orderPrepare

  const olderLookup = lookup(orderDb.env, "ttl-order/desktop/opencode/latest.yml")
  await Promise.resolve()
  orderDb.sqlite
    .query("INSERT INTO channel_rollout (channel, duration_hours, staging_percentage) VALUES ('ttl-order', 0, 5)")
    .run()
  const newerYml = parse(await (await lookup(orderDb.env, "ttl-order/desktop/opencode/latest.yml")).text())
  expect(newerYml.stagingPercentage).toBe(5)

  releaseOlder()
  await olderLookup
  const stillNewerYml = parse(await (await lookup(orderDb.env, "ttl-order/desktop/opencode/latest.yml")).text())
  expect(stillNewerYml.stagingPercentage).toBe(5)
})
