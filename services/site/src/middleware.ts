import { createMiddleware } from "@solidjs/start/middleware"
// Every language, before any route (pages, API and Markdown) translates.
import "~/i18n/server"
import { sanitizeServerActionRequest } from "~/lib/server-action"
import {
  LOCALE_HEADER,
  cookie,
  fromPathname,
  localeFromCookieHeader,
  localeFromRequest,
  localized,
  route,
  strip,
} from "~/lib/language"
import { absoluteUrl, markdownHeaders } from "~/lib/markdown"
import { changelogEntryJson } from "~/lib/changelog-releases"
import { findPageMarkdown, renderPageMarkdown } from "~/lib/page-markdown"
import { htmlCache } from "~/lib/html-cache"
import { headLinks } from "~/lib/head-links"
import securityTxt from "~/lib/legal/security.txt?raw"
import humansTxt from "~/lib/humans.txt?raw"
import linkScript from "../../../link?raw"
import linkPs1Script from "../../../link.ps1?raw"
import { robotsTxt } from "~/lib/robots-txt"
import { mediaUrl } from "~/lib/media"
import { legacyRedirect } from "~/lib/legacy"
import { metaResponse } from "~/lib/meta"
import { setSecurityHeaders } from "~/lib/security-headers"
import { noindexDev } from "~/lib/noindex"
import { docsMiddleware } from "~/docs/middleware"
import { staticPages } from "~/static/render"

// dev.opencode.ai's noindex header on every response (lib/noindex.ts), then the docs (everything
// under /docs and /v1/docs, and the V1 docs' old host, docs/middleware.ts), then the page middleware, then the HTML cache headers and edge
// cache (lib/html-cache.ts), which see the request without its locale, then the page's head links
// (lib/head-links.ts), inside the cache so cached pages carry them too, then the pages rendered
// without hydration (static/render.tsx), which answer before the app does.
export default [
  noindexDev,
  ...docsMiddleware,
  ...createMiddleware({
    async onRequest(event) {
      // The OAuth client document and the Apple app association, before anything else (lib/meta.ts).
      const meta = metaResponse(event.request)
      if (meta) return meta
      // Every other response, pages and redirects included (lib/security-headers.ts).
      setSecurityHeaders(event.response.headers)

      event.request = sanitizeServerActionRequest(event.request)

      const url = new URL(event.request.url)
      // The V2 install script (`curl -fsSL https://opencode.ai/v2/install | bash`), always the latest.
      if (url.pathname === "/v2/install") return installScript()
      // The OpenCode Link installers (`/link/install` and `/link/install.ps1`), pinned to this deploy.
      if (url.pathname === "/link/install") return linkInstallScript(event.request.method, linkScript)
      if (url.pathname === "/link/install.ps1") return linkInstallScript(event.request.method, linkPs1Script)
      // The brand zip lived at the site root; it is in the files bucket now (src/lib/media.ts).
      if (url.pathname === "/opencode-brand-assets.zip")
        return new Response(null, { status: 301, headers: { Location: mediaUrl(url.pathname) } })
      const requested = url.pathname
      const locale = fromPathname(url.pathname)
      if (locale) {
        url.pathname = strip(url.pathname)
        const request = new Request(url, event.request)
        request.headers.set(LOCALE_HEADER, locale)
        event.request = request
        // Only when it changes: a response that sets a cookie can't be shared by caches.
        if (localeFromCookieHeader(request.headers.get("cookie")) !== locale)
          event.response.headers.append("set-cookie", cookie(locale))
      }

      // Old URLs kept alive for outside links and older apps (lib/legacy.ts), all to be removed.
      const legacy = legacyRedirect({
        path: url.pathname,
        search: url.search,
        method: event.request.method,
        locale,
      })
      if (legacy) return legacy

      // The download page's content moved to /product and the product pages, and /products became
      // /product. The legacy redirects (/go, /zen, /enterprise, /black, /auth, …) are zone rules.
      const moved = movedPath(url.pathname)
      if (moved) {
        return new Response(null, {
          status: 301,
          headers: { Location: `${locale ? route(locale, moved) : moved}${url.search}` },
        })
      }

      if (event.request.method !== "GET" && event.request.method !== "HEAD") return
      const path = url.pathname.length > 1 ? url.pathname.replace(/\/$/, "") : url.pathname
      // One address per page: English pages have no /en prefix, addresses that never take a locale
      // (the V1 docs, the Console, the English-only changelog and font; lib/language.ts `localized`)
      // have no locale prefix, and pages have no trailing slash, so those addresses redirect rather
      // than serve a duplicate. /data picks its own locale and keeps /en; the docs have their own
      // slash rules. The latest docs' prefixes are served by the docs middleware above.
      const english = locale === "en" && !/^\/data(\/|$)/.test(path)
      const englishOnly = locale !== null && !localized(path)
      const slash = requested.length > 1 && requested.endsWith("/") && !/^\/docs(\/|$)/.test(path)
      if (english || englishOnly || (slash && findPageMarkdown(path))) {
        // Pages lose a trailing slash; other apps' addresses (the docs) keep theirs.
        const target = findPageMarkdown(path) ? path : url.pathname
        return new Response(null, {
          status: 301,
          headers: { Location: `${route(locale ?? "en", target)}${url.search}` },
        })
      }
      // One release as JSON, at a stable URL per version (for the apps' "What's new").
      const release = path.match(/^\/changelog\/(v\d[\w.+-]*)\.json$/)?.[1]
      if (release) return changelogEntryJson(release)
      // RFC 9116. Served here because the file router skips dot-folders such as /.well-known.
      if (path === "/.well-known/security.txt")
        return new Response(event.request.method === "HEAD" ? null : securityTxt, {
          headers: textHeaders,
        })
      // Generated by src/lib/robots-txt.ts. Served here, not from public/, so it gets a charset: its
      // comments use block characters.
      if (path === "/robots.txt")
        return new Response(event.request.method === "HEAD" ? null : await robotsTxt(), {
          headers: textHeaders,
        })
      // The people behind OpenCode (https://humanstxt.org). Served here because public/ files get no
      // charset, and without one browsers garble its block characters.
      if (path === "/humans.txt")
        return new Response(event.request.method === "HEAD" ? null : humansTxt, {
          headers: textHeaders,
        })
      // Pages with a Markdown version serve it at their `.md` URL, and at their own URL to clients
      // that prefer text/markdown over text/html.
      const file = path.endsWith(".md") ? (path === "/index.md" ? "/" : path.slice(0, -3)) : undefined
      const page = file ?? path
      const found = findPageMarkdown(page)
      if (!found) return
      // Without a locale in the path, the language comes from the cookie or Accept-Language.
      const vary = [...(file ? [] : ["Accept"]), ...(locale ? [] : ["Accept-Language", "Cookie"])].join(", ")
      if (!file) event.response.headers.append("Vary", vary)
      if (!file && !prefersMarkdown(event.request.headers.get("accept"))) return

      const language = localeFromRequest(event.request)
      const body = await renderPageMarkdown(page, language, url.searchParams)
      if (body === undefined) return
      return new Response(event.request.method === "HEAD" ? null : body, {
        headers: {
          ...markdownHeaders,
          ...(vary ? { Vary: vary } : {}),
          Link: `<${absoluteUrl(route(found.englishOnly ? "en" : language, page))}>; rel="canonical"`,
          ...(found.draft ? { "X-Robots-Tag": "noindex" } : {}),
        },
      })
    },
  }),
  htmlCache,
  headLinks,
  staticPages,
]

// The text files above change with releases and carry dates, so they are cached for an hour.
const textHeaders = {
  "Content-Type": "text/plain; charset=utf-8",
  "Cache-Control": "public, max-age=3600, stale-while-revalidate=86400",
}

async function installScript() {
  const response = await fetch("https://raw.githubusercontent.com/anomalyco/opencode/dev/install")
  const headers = new Headers(response.headers)
  headers.set("Cache-Control", "no-store")
  return new Response(response.body, { status: response.status, statusText: response.statusText, headers })
}

function linkInstallScript(method: string, body: string) {
  if (method !== "GET" && method !== "HEAD") {
    return new Response(null, { status: 405, headers: { Allow: "GET, HEAD" } })
  }
  return new Response(method === "HEAD" ? null : body, {
    status: 200,
    headers: {
      "Content-Type": "text/plain; charset=utf-8",
      "X-Content-Type-Options": "nosniff",
      "Content-Security-Policy": "default-src 'none'",
      "Cache-Control": "no-store",
    },
  })
}

/** Where an old URL (without its locale) lives now, or undefined when it has not moved. */
function movedPath(pathname: string) {
  // The download page is gone; its desktop files stay at /download/<channel>/<platform>.
  if (pathname === "/download" || pathname === "/download/") return "/product"
  if (pathname === "/download.md") return "/product.md"
  // The Browse page lives under /product; its installers stay at /browse/install and /browse/install.ps1.
  if (pathname === "/browse" || pathname === "/browse/") return "/product/browse"
  if (pathname === "/browse.md") return "/product/browse.md"
  if (/^\/products(?=$|[/.])/.test(pathname)) return `/product${pathname.slice("/products".length)}`
}

/** True when the Accept header ranks text/markdown above text/html. Ties go to HTML. */
function prefersMarkdown(accept: string | null) {
  if (!accept) return false
  const ranges = accept.split(",").map((part) => {
    const [type, ...params] = part.trim().toLowerCase().split(";")
    const q = params.map((param) => param.trim()).find((param) => param.startsWith("q="))
    return { type: type.trim(), q: q ? Number(q.slice(2)) : 1 }
  })
  // The most specific matching range sets a type's quality.
  const quality = (type: string) =>
    ranges.find((range) => range.type === type)?.q ??
    ranges.find((range) => range.type === `${type.split("/")[0]}/*`)?.q ??
    ranges.find((range) => range.type === "*/*")?.q ??
    0
  return quality("text/markdown") > quality("text/html")
}
