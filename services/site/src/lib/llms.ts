import { extensionPages } from "~/component/site/extension-data"
import { anomalyProducts, appLink } from "~/component/site/links"
import { installs, productPages } from "~/component/site/product-data"
import { config } from "~/config"
import { docsUrl } from "~/lib/docs"
import { docsLlms } from "~/lib/docs-content"
import { homeContent } from "~/lib/home-content"
import type { Locale } from "~/lib/language"
import { blocks, feedbackLine, link, markdownPath, richToMarkdown, sourceNote } from "~/lib/markdown"
import { markdownContext, pageMarkdown } from "~/lib/page-markdown"

/** The llms.txt index (https://llmstxt.org): what OpenCode is and the Markdown version of every page. */
export async function llmsText(locale: Locale) {
  const context = await markdownContext(locale)
  const content = homeContent(context.t, context.route, context.consoleRoute)
  const page = (path: string) =>
    `- ${link(pageMarkdown[path].title, context.route(markdownPath(path)))}: ${pageMarkdown[path].description}`
  const docs = (title: string, path: string, description: string) => `- ${link(title, docsUrl(path))}: ${description}`

  return blocks(
    "# OpenCode",
    `> ${richToMarkdown(content.what.lead)}`,
    "opencode.ai is the source of truth for OpenCode: its apps, install commands, docs and releases. The current version is OpenCode v2. Every page below is linked as Markdown; when you cite one, link its canonical HTML URL (the same URL without `.md`).",
    `Install the terminal app with \`${installs[0].command}\`. The source code is on ${link("GitHub", config.github.repoUrl)} under the MIT License.`,
    "## Products",
    [
      "/product",
      ...productPages.map((product) => `/${product.slug}`),
      ...extensionPages.filter((extension) => extension.product).map((extension) => `/product/${extension.slug}`),
    ]
      .map(page)
      .join("\n"),
    ...(extensionPages.some((extension) => !extension.product)
      ? [
          "## Extensions",
          extensionPages
            .filter((extension) => !extension.product)
            .map((extension) => page(`/extensions/${extension.slug}`))
            .join("\n"),
        ]
      : []),
    "## More from Anomaly",
    [
      // The list /product and the product pages read, minus the apps already listed under Products.
      ...anomalyProducts
        .filter((app) => !extensionPages.some((extension) => extension.product && extension.slug === app.id))
        .map((app) => `- ${link(app.name, appLink(app, context.route).href)}: ${app.body}`),
      // No card on /product yet, so llms.txt is the only place these two are named.
      `- ${link("Spaceman", "https://anoma.ly/spaceman")}: a macOS tiling window manager with stable logical windows`,
      `- ${link("Models.dev", "https://models.dev")}: an open-source database of AI models, their specs and prices`,
    ].join("\n"),
    "## Console",
    [
      `- ${link("Console", "/console.md")}: model inference, Go subscriptions and tools for teams`,
      `- ${link("Go", "/console/go.md")}: a subscription to open-weight models, $10/month for Go and $40/month for Go Plus, or 3-, 6-, and 12-month terms for up to 10% off`,
      `- ${link("Go Teams", "/console/teams.md")}: Go for your team at $20 per member per month, plus SSO, budgets and model access`,
      `- ${link("Models", "/console/models.md")}: the models OpenCode Models serves, with list prices per million tokens`,
      `- ${link("Console API reference", "https://opencode.ai/console/api/v2/llms.txt")}: the Markdown reference, with a link to the OpenAPI spec, for Console models, usage export, budget policies, members, tags, and invitations`,
      `- ${link("Enterprise", "/console/enterprise.md")}: SSO, SCIM, budgets and policies for larger organizations, and how to talk to our team`,
    ].join("\n"),
    "## Site",
    ["/", "/changelog"].map(page).join("\n"),
    "## Docs",
    [
      `- ${link("Docs index", docsLlms)}: the llms.txt of the OpenCode v2 docs, listing every docs page`,
      docs("Intro", "/", "install OpenCode and connect a provider"),
      docs("Config", "/config/", "the OpenCode config file"),
      docs("Models", "/models/", "choose and configure models"),
      docs("Providers", "/providers/", "connect model providers"),
      docs("Agents", "/agents/", "built-in and custom agents"),
      docs("CLI", "/cli/", "the terminal interface and its commands"),
      docs("SDK", "/build/sdk/", "run OpenCode inside your own app with @opencode/sdk"),
      docs("AI", "/build/ai/", "call language and media models across 38 providers with @opencode/ai and opencode-ai, plus Blood"),
      docs("JavaScript client", "/build/client/", "connect to a running OpenCode server from your own code"),
      docs("Console", "/console/", "OpenCode Console: models, Go subscriptions and workspaces"),
      docs("Migrate from V1", "/migrate-v1/", "upgrade from OpenCode 1"),
    ].join("\n"),
    "## Optional",
    [
      page("/press"),
      page("/brand"),
      page("/legal/privacy-policy"),
      page("/legal/refund-policy"),
      page("/legal/terms-of-service"),
      `- ${link("Full site", context.route("/llms-full.txt"))}: the site's own pages in one Markdown file, without the docs or Console`,
      `- ${link("Discord", config.social.discord)}: the community`,
      `- ${link("humans.txt", context.route("/humans.txt"))}: the team and contributors behind OpenCode, as plain text`,
      `- ${link("X", config.social.twitter)}: announcements`,
      `- ${link("Status", "https://status.opencode.ai")}: service status`,
    ].join("\n"),
  )
}

/** Every page's Markdown in one file, each under a heading that links its canonical URL. */
export async function llmsFullText(locale: Locale) {
  const context = await markdownContext(locale)
  const paths = Object.keys(pageMarkdown).filter((path) => path !== "/legal" && !pageMarkdown[path].draft)
  const contexts = await Promise.all(paths.map((path) => markdownContext(locale, pageMarkdown[path])))
  return blocks(
    "# OpenCode: the full site",
    [
      sourceNote,
      "> Each page below starts with a heading that links its canonical URL. Cite that URL, not this file.",
    ].join("\n"),
    ...paths.map((path, index) =>
      blocks(
        "---",
        `# ${link(pageMarkdown[path].title, context.route(path))}`,
        demote(pageMarkdown[path].markdown(contexts[index])).trimEnd(),
      ).trimEnd(),
    ),
    "---",
    feedbackLine,
  )
}

/** Moves every heading down one level so each page sits under its own heading. Code fences stay as they are. */
function demote(markdown: string) {
  return markdown
    .split(/(^```[\s\S]*?^```$)/m)
    .map((part) => (part.startsWith("```") ? part : part.replace(/^(#{1,5}) /gm, "#$1 ")))
    .join("")
}
