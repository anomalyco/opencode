import { describe, expect, test } from "bun:test"
import { mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import path from "node:path"
import { EgressPolicy } from "../src/egress-policy.js"

describe("EgressPolicy protection and dev loopback support", () => {
  test("blocks cloud metadata, link-local, unspecified, multicast, and IPv4-mapped/NAT64/6to4 bypasses", () => {
    const policy = EgressPolicy.makePolicy({ allowPrivateLan: true })
    const blocked = [
      ["169.254.169.254", 80, "169.254.169.254"],
      ["169.254.170.2", 80, "169.254.170.2"],
      ["100.100.100.200", 80, "100.100.100.200"],
      ["metadata.google.internal", 80, "169.254.169.254"],
      ["metadata.goog", 80, "1.1.1.1"],
      ["fd00:ec2::254", 80, "fd00:ec2::254"],
      ["fe80::1", 80, "fe80::1"],
      ["::ffff:169.254.169.254", 80, "::ffff:169.254.169.254"],
      ["64:ff9b::169.254.169.254", 80, "64:ff9b::169.254.169.254"],
      ["2002:a9fe:a9fe::1", 80, "2002:a9fe:a9fe::1"],
      ["0.0.0.0", 80, "0.0.0.0"],
      ["::", 80, "::"],
      ["224.0.0.1", 80, "224.0.0.1"],
      ["255.255.255.255", 80, "255.255.255.255"],
    ] as const
    for (const [host, port, ip] of blocked) {
      expect(policy.evaluateAddress(host, port, ip).allowed).toBe(false)
    }
    // Non-standard decimal/hex IPv4 literals resolve and classify as metadata too
    expect(EgressPolicy.parseIpLiteral("2852039166")).toEqual({ address: "169.254.169.254", family: 4 })
    expect(EgressPolicy.parseIpLiteral("0xa9fea9fe")).toEqual({ address: "169.254.169.254", family: 4 })
  })

  test("allows custom loopback dev hostnames on non-reserved ports while protecting management, server, and private LAN targets", () => {
    const policy = EgressPolicy.makePolicy({ reservedLocalPorts: () => new Set([4096]), allowPrivateLan: false })
    const allowed = (name: string, port: number, ip: string) => policy.evaluateAddress(name, port, ip).allowed
    expect(allowed("example.com", 443, "93.184.216.34")).toBe(true)
    expect(allowed("localhost", 5173, "::1")).toBe(true)
    expect(allowed("app.localhost", 24678, "127.0.0.1")).toBe(true)
    // Custom loopback dev hostnames (e.g. split-origin Vite) work with zero config on non-reserved ports
    expect(allowed("assets.dev.example", 3001, "127.0.0.1")).toBe(true)
    expect(allowed("assets.dev.example", 24678, "::1")).toBe(true)
    expect(allowed("assets.dev.example", 3001, "::ffff:127.0.0.1")).toBe(true)
    // Management and OpenCode's own local ports stay blocked on all loopback hostnames
    expect(allowed("localhost", 4096, "::1")).toBe(false)
    expect(allowed("localhost", 22, "127.0.0.1")).toBe(false)
    expect(allowed("assets.dev.example", 4096, "127.0.0.1")).toBe(false)
    expect(allowed("assets.dev.example", 22, "127.0.0.1")).toBe(false)
    // Private LAN remains default-deny unless granted
    expect(allowed("dev.internal", 5173, "192.168.1.50")).toBe(false)
    policy.grant("dev.internal", 5173, [24678])
    expect(allowed("dev.internal", 5173, "192.168.1.50")).toBe(true)
    expect(allowed("dev.internal", 24678, "192.168.1.50")).toBe(true)
    expect(allowed("dev.internal", 9999, "192.168.1.50")).toBe(false)
    expect(() => policy.grant("169.254.169.254", 80)).toThrow(EgressPolicy.EgressDeniedError)
    expect(() => policy.grant("localhost", 4096)).toThrow(EgressPolicy.EgressDeniedError)
    expect(() => policy.grant("dev.internal", 22)).toThrow(EgressPolicy.EgressDeniedError)
  })

  test("rejects a mixed-class DNS answer even when every individual address is allowed", async () => {
    const policy = EgressPolicy.makePolicy({
      resolve: async () => [
        { address: "93.184.216.34", family: 4 },
        { address: "::1", family: 6 },
      ],
    })
    await expect(policy.resolveTarget({ host: "preview.example", port: 5173 })).rejects.toThrow(
      /mixed public and loopback/i,
    )
  })

  test("blocks public->loopback and loopback->public DNS rebinding including concurrent races and granted hosts", async () => {
    let phase: "public" | "loopback" | "private" = "public"
    const pinnedHosts = new Map<string, EgressPolicy.PinnableAddressClass>()
    const policy = EgressPolicy.makePolicy({
      pinnedHosts,
      hostsFilePath: "/nonexistent/hosts",
      resolve: async () => {
        if (phase === "public") return [{ address: "93.184.216.34", family: 4 }]
        if (phase === "private") return [{ address: "192.168.1.50", family: 4 }]
        return [{ address: "127.0.0.1", family: 4 }]
      },
    })

    // Even a navigation-granted host cannot rebind from public -> loopback or public -> private.
    policy.grant("rebind.evil.example", 3001)
    await expect(policy.resolveTarget({ host: "rebind.evil.example", port: 3001 })).resolves.toEqual([
      { address: "93.184.216.34", family: 4 },
    ])
    phase = "loopback"
    await expect(policy.resolveTarget({ host: "rebind.evil.example", port: 3001 })).rejects.toThrow(
      /Blocked DNS rebinding.*resolved to public earlier/,
    )
    phase = "private"
    await expect(policy.resolveTarget({ host: "rebind.evil.example", port: 3001 })).rejects.toThrow(
      /Blocked DNS rebinding.*resolved to public earlier/,
    )

    // Reverse direction: loopback -> public is also blocked (defeats pooled-socket rebinding).
    phase = "loopback"
    await expect(policy.resolveTarget({ host: "local-first.example", port: 3001 })).resolves.toEqual([
      { address: "127.0.0.1", family: 4 },
    ])
    phase = "public"
    await expect(policy.resolveTarget({ host: "local-first.example", port: 3001 })).rejects.toThrow(
      /Blocked DNS rebinding.*resolved to loopback earlier/,
    )

    // Concurrent race between public and loopback resolutions: first pins, second is refused.
    let call = 0
    const racePolicy = EgressPolicy.makePolicy({
      hostsFilePath: "/nonexistent/hosts",
      resolve: async () => {
        call += 1
        if (call === 1) return [{ address: "93.184.216.34", family: 4 }]
        return [{ address: "127.0.0.1", family: 4 }]
      },
    })
    const results = await Promise.allSettled([
      racePolicy.resolveTarget({ host: "race.example", port: 3001 }),
      racePolicy.resolveTarget({ host: "race.example", port: 3001 }),
    ])
    expect(results.filter((r) => r.status === "fulfilled")).toHaveLength(1)
    expect(results.filter((r) => r.status === "rejected")).toHaveLength(1)
  })

  test("allows public->loopback switch only when server hosts file explicitly maps the hostname to loopback", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "opencode-hosts-"))
    const hostsPath = path.join(dir, "hosts")
    writeFileSync(hostsPath, "# local dev overrides\n127.0.0.1   myapp.example. # comment\n::1  v6.example\n192.168.1.20 lan.example\n")
    try {
      let toLoopback = false
      const policy = EgressPolicy.makePolicy({
        hostsFilePath: hostsPath,
        resolve: async () =>
          toLoopback ? [{ address: "127.0.0.1", family: 4 }] : [{ address: "93.184.216.34", family: 4 }],
      })

      await policy.resolveTarget({ host: "myapp.example", port: 3001 })
      await policy.resolveTarget({ host: "unlisted.example", port: 3001 })
      await policy.resolveTarget({ host: "lan.example", port: 3001 })

      toLoopback = true
      // Explicitly mapped to 127.0.0.1 in hosts file -> re-pins to loopback and allows.
      await expect(policy.resolveTarget({ host: "myapp.example", port: 3001 })).resolves.toEqual([
        { address: "127.0.0.1", family: 4 },
      ])
      // Not mapped to loopback in hosts file -> still blocked as DNS rebinding.
      await expect(policy.resolveTarget({ host: "unlisted.example", port: 3001 })).rejects.toThrow(
        EgressPolicy.EgressDeniedError,
      )
      await expect(policy.resolveTarget({ host: "lan.example", port: 3001 })).rejects.toThrow(
        EgressPolicy.EgressDeniedError,
      )
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  })

  test("fails closed on new loopback/private hosts when the pin table reaches capacity", async () => {
    const policy = EgressPolicy.makePolicy({
      maxPinnedHosts: 2,
      hostsFilePath: "/nonexistent/hosts",
      resolve: async (host) =>
        host.startsWith("local") ? [{ address: "127.0.0.1", family: 4 }] : [{ address: "93.184.216.34", family: 4 }],
    })
    await policy.resolveTarget({ host: "a.example", port: 443 })
    await policy.resolveTarget({ host: "b.example", port: 443 })
    // Pin table is now full (2/2): new public hosts still resolve, new loopback hosts fail closed.
    await expect(policy.resolveTarget({ host: "c.example", port: 443 })).resolves.toEqual([
      { address: "93.184.216.34", family: 4 },
    ])
    await expect(policy.resolveTarget({ host: "local-new.example", port: 3001 })).rejects.toThrow(/pin table is full/i)
    // Existing pins are never evicted by overflow attempts.
    await expect(policy.resolveTarget({ host: "a.example", port: 443 })).resolves.toEqual([
      { address: "93.184.216.34", family: 4 },
    ])
  })
})
