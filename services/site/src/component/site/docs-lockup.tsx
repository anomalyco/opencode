import "./docs-lockup.css"
import { For } from "solid-js"
import { useI18n } from "~/context/i18n"
import type { I18n } from "~/context/i18n-context"
import { docsProducts } from "~/lib/docs-content"
import { docsUrl, v1DocsUrl } from "~/lib/docs"
import { Chevron } from "./icons"

export const docsVersions = [
  { id: "latest", label: "V2", meta: "(latest)" },
  { id: "v1", label: "V1" },
] as const

export type DocsVersion = (typeof docsVersions)[number]["id"]

/** A docs section's name in the page's language: "Docs", "Build" and "Console" translate, the other product names don't. */
export function docsSectionName(i18n: I18n, section: string) {
  if (section === "Docs") return i18n.t("nav.docs")
  if (section === "Build") return i18n.t("docs.section.build")
  if (section === "Console") return i18n.t("docs.nav.console")
  return section
}

/**
 * The docs lockup word beside the OpenCode mark ("DOCS"): a plain link to the docs home with no
 * dropdown, matching the Data and Console headers. Rendered server-side in both the sidebar and
 * the phone top bar so docs pages never hydrate. `home` is the home in the page's language.
 */
export function DocsLockup(props: { inline?: "sidebar" | "topbar"; home?: string }) {
  const i18n = useI18n()
  const label = () => docsSectionName(i18n, "Docs")

  return (
    <div data-component="docs-lockup" data-host={props.inline}>
      <a data-slot="word" href={props.home ?? docsUrl()} aria-label={i18n.t("docs.lockup.home", { name: label() })}>
        {label()}
      </a>
    </div>
  )
}

/**
 * The flat docs section sub-links in the header (Overview, CLI, Build, Console, plus V1):
 * aligned with the article column on desktop, and a sticky horizontal strip under the top bar on
 * phones and tablets.
 */
export function DocsSectionLinks(props: {
  /** The current section's key (`docs`, `cli`, `build`, `console`), not its translated name. */
  current: string
  v1?: boolean
  v1Href?: string
  /** This page in the latest docs (else their home), for the versions menu. */
  latestHref?: string
  /** The sections' links in the page's language (the latest docs have prefixed languages). */
  hrefs?: Record<string, string>
}) {
  const i18n = useI18n()
  const sections = () => docsProducts.filter((product) => product.label !== "V1")
  const linkLabel = (label: string) =>
    label === "Docs" ? i18n.t("docs.section.overview") : docsSectionName(i18n, label)

  return (
    <nav data-component="docs-sections" aria-label={i18n.t("docs.navigation")}>
      <div data-slot="inner">
        <ul data-slot="links">
          <For each={sections()}>
            {(product) => (
              <li>
                <a
                  href={props.hrefs?.[product.label] ?? product.href}
                  aria-current={props.current === product.label.toLowerCase() ? "page" : undefined}
                >
                  {linkLabel(product.label)}
                </a>
              </li>
            )}
          </For>
        </ul>
        <span data-slot="divider" aria-hidden="true" />
        {/* The version being read, as one button (label and chevron) for a menu of the versions, each
            this page in that version, else its home (src/docs/client.ts opens it). */}
        <div data-slot="version">
          <button
            type="button"
            data-slot="version-trigger"
            aria-haspopup="menu"
            aria-expanded="false"
            aria-controls="docs-version-menu"
            aria-label={i18n.t("docs.version.switch", {
              version: props.v1 ? "V1" : i18n.t("docs.version.latestName"),
            })}
          >
            {props.v1 ? "V1" : i18n.t("docs.version.latestName")}
            <Chevron />
          </button>
          <div
            data-slot="version-menu"
            id="docs-version-menu"
            role="menu"
            aria-label={i18n.t("docs.version.label")}
            hidden
          >
            <a role="menuitem" href={props.latestHref ?? docsUrl()} aria-current={props.v1 ? undefined : "true"}>
              {i18n.t("docs.version.latestName")}
            </a>
            <a role="menuitem" href={props.v1Href ?? v1DocsUrl()} aria-current={props.v1 ? "true" : undefined}>
              V1
            </a>
          </div>
        </div>
      </div>
    </nav>
  )
}
