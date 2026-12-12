import "~/component/site/doc-list.css"
import "./index.css"
import { Meta, Title } from "@solidjs/meta"
import { For } from "solid-js"
import { LocaleLinks } from "~/component/locale-links"
import { ShareMeta } from "~/component/share-meta"
import { ExternalArrow } from "~/component/site/icons"
import { Site } from "~/component/site/site"
import { useMarkdown } from "~/component/site/use-markdown"
import { breadcrumbData, JsonLd } from "~/component/structured-data"
import { useI18n } from "~/context/i18n"
import { aiContent, aiMarkdown } from "~/lib/ai-content"
import { ogImage } from "~/lib/og"

export default function AiPage() {
  const i18n = useI18n()
  const markdown = useMarkdown("/ai", aiMarkdown)
  const shareImage = ogImage("/")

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

      <section data-component="block" aria-labelledby="ai-install">
        <h2 id="ai-install" data-slot="label">
          Install
        </h2>
        <div data-slot="body">
          <ul data-component="ai-installs">
            <For each={aiContent.installs}>
              {(item) => (
                <li>
                  <button
                    type="button"
                    data-slot="install"
                    data-funnel-copy="install"
                    data-funnel-method={item.method}
                    aria-label={`Copy ${item.label} install command: ${item.command}`}
                  >
                    <span data-slot="pkg">{item.label}</span>
                    <code data-slot="command">{item.command}</code>
                    <span data-slot="status">{i18n.t("site.action.copy")}</span>
                  </button>
                </li>
              )}
            </For>
          </ul>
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
              <code>{aiContent.example.code}</code>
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