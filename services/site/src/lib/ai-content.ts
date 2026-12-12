import { docsUrl } from "~/lib/docs"
import { blocks, link, type MarkdownContext } from "~/lib/markdown"

/**
 * Copy and links for the /ai landing page (`src/routes/ai/index.tsx`) and its Markdown twin
 * (`/ai.md`). Keep this page self-contained so it is easy to replace or move later.
 *
 * `example.code` must stay byte-for-byte equal to the `#region text` slice in
 * `packages/ai/examples/basics/text.ts` (`test/ai-page-example.test.ts` enforces it).
 */
export const aiContent = {
  title: "@opencode/ai",
  metaTitle: "@opencode/ai | OpenCode",
  metaDescription:
    "Call text, image, video, speech, transcription, decision, and embedding models across 38 providers in TypeScript or Rust.",
  description:
    "@opencode/ai is the TypeScript library OpenCode uses to call text, image, video, speech, transcription, decision, and embedding models across 38 providers. It has Promise and Effect APIs and a Rust port.",
  installs: [
    { label: "Bun", command: "bun add @opencode/ai", method: "bun" },
    { label: "npm", command: "npm install @opencode/ai", method: "npm" },
    { label: "Rust", command: "cargo add opencode-ai", method: "cargo" },
  ],
  example: {
    file: "basics/text.ts",
    region: "text",
    sourceUrl: "https://github.com/anomalyco/opencode/blob/dev/packages/ai/examples/basics/text.ts",
    code: [
      `const model = openai().model("gpt-4.1-mini")`,
      ``,
      `const answer = await ai.text({ model, prompt: "Name the largest planet in one word." })`,
    ].join("\n"),
  },
  features: [
    {
      title: "38 providers across 7 modalities",
      body: "Every provider uses the same calls. OpenAI, Anthropic, and OpenCode models bundle their models.dev entries, which set the API, limits, and costs.",
    },
    {
      title: "Promise and Effect APIs",
      body: "Use plain Promises and AsyncIterable streams from @opencode/ai, or the same calls returning Effect and Stream from @opencode/ai/effect.",
    },
    {
      title: "Typed error reasons",
      body: "Every failure is an AIError with a tagged reason such as RateLimit, ContextOverflow, or Incomplete. error.isRetryable and error.retryAfterMs say when to retry.",
    },
    {
      title: "Pooled WebSockets",
      body: "Stream OpenAI Responses over one socket per session. Pools rotate sockets before OpenAI's 60-minute limit, close idle connections, and fall back to HTTP.",
    },
    {
      title: "Native options and custom APIs",
      body: "Unknown native keys go to the provider as written, so new parameters work before they are typed. Build custom providers with Provider.make and Api.make.",
    },
    {
      title: "Rust port (opencode-ai)",
      body: "opencode-ai is an async Rust crate with the same 38 providers and wire formats. It needs Rust 1.88 or later.",
    },
  ],
  links: [
    {
      label: "Documentation",
      description: "Guides, provider setup, media APIs, Effect usage, the Rust guide, and reference.",
      href: docsUrl("/build/ai/"),
      external: false,
    },
    {
      label: "GitHub",
      description: "Source, examples, and changelog for @opencode/ai.",
      href: "https://github.com/anomalyco/opencode/tree/dev/packages/ai",
      external: true,
    },
    {
      label: "npm",
      description: "@opencode/ai package releases for Bun and Node.js.",
      href: "https://www.npmjs.com/package/@opencode/ai",
      external: true,
    },
    {
      label: "crates.io",
      description: "opencode-ai crate releases for Rust 1.88+.",
      href: "https://crates.io/crates/opencode-ai",
      external: true,
    },
  ],
} as const

export function aiMarkdown(context: MarkdownContext) {
  return blocks(
    `# ${aiContent.title}`,
    aiContent.description,
    "## Install",
    aiContent.installs.map((item) => `- ${item.label}: \`${item.command}\``).join("\n"),
    "## Example",
    `\`\`\`ts\n${aiContent.example.code}\n\`\`\``,
    "## Features",
    aiContent.features.map((item) => `- **${item.title}:** ${item.body}`).join("\n"),
    "## Links",
    aiContent.links
      .map((item) => `- ${link(item.label, item.external ? item.href : context.route(item.href))}: ${item.description}`)
      .join("\n"),
  )
}