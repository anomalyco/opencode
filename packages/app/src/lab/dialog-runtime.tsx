import type { IntegrationInfo, PluginInfo, UsageLimitsInfo } from "@opencode/client/promise"
import { QueryClient, QueryClientProvider } from "@tanstack/solid-query"
import type { ParentProps } from "solid-js"
import { GO_INSTALL_ID_KEY, goOnboardingArm, type GoArm } from "@/onboarding/arm"
import { LocalProvider } from "@/providers/models/selection"
import { ModelsProvider } from "@/providers/models/models"
import { Persist } from "@/runtime/persistence/storage"
import { PlatformProvider, type Platform } from "@/runtime/platform/platform"
import { PluginRoot } from "@/runtime/plugin/root"
import { ServerProvider } from "@/runtime/server/current"
import { GlobalProvider } from "@/runtime/server/runtime"
import { ServerConnection, ServersProvider } from "@/runtime/server/registry"
import { SettingsProvider } from "@/settings/model"
import { CommandProvider } from "@/shell/commands/command"
import { ProjectIconsProvider } from "@/shell/layout/project-icons"
import { TabsProvider } from "@/shell/tabs/tabs"
import { LocationProvider } from "@/workspaces/location"

const LAB_SERVER_URL = "http://localhost:0"

const LAB_UNAUTHORIZED_URL = "http://locked.opencode.local:4096"

const LAB_HOME = "/Users/alex"

export const LAB_DIRECTORY = "/Users/alex/work/opencode"

export const LAB_SERVER: ServerConnection.Http = {
  type: "http",
  displayName: "This computer",
  http: { url: LAB_SERVER_URL },
}

export const LAB_LOCKED_SERVER: ServerConnection.Http = {
  type: "http",
  displayName: "Staging server",
  http: { url: LAB_UNAUTHORIZED_URL },
}

type DirectoryEntry = {
  name: string
  type: "file" | "directory"
}

const directoryTree = {
  "/": [{ name: "Users", type: "directory" }],
  "/Users": [{ name: "alex", type: "directory" }],
  [LAB_HOME]: [
    { name: "work", type: "directory" },
    { name: "notes", type: "directory" },
  ],
  "/Users/alex/work": [
    { name: "opencode", type: "directory" },
    { name: "docs", type: "directory" },
    { name: "website", type: "directory" },
  ],
  [LAB_DIRECTORY]: [
    { name: ".git", type: "directory" },
    { name: "apps", type: "directory" },
    { name: "docs", type: "directory" },
    { name: "packages", type: "directory" },
    { name: "package.json", type: "file" },
    { name: "README.md", type: "file" },
  ],
  [`${LAB_DIRECTORY}/apps`]: [
    { name: "desktop", type: "directory" },
    { name: "web", type: "directory" },
  ],
  [`${LAB_DIRECTORY}/docs`]: [
    { name: "architecture.md", type: "file" },
    { name: "dialogs.md", type: "file" },
  ],
  [`${LAB_DIRECTORY}/packages`]: [
    { name: "app", type: "directory" },
    { name: "core", type: "directory" },
    { name: "ui", type: "directory" },
  ],
  "/Users/alex/work/docs": [
    { name: ".git", type: "directory" },
    { name: "guides", type: "directory" },
  ],
  "/Users/alex/work/website": [
    { name: ".git", type: "directory" },
    { name: "src", type: "directory" },
  ],
} satisfies Record<string, DirectoryEntry[]>

export const LAB_PROJECTS = [
  {
    id: "prj_opencode",
    worktree: LAB_DIRECTORY,
    canonical: LAB_DIRECTORY,
    name: "opencode",
    vcs: "git" as const,
    sandboxes: ["/Users/alex/work/opencode-dialogs"],
    time: { created: Date.UTC(2026, 8, 1), updated: Date.UTC(2026, 9, 28), active: Date.UTC(2026, 9, 28) },
  },
  {
    id: "prj_docs",
    worktree: "/Users/alex/work/docs",
    canonical: "/Users/alex/work/docs",
    name: "docs",
    vcs: "git" as const,
    sandboxes: [],
    time: { created: Date.UTC(2026, 8, 5), updated: Date.UTC(2026, 9, 20), active: Date.UTC(2026, 9, 20) },
  },
  {
    id: "prj_website",
    worktree: "/Users/alex/work/website",
    canonical: "/Users/alex/work/website",
    name: "website",
    vcs: "git" as const,
    sandboxes: [],
    time: { created: Date.UTC(2026, 8, 10), updated: Date.UTC(2026, 9, 15), active: Date.UTC(2026, 9, 15) },
  },
]

const defaultProviders = [
  { id: "opencode-go", name: "OpenCode Go", package: "opencode-go", activation: "enabled" },
  { id: "opencode", name: "OpenCode Zen", package: "opencode", activation: "enabled" },
  { id: "anthropic", name: "Anthropic", package: "anthropic", activation: "enabled" },
]

const releasedRecent = Date.UTC(2026, 9, 1)

const releasedOlder = Date.UTC(2025, 1, 1)

function modelRecord(input: {
  id: string
  providerID: string
  name: string
  inputCost: number
  outputCost: number
  released?: number
  variants?: string[]
}) {
  return {
    id: input.id,
    modelID: input.id,
    providerID: input.providerID,
    name: input.name,
    capabilities: { tools: true, reasoning: true, input: ["text", "image"], output: ["text"] },
    variants: (input.variants ?? []).map((id) => ({ id, settings: {} })),
    time: { released: input.released ?? releasedRecent },
    cost: [{ input: input.inputCost, output: input.outputCost, cache: { read: 0, write: 0 } }],
    status: "active",
    enabled: true,
    limit: { context: 200_000, output: 64_000 },
  }
}

const defaultModels = [
  modelRecord({
    id: "deepseek-v4-pro",
    providerID: "opencode-go",
    name: "DeepSeek V4 Pro",
    inputCost: 1,
    outputCost: 3,
    released: releasedOlder,
  }),
  modelRecord({
    id: "glm-5",
    providerID: "opencode-go",
    name: "GLM-5",
    inputCost: 1,
    outputCost: 2,
    released: releasedOlder,
  }),
  modelRecord({
    id: "kimi-k3",
    providerID: "opencode-go",
    name: "Kimi K3",
    inputCost: 1,
    outputCost: 3,
    variants: ["fast", "thinking"],
  }),
  modelRecord({
    id: "big-pickle",
    providerID: "opencode",
    name: "Big Pickle",
    inputCost: 0,
    outputCost: 0,
  }),
  modelRecord({
    id: "claude-opus-5-5",
    providerID: "opencode",
    name: "Claude Opus 5.5",
    inputCost: 5,
    outputCost: 25,
    variants: ["high", "max"],
  }),
  modelRecord({
    id: "gpt-5-6",
    providerID: "opencode",
    name: "GPT-5.6",
    inputCost: 2.5,
    outputCost: 10,
    released: releasedOlder,
  }),
  modelRecord({
    id: "claude-sonnet-5",
    providerID: "anthropic",
    name: "Claude Sonnet 5",
    inputCost: 3,
    outputCost: 15,
    variants: ["thinking"],
  }),
]

const fixtureIntegrations = [
  {
    id: "anthropic",
    name: "Anthropic",
    methods: [{ type: "key", label: "API key" }],
    connections: [
      {
        type: "credential",
        id: "cred_anthropic_work",
        method: "key",
        label: "Work account",
      },
    ],
  },
  {
    id: "opencode",
    name: "OpenCode Console",
    methods: [
      { type: "oauth", id: "console", label: "OpenCode Console account" },
      { type: "key", label: "API key (service account)" },
    ],
    connections: [],
  },
  {
    id: "opencode-go",
    name: "OpenCode Go",
    methods: [{ type: "oauth", id: "go", label: "Sign in with OpenCode" }],
    connections: [],
  },
  {
    id: "openai",
    name: "OpenAI",
    methods: [
      { type: "oauth", id: "chatgpt", label: "ChatGPT Plus / Pro" },
      { type: "key", label: "API key" },
    ],
    connections: [],
  },
  {
    id: "github-copilot",
    name: "GitHub Copilot",
    methods: [{ type: "oauth", id: "copilot", label: "Sign in with GitHub" }],
    connections: [],
  },
  {
    id: "xai",
    name: "xAI",
    methods: [
      { type: "oauth", id: "device", label: "SuperGrok Subscription" },
      { type: "key", label: "Manually enter API Key" },
    ],
    connections: [],
  },
  {
    id: "gitlab",
    name: "GitLab",
    methods: [
      {
        type: "oauth",
        id: "pkce",
        label: "Login with GitLab (OAuth)",
        form: [
          {
            key: "instanceUrl",
            type: "string",
            title: "GitLab instance URL",
            description: "Use gitlab.com, or the URL of your self-managed instance.",
            placeholder: "https://gitlab.com",
          },
        ],
      },
    ],
    connections: [],
  },
  {
    id: "snowflake-cortex",
    name: "Snowflake Cortex",
    methods: [
      {
        type: "oauth",
        id: "browser",
        label: "Login with Snowflake (External Browser)",
        form: [
          { key: "account", type: "string", title: "Snowflake account", placeholder: "org-account", required: true },
        ],
      },
    ],
    connections: [],
  },
  {
    id: "amazon-bedrock",
    name: "Amazon Bedrock",
    methods: [
      { type: "key", label: "Bedrock API key" },
      {
        type: "external",
        id: "aws-profile",
        label: "AWS profile (SSO or named profile)",
        form: [
          {
            key: "profile",
            type: "string",
            title: "AWS profile",
            description: "Profiles from ~/.aws/config.",
            required: true,
            custom: true,
            options: [
              { value: "default", label: "default" },
              { value: "work-sso", label: "work-sso", description: "SSO · us-east-1" },
            ],
          },
        ],
      },
    ],
    connections: [],
  },
  {
    id: "acme-search",
    name: "Acme Search",
    methods: [
      {
        type: "key",
        label: "API key",
        form: [
          {
            key: "sources",
            type: "multiselect",
            title: "Sources to search",
            minItems: 1,
            custom: true,
            options: [
              { value: "web", label: "Web" },
              { value: "news", label: "News", description: "Articles from the last 30 days" },
              { value: "code", label: "Code" },
            ],
          },
          { key: "safe", type: "boolean", title: "Use safe search?", default: true },
        ],
      },
    ],
    connections: [],
  },
  {
    id: "acme-cloud",
    name: "Acme Cloud",
    methods: [
      {
        type: "oauth",
        id: "browser",
        label: "Sign in",
        form: [
          {
            key: "terms",
            type: "external",
            url: "https://acme.example/terms",
            title: "Accept the Acme terms",
            description: "Open the link, accept the terms, then come back.",
          },
        ],
      },
    ],
    connections: [],
  },
  {
    id: "acme-cli",
    name: "Acme CLI",
    methods: [{ type: "command", id: "login", label: "Log in", command: ["acme", "login"] }],
    connections: [],
  },
  {
    id: "acme-code",
    name: "Acme Code",
    methods: [{ type: "oauth", id: "code", label: "Acme account" }],
    connections: [],
  },
  {
    id: "acme-terms",
    name: "Acme Terms",
    methods: [{ type: "oauth", id: "browser", label: "Sign in" }],
    connections: [],
  },
  {
    id: "acme-broken",
    name: "Acme Broken",
    methods: [{ type: "oauth", id: "browser", label: "Sign in" }],
    connections: [],
  },
  {
    id: "claude-agent",
    name: "Claude Agent",
    methods: [{ type: "external", id: "claude-login", label: "Claude Code login (claude auth login)" }],
    connections: [],
  },
  {
    id: "google",
    name: "Google",
    methods: [{ type: "key", label: "API key" }],
    connections: [],
  },
  {
    id: "google-ai-plan",
    name: "Google AI Ultra plan",
    methods: [{ type: "oauth", id: "google", label: "Sign in with Google (AI Ultra)" }],
    connections: [],
  },
  {
    id: "openrouter",
    name: "OpenRouter",
    methods: [{ type: "key", label: "API key" }],
    connections: [],
  },
] satisfies IntegrationInfo[]

function jsonResponse<T>(body: T, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  })
}

function errorResponse(tag: string, message: string, status: number) {
  // SAFETY: the server's HTTP wire body for a tagged error, decoded at the OpenCode client boundary.
  // oxlint-disable-next-line anti-slop-effect/no-manual-tagged-construction -- see SAFETY above
  return jsonResponse({ _tag: tag, message }, status)
}

function noContentResponse() {
  return new Response(null, { status: 204 })
}

function locationEnvelope(directory: string) {
  const project =
    LAB_PROJECTS.find(
      (item) =>
        directory === item.worktree || directory.startsWith(`${item.worktree}/`) || item.sandboxes.includes(directory),
    ) ?? LAB_PROJECTS[0]

  return {
    directory,
    project: {
      id: project.id,
      directory: project.worktree,
      canonical: project.canonical,
    },
  }
}

const directoryEntries = new Map<string, DirectoryEntry[]>(Object.entries(directoryTree))

function listDirectoryEntries(root: string, path: string) {
  const clean = path === "/" ? "/" : path.replace(/\/+$/, "")

  const items = directoryEntries.get(clean)

  if (!items) return undefined
  const base = root === "/" ? "" : root.replace(/\/+$/, "")

  return items.map((entry) => {
    const absolute = clean === "/" ? `/${entry.name}` : `${clean}/${entry.name}`

    const relative = base && absolute.startsWith(`${base}/`) ? absolute.slice(base.length + 1) : absolute

    return {
      name: entry.name,
      path: relative,
      absolute,
      type: entry.type,
      ignored: false,
    }
  })
}

function findMatchingPaths(root: string, query: string, type: string | null) {
  const text = query.trim().toLowerCase()

  const base = root === "/" ? "" : root.replace(/\/+$/, "")

  return [...directoryEntries.entries()].flatMap(([parent, entries]) =>
    entries.flatMap((entry) => {
      if (entry.name === ".git") return []

      if (type && entry.type !== type) return []
      const absolute = parent === "/" ? `/${entry.name}` : `${parent}/${entry.name}`

      if (base && !absolute.startsWith(`${base}/`)) return []
      const relative = base ? absolute.slice(base.length + 1) : absolute.slice(1)

      if (text && !relative.toLowerCase().includes(text) && !entry.name.toLowerCase().includes(text)) return []

      return [
        {
          name: entry.name,
          path: relative,
          absolute,
          type: entry.type,
          ignored: false,
        },
      ]
    }),
  )
}

type DialogLabRuntimeOptions = {
  servers?: ServerConnection.Any[]
  platform?: Platform
  /** Replaces fixture integrations with the same id. */
  integrations?: IntegrationInfo[]
  /** The Console usage limits the location reports; signed out (`null`) by default. */
  usageLimits?: UsageLimitsInfo | null
  /** Flags the location reports as on; every flag is off by default. */
  flags?: string[]
  /** Leaves the flag request unanswered, so a page renders while the kill switch is still unknown. */
  flagsPending?: boolean
  /** Pins the Go onboarding experiment for a Desktop platform; Desktop defaults to `on`. */
  arm?: GoArm
  /** Runs as the Desktop app, where the Go onboarding experiment buckets installs. Web is the default. */
  desktop?: boolean
  /** Nothing connected yet, so only the keyless OpenCode provider and its models are listed. */
  firstRun?: boolean
}

const REDIRECT_PASTE = ["openai", "gitlab", "snowflake-cortex", "google-ai-plan"]

const SIGN_IN_NOTICES = new Map([
  [
    "google-ai-plan",
    "Requests on your Google AI Ultra plan follow Google's Unpaid Services Terms: Google logs prompts, code and responses to improve its models, including through human review. https://ai.google.dev/gemini-api/terms#unpaid-services",
  ],
  [
    "acme-terms",
    "Acme logs requests for review. https://acme.example/terms Plan limits also apply. https://acme.example/limits Ask your admin to raise them.",
  ],
])

/** Package plugins for the Plugins tab: two with a newer version, so its update controls show. */
const labPlugins: PluginInfo[] = [
  {
    id: "wakatime",
    source: { type: "package", target: "opencode-wakatime@latest", version: "1.2.0", outdated: true },
    features: { server: true },
    state: { status: "active" },
  },
  {
    id: "notifier",
    source: { type: "package", target: "opencode-notifier@latest", version: "0.4.1", outdated: true },
    features: { server: true, tui: true },
    state: { status: "active" },
  },
  {
    id: "review",
    source: { type: "package", target: "@acme/opencode-review@latest", version: "2.0.3" },
    features: { server: true },
    state: { status: "active" },
  },
]

export function createLabFetch(
  options: Pick<DialogLabRuntimeOptions, "integrations" | "usageLimits" | "flags" | "flagsPending" | "firstRun"> = {},
): typeof fetch {
  const overrides = options.integrations ?? []

  const fixtures = [
    ...overrides,
    ...fixtureIntegrations.filter((item) => !overrides.some((override) => override.id === item.id)),
  ]

  const integrations = options.firstRun ? fixtures.map((item) => ({ ...item, connections: [] })) : fixtures

  const providers = options.firstRun ? defaultProviders.filter((item) => item.id === "opencode") : defaultProviders

  const models = options.firstRun ? defaultModels.filter((item) => item.providerID === "opencode") : defaultModels

  const flags = Object.fromEntries((options.flags ?? []).map((key) => [key, true]))

  const encoder = new TextEncoder()

  const handler = async (input: RequestInfo | URL, init?: RequestInit) => {
    const raw = input instanceof Request ? input.url : input

    const url = new URL(raw, LAB_SERVER_URL)

    if (url.origin === new URL(LAB_UNAUTHORIZED_URL).origin) {
      return errorResponse("UnauthorizedError", "Authentication required", 401)
    }

    const directory =
      url.searchParams.get("location[directory]") ?? url.searchParams.get("directory") ?? LAB_DIRECTORY

    const location = locationEnvelope(directory)

    const method = (init?.method ?? (input instanceof Request ? input.method : "GET")).toUpperCase()

    const pathname = url.pathname

    if (pathname === "/api/event") {
      const signal = init?.signal ?? (input instanceof Request ? input.signal : undefined)

      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(
            encoder.encode(`data: ${JSON.stringify({ id: "evt_lab_1", type: "server.connected", data: {} })}\n\n`),
          )

          signal?.addEventListener("abort", () => controller.error(signal.reason), { once: true })
        },
      })

      return new Response(stream, {
        status: 200,
        headers: { "cache-control": "no-cache", "content-type": "text/event-stream" },
      })
    }

    if (pathname === "/api/info") {
      return jsonResponse({
        version: "2.0.0",
        pid: 1,
        hostname: "MacBook-Pro",
        urls: [LAB_SERVER_URL],
        paths: { tmp: "/tmp/opencode" },
      })
    }

    if (pathname === "/api/location") return jsonResponse(location)

    if (pathname === "/api/project") return jsonResponse(LAB_PROJECTS)

    if (pathname === "/api/worktree") {
      const projectID = url.searchParams.get("projectID")

      const project = LAB_PROJECTS.find((item) => item.id === projectID) ?? LAB_PROJECTS[0]

      return jsonResponse([
        { directory: project.worktree },
        ...project.sandboxes.map((sandbox) => ({ directory: sandbox, strategy: "git" })),
      ])
    }

    if (pathname === "/api/worktree/refresh") return noContentResponse()

    if (pathname === "/api/fs/list") {
      const path = url.searchParams.get("path") ?? directory

      const items = listDirectoryEntries(directory, path)

      if (!items) return errorResponse("NotFoundError", `Directory not found: ${path}`, 404)

      return jsonResponse({ location, data: items })
    }

    if (pathname === "/api/fs/find") {
      const query = url.searchParams.get("query") ?? ""

      const type = url.searchParams.get("type")

      return jsonResponse({ location, data: findMatchingPaths(directory, query, type) })
    }

    if (pathname === "/api/provider") return jsonResponse({ location, data: providers })

    if (pathname === "/api/model") return jsonResponse({ location, data: models })

    if (pathname === "/api/model/default") {
      return jsonResponse({ location, data: models.find((item) => item.id === "claude-opus-5-5") ?? null })
    }

    if (pathname === "/api/integration") return jsonResponse({ location, data: integrations })

    if (pathname.startsWith("/api/integration/")) {
      const rest = pathname.slice("/api/integration/".length).split("/")

      const integrationID = decodeURIComponent(rest[0] ?? "")

      if (rest.length === 1 && method === "GET") {
        const found = integrations.find((item) => item.id === integrationID) ?? {
          id: integrationID,
          name: integrationID,
          methods: [{ type: "key" as const, label: "API key" }],
          connections: [],
        }

        return jsonResponse({ location, data: found })
      }

      if (rest[1] === "connect" && rest[2] === "key" && method === "POST") return noContentResponse()

      if (rest[1] === "connect" && rest[2] === "oauth" && rest.length === 3 && method === "POST") {
        const now = Date.now()

        if (integrationID === "acme-broken")
          return errorResponse("InvalidRequestError", "The Acme sign-in service is unavailable. Try again later.", 400)

        return jsonResponse({
          location,
          data: {
            attemptID: "con_lab_1",
            // Device sign-ins show a code; some browser sign-ins also take the redirect URL pasted from another device.
            url:
              integrationID === "github-copilot" || integrationID === "xai"
                ? "https://example.test/device?user_code=KBSC-TK37"
                : integrationID === "opencode"
                  ? "https://opencode.ai/auth/device?user_code=WXYZ-2345"
                  : "https://opencode.ai/auth/authorize",
            instructions: "",
            mode: integrationID === "acme-code" ? "code" : "auto",
            paste: REDIRECT_PASTE.includes(integrationID) ? true : undefined,
            notice: SIGN_IN_NOTICES.get(integrationID),
            time: { created: now, expires: now + 600_000 },
          },
        })
      }

      if (rest[1] === "connect" && rest[2] === "command" && rest.length === 3 && method === "POST") {
        const now = Date.now()

        return jsonResponse({
          location,
          data: { attemptID: "con_lab_cmd", time: { created: now, expires: now + 600_000 } },
        })
      }

      if (rest[1] === "connect" && rest[2] === "command" && rest[3] && method === "GET") {
        const now = Date.now()

        return jsonResponse({
          location,
          data: {
            status: "pending",
            message:
              "$ acme login\nOpening https://acme.example/device in your browser…\nWaiting for you to approve this device.",
            time: { created: now, expires: now + 600_000 },
          },
        })
      }

      if (rest[1] === "connect" && rest[2] === "oauth" && rest[3] && method === "GET") {
        const now = Date.now()

        return jsonResponse({
          location,
          data: { status: "pending", time: { created: now, expires: now + 600_000 } },
        })
      }

      return noContentResponse()
    }

    if (pathname.startsWith("/api/credential/")) return noContentResponse()

    if (pathname === "/api/experimental/usage/limits") {
      return jsonResponse({ location, data: options.usageLimits ?? null })
    }

    if (pathname === "/api/agent") {
      return jsonResponse({
        location,
        data: [
          {
            id: "build",
            name: "Build",
            mode: "primary",
            hidden: false,
            request: { settings: {}, headers: {}, body: {} },
            permissions: [],
          },
        ],
      })
    }

    if (pathname === "/api/vcs") {
      return jsonResponse({ location, data: { branch: { current: "main", default: "main" } } })
    }

    if (pathname === "/api/vcs/branch") return jsonResponse({ location, data: ["main"] })

    if (pathname === "/api/session") {
      return jsonResponse({ data: [], cursor: {} })
    }

    if (pathname === "/api/session/active") return jsonResponse({ data: {} })

    if (pathname === "/api/plugin") return jsonResponse({ location, data: labPlugins, ready: true })

    if (pathname === "/api/plugin/check") return jsonResponse({ location, data: labPlugins })

    // Long enough to see Updating; the list keeps its flags, as a server whose check has not caught up would.
    if (pathname === "/api/plugin/update")
      return new Promise<Response>((resolve) => setTimeout(() => resolve(noContentResponse()), 1500))

    if (pathname === "/api/config" || pathname === "/api/config/shell") return jsonResponse([])

    if (pathname === "/api/mcp/resource") return jsonResponse({ location, data: { resources: [], templates: [] } })

    if (pathname.startsWith("/api/experimental/media/")) return new Response(null, { status: 404 })

    if (pathname === "/api/experimental/flag") {
      if (options.flagsPending) return new Promise<Response>(() => {})

      return jsonResponse({ location, data: flags })
    }

    return jsonResponse({ location, data: [] })
  }

  return Object.assign(handler, { preconnect: globalThis.fetch.preconnect })
}

export function createMemoryStorage() {
  const namespaces = new Map<string, Map<string, string>>()

  const bucket = (name = "default") => {
    const existing = namespaces.get(name)

    if (existing) return existing
    const created = new Map<string, string>()
    namespaces.set(name, created)

    return created
  }

  return (name?: string) => {
    const store = bucket(name)

    return {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => {
        store.set(key, value)
      },
      removeItem: (key: string) => {
        store.delete(key)
      },
    }
  }
}

/** Writes the install id the arm reader takes, so a lab page pins its arm like a real install would. */
function seedInstallID(storage: NonNullable<Platform["storage"]>, arm: GoArm) {
  const id = Array.from({ length: 1_000 }, (_, index) => `lab-install-${index}`).find(
    (candidate) => goOnboardingArm(candidate) === arm,
  )

  if (!id) throw new Error(`No lab install id buckets to ${arm}`)
  const target = Persist.global(GO_INSTALL_ID_KEY)
  storage(target.storage).setItem(target.key, JSON.stringify({ id }))
}

// The app's desktop storage survives the process; namespaced localStorage gives a lab the same across a reload
// without touching the plain web keys the app reads.
function createLabStorage() {
  return (name = "default") => ({
    getItem: (key: string) => localStorage.getItem(`opencode.lab:${name}:${key}`),
    setItem: (key: string, value: string) => localStorage.setItem(`opencode.lab:${name}:${key}`, value),
    removeItem: (key: string) => localStorage.removeItem(`opencode.lab:${name}:${key}`),
  })
}

// Standalone lab-server fixtures only: web persistence does not honor the storage override.
// Callers use *.standalone.lab.tsx so the in-app lab never mounts these providers.
export function DialogLabRuntime(props: ParentProps<DialogLabRuntimeOptions>) {
  const servers = () => props.servers ?? [LAB_SERVER]

  const platform: Platform =
    props.platform ??
    (props.desktop
      ? {
          platform: "desktop",
          os: "macos",
          windowID: "lab-window",
          openDirectoryPickerDialog: async () => null,
          openExternal() {},
          restart: async () => {},
          notify: async () => {},
          storage: createLabStorage(),
          fetch: createLabFetch(props),
        }
      : {
          platform: "web",
          openExternal() {},
          restart: async () => {},
          notify: async () => {},
          storage: createMemoryStorage(),
          fetch: createLabFetch(props),
        })

  // A Desktop page shows the treatment arm unless it pins the control. The id is seeded before the app reads it, so
  // the same bucket as a real install decides the page. Web is never bucketed.
  const arm = props.arm ?? (platform.platform === "desktop" ? "on" : undefined)

  if (arm && platform.platform === "desktop" && platform.storage) seedInstallID(platform.storage, arm)

  const client = new QueryClient({
    defaultOptions: {
      queries: {
        retry: false,
        refetchOnReconnect: false,
        refetchOnWindowFocus: false,
      },
      mutations: { retry: false },
    },
  })

  return (
    <PlatformProvider value={platform}>
      <QueryClientProvider client={client}>
        <PluginRoot>
          <ServersProvider canonicalLocalServer={ServerConnection.key(LAB_SERVER)} servers={servers()}>
            <SettingsProvider>
              <TabsProvider>
                <GlobalProvider>
                  <ProjectIconsProvider>
                    <CommandProvider>
                      <ServerProvider conn={servers()[0] ?? LAB_SERVER}>
                        <ModelsProvider directory={LAB_DIRECTORY}>
                          <LocationProvider directory={LAB_DIRECTORY}>
                            <LocalProvider>{props.children}</LocalProvider>
                          </LocationProvider>
                        </ModelsProvider>
                      </ServerProvider>
                    </CommandProvider>
                  </ProjectIconsProvider>
                </GlobalProvider>
              </TabsProvider>
            </SettingsProvider>
          </ServersProvider>
        </PluginRoot>
      </QueryClientProvider>
    </PlatformProvider>
  )
}
