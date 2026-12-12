import "~/component/site/doc-list.css"
import "./index.css"
import { Meta, Title } from "@solidjs/meta"
import { For } from "solid-js"
import { LocaleLinks } from "~/component/locale-links"
import { ShareMeta } from "~/component/share-meta"
import { CopyCommandList } from "~/component/site/download-sections"
import { ExternalArrow } from "~/component/site/icons"
import { Site } from "~/component/site/site"
import { useMarkdown } from "~/component/site/use-markdown"
import { breadcrumbData, JsonLd } from "~/component/structured-data"
import { useI18n } from "~/context/i18n"
import { aiContent, aiMarkdown } from "~/lib/ai-content"
import { ogImage } from "~/lib/og"

type Token = { kind?: "flag" | "command" | "string" | "operator" | "output"; text: string }

const keywords = new Set(["const", "let", "var", "await", "async", "import", "from", "export", "return", "new", "for"])
const pattern = /\/\/[^\n]*|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\b\d+(?:_\d+)*(?:\.\d+)?\b|\b[A-Za-z_$][\w$]*(?=\s*\()|\b[A-Za-z_$][\w$]*\b/g

/** Tokenizes the synced example snippet into the site's --token-* slots (docs-variants.css). */
function highlightTs(source: string): Token[] {
  const tokens: Token[] = []
  let cursor = 0
  for (const match of source.matchAll(pattern)) {
    const start = match.index ?? 0
    if (start > cursor) tokens.push({ text: source.slice(cursor, start) })
    const value = match[0]
    const next = source[start + value.length]
    const kind: Token["kind"] = value.startsWith("//")
      ? "output"
      : value.startsWith('"') || value.startsWith("'")
        ? "string"
        : /^\d/.test(value)
          ? "operator"
          : keywords.has(value)
            ? "flag"
            : next === "("
              ? "command"
              : undefined
    tokens.push({ kind, text: value })
    cursor = start + value.length
  }
  if (cursor < source.length) tokens.push({ text: source.slice(cursor) })
  return tokens
}

export default function AiPage() {
  const i18n = useI18n()
  const markdown = useMarkdown("/ai", aiMarkdown)
  const shareImage = ogImage("/")
  const installItems = aiContent.installs.map((item) => ({
    id: item.method,
    method: item.label,
    command: item.command,
  }))
  const exampleTokens = highlightTs(aiContent.example.code)

  return (
    <Site page="ai" markdown={markdown}>
      <Title>{aiContent.metaTitle}</Title>
      <ShareMeta title={aiContent.metaTitle} description={aiContent.metaDescription} image={shareImage} englishOnly />
      <LocaleLinks path="/ai" englishOnly />
      <Meta name="description" content={aiContent.metaDescription} />
      <JsonLd
        data={breadcrumbData([
          { name: i18n.t("nav.home"), path: "/" },
          { name: aiContent.title, path: "/ai" },
        ])}
      />

      <header data-component="hero">
        <h1>{aiContent.title}</h1>
        <p>{aiContent.description}</p>
        <div data-slot="hero-actions">
          <a href={aiContent.links[0].href} data-component="site-button">
            Read docs
          </a>
          <For each={aiContent.links.slice(1)}>
            {(item) => (
              <a
                href={item.href}
                target="_blank"
                rel="noopener"
                data-component="site-button"
                data-variant="neutral"
              >
                {item.label}
                <ExternalArrow />
              </a>
            )}
          </For>
        </div>
      </header>

      <section data-component="block" data-slot="product-download" aria-labelledby="ai-install">
        <h2 id="ai-install" data-slot="label">
          Install
        </h2>
        <div data-slot="body">
          <CopyCommandList items={installItems} copies="ai" />
        </div>
      </section>

      <section data-component="block" aria-labelledby="ai-example">
        <h2 id="ai-example" data-slot="label">
          Example
        </h2>
        <div data-slot="body">
          <div data-component="ai-code">
            <div data-slot="code-bar">
              <span>{aiContent.example.file}</span>
              <a href={aiContent.example.sourceUrl} target="_blank" rel="noopener">
                Source
                <ExternalArrow />
              </a>
            </div>
            <pre tabIndex={0}>
              <code>
                <For each={exampleTokens}>
                  {(token) => (token.kind ? <span data-token={token.kind}>{token.text}</span> : token.text)}
                </For>
              </code>
            </pre>
          </div>
        </div>
      </section>

      <section data-component="block" aria-labelledby="ai-features">
        <h2 id="ai-features" data-slot="label">
          Features
        </h2>
        <div data-slot="body">
          <ul data-component="ai-features">
            <For each={aiContent.features}>
              {(feature) => (
                <li>
                  <h3>{feature.title}</h3>
                  <p>{feature.body}</p>
                </li>
              )}
            </For>
          </ul>
        </div>
      </section>

      <section data-component="block" aria-labelledby="ai-links">
        <h2 id="ai-links" data-slot="label">
          Links
        </h2>
        <div data-slot="body">
          <ul data-component="legal-list" data-style="rows" data-hover="grey">
            <For each={aiContent.links}>
              {(item) => (
                <li>
                  <a
                    href={item.href}
                    target={item.external ? "_blank" : undefined}
                    rel={item.external ? "noopener" : undefined}
                  >
                    <span data-slot="title">
                      {item.label}
                      {item.external ? <ExternalArrow /> : null}
                    </span>
                    <span data-slot="description">{item.description}</span>
                  </a>
                </li>
              )}
            </For>
          </ul>
        </div>
      </section>
    </Site>
  )
}