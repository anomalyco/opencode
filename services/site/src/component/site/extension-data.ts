// Light product pages with copy from their READMEs and source. Browse is a product, listed on
// /product with the others and served at /product/browse. SSH and WSL, built-in desktop app extensions
// (anomalyco/opencode packages/gui-extensions), were listed under /extensions.

// SSH and WSL are left out for now, like Isocast in links.ts: to bring them back, restore "ssh" |
// "wsl" here, uncomment their entries below and their pages in routes/extensions (now redirects).
export type ExtensionSlug = "browse"

type Extension = {
  slug: ExtensionSlug
  name: string
  /** One line for the /product list. */
  body: string
  /** The page's `<title>`, 50–60 characters. */
  title: string
  /** The meta and share description, 120–160 characters. */
  description: string
  intro: string
  features: { title: string; body: string }[]
  /** How to get it: a command to copy, or where to find it in the desktop app. */
  install: { lead: string; note?: string; command?: string; commands?: { method: string; command: string }[] }
  /** The Chrome Web Store listing, when there is one. The page's main action. */
  store?: string
  /** The Mozilla Add-ons listing for Firefox, when there is one. */
  firefoxStore?: string
  source: string
  /** Listed with the products on /product, at /<slug>, instead of under Extensions. */
  product?: boolean
  /** For the page's structured data; every OS when left out. */
  operatingSystem?: string
  /** A hero still per theme (product-hero.tsx heroStills); the hero stays black when left out. */
  hero?: boolean
}

export type ExtensionLeadPart = { text: string; href?: string; code?: boolean }

/** Splits install copy on `[bracketed]` links (paired with store URLs in order) and `` `code` `` spans. */
export function extensionLeadParts(lead: string, stores: readonly (string | undefined)[] = []): ExtensionLeadPart[] {
  const hrefs = stores.filter((href): href is string => Boolean(href))
  let index = 0
  return lead.split(/(\[[^\]]+\]|`[^`]+`)/).map((part) => {
    if (part.startsWith("[") && part.endsWith("]")) {
      return { text: part.slice(1, -1), href: hrefs[index++] }
    }
    if (part.startsWith("`") && part.endsWith("`")) {
      return { text: part.slice(1, -1), code: true }
    }
    return { text: part }
  })
}

export const extensionPages: readonly Extension[] = [
  {
    slug: "browse",
    name: "Browse",
    body: "Let agents use your real browser.",
    title: "OpenCode | Browse, your real browser for coding agents",
    description:
      "Browse lets OpenCode and other MCP clients use your real browser. Agents read, click, type, take screenshots, record tabs and hand logins and 2FA back to you.",
    intro:
      "An MCP server with Chromium and Firefox extensions that let your agents use your real browser, with your tabs, your logins and your extensions. They open tabs in the background, grouped out of your way, and read pages, click, type, take screenshots and record tabs. When it's your turn, for a login, a 2FA prompt or a payment, they hand the tab back to you and continue once you click Continue.",
    features: [
      { title: "Your real browser", body: "Chrome, Firefox, Edge, Brave, Arc, Helium, Vivaldi, Opera and Chromium." },
      { title: "Out of your way", body: "Agent tabs open in the background, in collapsed groups." },
      { title: "Handoffs", body: "Do the login or 2FA step yourself, then click Continue." },
      { title: "Lend a tab", body: "Click the toolbar button to hand an agent a tab you have open." },
      { title: "Record and capture", body: "Screenshots, tab recordings and network traffic." },
      { title: "Any MCP client", body: "OpenCode, Claude Code, Cursor, Codex, Zed and many more." },
      { title: "All your logins", body: "Agents use the sites you're already signed into. No keys, no setup." },
      { title: "Allowed sites", body: "Keep an agent's tab on the sites you name." },
    ],
    install: {
      lead: "Install the [Chrome extension] or [Firefox add-on] first. The Chrome extension walks you through the rest. For Firefox, or to install the CLI directly, use any of these.",
      note: "For Firefox, run `browse firefox --webext` after installing the CLI, then enter the one-time code in the add-on.",
      commands: [
        { method: "curl", command: "curl -fsSL https://opencode.ai/browse/install | bash" },
        { method: "pwsh", command: "irm https://opencode.ai/browse/install.ps1 | iex" },
        { method: "npm", command: "npm install -g @opencode/browse && browse install" },
        { method: "bun", command: "bun add -g @opencode/browse && browse install" },
      ],
    },
    store: "https://chromewebstore.google.com/detail/mfnicocicmmlkpjnaffgihfjhdgjkdjg",
    firefoxStore: "https://addons.mozilla.org/en-US/firefox/addon/opencode-browse/",
    product: true,
    hero: true,
    source: "https://github.com/anomalyco/browse",
  },
  // {
  //   slug: "ssh",
  //   name: "SSH",
  //   body: "Work on a server's projects over SSH.",
  //   title: "OpenCode | SSH to work on a remote machine from the desktop",
  //   description:
  //     "The SSH extension connects the OpenCode desktop app to a Linux or macOS machine over SSH. It sets up the remote server for you and keeps your sessions there.",
  //   intro:
  //     "Connect the desktop app to another machine over SSH and open its projects. Enter a host or an SSH command, and OpenCode installs its server on the remote machine for you. If the connection drops, reconnect and pick up where you were: your remote session is preserved.",
  //   features: [
  //     { title: "Host or command", body: "Enter user@example.com or the ssh command you already use." },
  //     { title: "Set up for you", body: "The remote server installs itself on first connect." },
  //     { title: "Linux and macOS", body: "Remote machines on x64 or arm64." },
  //     { title: "Reconnect", body: "Your remote session is preserved while you are away." },
  //     { title: "Trust first", body: "You confirm a new host before it connects." },
  //     { title: "Stays in step", body: "Updates the remote server to match your desktop app." },
  //     { title: "Remote projects", body: "Open a project folder on the remote machine." },
  //     { title: "Sign in as usual", body: "SSH authentication prompts appear in the app." },
  //   ],
  //   install: { lead: "Built into the desktop app. Open the server menu and choose Add SSH server." },
  //   source: "https://github.com/anomalyco/opencode/tree/v2/packages/gui-extensions/src/ssh",
  // },
  // {
  //   slug: "wsl",
  //   name: "WSL",
  //   body: "Run OpenCode in WSL 2 from Windows.",
  //   title: "OpenCode | WSL to use a Linux distro from the Windows desktop",
  //   description:
  //     "The WSL extension adds a WSL server to the OpenCode desktop app on Windows, so sessions run in your Linux distro. It installs and updates OpenCode there.",
  //   intro:
  //     "On Windows, add a WSL server to the desktop app and your sessions run inside a Linux distribution. The app lists your installed distros, installs or updates OpenCode in the one you choose, and tells you what is missing, such as WSL 2 or a restart to finish installing WSL.",
  //   features: [
  //     { title: "Your distro", body: "Pick from the WSL distros you have installed." },
  //     { title: "Installs OpenCode", body: "Installs or updates OpenCode inside the distro." },
  //     { title: "Checks setup", body: "Reports missing tools such as bash and curl." },
  //     { title: "WSL 2", body: "Works with WSL 2 distros." },
  //     { title: "Guided install", body: "Says when Windows needs a restart to finish." },
  //     { title: "Windows only", body: "Shows only in the Windows desktop app." },
  //     { title: "Retry and update", body: "Restart or update the WSL server from the server menu." },
  //     { title: "More distros", body: "Install another distribution from the WSL catalog." },
  //   ],
  //   install: { lead: "Built into the desktop app on Windows. Open the server menu and choose Add WSL server." },
  //   source: "https://github.com/anomalyco/opencode/tree/v2/packages/gui-extensions/src/wsl",
  // },
]
