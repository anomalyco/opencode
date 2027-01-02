import { readdirSync } from "node:fs"
import { readFile } from "node:fs/promises"
import path from "node:path"
import { transformAsync } from "@babel/core"
import { compile } from "@mdx-js/mdx"
import solid from "babel-preset-solid"
import remarkDirective from "remark-directive"
import remarkGfm from "remark-gfm"
import remarkSmartypants from "remark-smartypants"
import { VFile } from "vfile"
import type { Plugin } from "vite"
import { parse } from "yaml"
import { docsSets, latestDocs, v1Docs, type DocsSet } from "./config"
import { aiPages, loadExamples, stripExampleMeta, syncExamples, type Examples } from "./lib/ai-examples"
import { frontmatterSchema } from "./frontmatter"
import { headingDepths, sameHeadingStructure } from "./lib/heading-structure"
import { apiReferenceSlug, docsLocaleBase, docsSlug, docsTranslation } from "./lib/navigation"
import { docsSource } from "./lib/sources"
import recmaSolid from "./recma-solid"
import rehypeHeadings, { type DocsHeading } from "./rehype-headings"
import rehypeShiki from "./rehype-shiki"
import rehypeTableScroll from "./rehype-table-scroll"
import remarkDocsLinks, { docsLink, type DocsLinks } from "./remark-links"
import remarkSlots from "./remark-slots"
import remarkStarlight, { remarkStarlightLinks } from "./remark-starlight"

const repository = path.join(import.meta.dirname, "../../../..")
const pages = "virtual:docs-pages"
// The V1 docs' MDX imports their old app's config (config.mjs) for a few URLs, as production had them.
const v1Config = "\0docs-v1-config"
const v1ConfigValues = {
  url: "https://opencode.ai",
  console: "https://opencode.ai/auth",
  email: "help@anoma.ly",
  github: "https://github.com/anomalyco/opencode",
  discord: "https://opencode.ai/discord",
}

/**
 * The docs in the site's Vite build: compiles each set's MDX into server-only Solid modules (for
 * script/build.ts and the development server) and provides `virtual:docs-pages`, the page slugs of
 * each set. The docs' stylesheet and script are built by script/build.ts, under /docs/_build.
 */
export function docs(): Plugin {
  return {
    name: "opencode-docs",
    enforce: "pre",
    resolveId(id, importer) {
      if (id === pages) return `\0${pages}`
      if (id.endsWith("/config.mjs") && importer && setOf(path.normalize(importer))?.id === "v1") return v1Config
    },
    load(id) {
      if (id === v1Config) return `export default ${JSON.stringify(v1ConfigValues)}`
      if (id !== `\0${pages}`) return
      const slugs = docsSets.map((set) => [set.id, slugsOf(set)])
      return `export const docsSlugs = ${JSON.stringify(Object.fromEntries(slugs))}`
    },
    async transform(source, id) {
      if (!id.endsWith(".mdx")) return
      const file = path.normalize(id)
      const code = await compileMdx(source, file, setOf(file) ?? latestDocs)
      const result = await transformAsync(code, {
        filename: id,
        presets: [
          [solid, { generate: this.environment.config.consumer === "server" ? "ssr" : "dom", hydratable: false }],
        ],
        parserOpts: { plugins: ["jsx"] },
        configFile: false,
        babelrc: false,
      })
      return { code: result?.code ?? "", map: result?.map, moduleType: "js" }
    },
  }
}

/** The docs set a file's MDX belongs to. */
function setOf(file: string) {
  return docsSets.find((set) => file.startsWith(path.join(repository, set.content) + path.sep))
}

let aiExamplesCache: Promise<Examples> | undefined
const aiExamples = () => (aiExamplesCache ??= loadExamples())

const pageSlugsCache = new Map<string, ReadonlySet<string>>()
/** A set's page slugs as a set, for deciding whether a root-relative link points at a docs page. */
function pageSlugs(set: DocsSet) {
  const known = pageSlugsCache.get(set.id)
  if (known) return known
  const slugs: ReadonlySet<string> = new Set(slugsOf(set))
  pageSlugsCache.set(set.id, slugs)
  return slugs
}

/**
 * A set's page slugs: its MDX files, and the latest docs' API reference (render.tsx). The latest
 * docs' translated pages are not slugs of their own: they share the English page's slug, at
 * `/<locale>/docs/<slug>/` (content.ts).
 */
function slugsOf(set: DocsSet) {
  return [
    ...readdirSync(path.join(repository, set.content), { recursive: true, encoding: "utf8" })
      .filter((file) => file.endsWith(".mdx"))
      .map((file) => file.replaceAll("\\", "/"))
      .filter((file) => set.id !== "latest" || !docsTranslation(file))
      .map((file) => docsSlug(file)),
    ...(set.id === "latest" ? [apiReferenceSlug] : []),
  ].toSorted()
}

// MDX as Astro's MDX integration compiled it (GitHub-flavoured Markdown, smart punctuation, Shiki,
// heading ids), with the docs' own plugins, which wrap code in the site's CodeFrame and headings in
// HeadingLink. The module also exports the page's frontmatter, its headings and its Markdown twin (`# Title` and the source, as the docs have always served it).
// The V1 docs are Starlight's MDX (remark-starlight.ts), and their twins leave out its imports. A
// translated page links within its own language and keeps the English page's heading ids, so
// #anchors mean the same section everywhere.
async function compileMdx(source: string, id: string, set: DocsSet) {
  const match = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/.exec(source)
  const parsed = frontmatterSchema.safeParse(match ? parse(match[1]) : {})
  if (!parsed.success) throw new Error(`${id}: invalid frontmatter\n${parsed.error.message}`)
  const rawBody = match ? source.slice(match[0].length) : source
  const body = id.startsWith(aiPages + path.sep) ? syncExamples(rawBody, id, await aiExamples()) : rawBody
  const translation = set.id === "latest" ? translationOf(id) : undefined
  const base = translation ? docsLocaleBase(translation.locale, set) : set.base
  const english = translation ? await headingsOf(translation.slug) : undefined
  const pages = pageSlugs(set)
  // A translation that added, removed or reordered headings would reuse the English ids on the
  // wrong sections: it is stale, and the page shows English until it matches again.
  const stale = english ? !sameHeadingStructure(english.depths, headingDepths(source)) : false
  if (stale)
    console.warn(
      `docs: ${translation?.locale}/${translation?.slug}: the headings differ from the English page; serving it until the translation matches`,
    )
  // Blank lines in place of the frontmatter keep compile errors' line numbers right.
  const file = new VFile({ path: id, value: (match ? "\n".repeat(match[0].split("\n").length - 1) : "") + body })
  const compiled = await compile(file, {
    jsx: true,
    format: "mdx",
    elementAttributeNameCase: "html",
    stylePropertyNameCase: "css",
    remarkPlugins:
      set.id === "v1"
        ? v1Plugins(id)
        : [
            remarkGfm,
            remarkSmartypants,
            [remarkDocsLinks, { base, setBase: set.base, pages, files: set.files }],
            remarkSlots,
          ],
    rehypePlugins: [rehypeShiki, rehypeTableScroll, [rehypeHeadings, { ids: english?.ids }]],
    recmaPlugins: [recmaSolid],
  })
  const markdown = set.id === "v1" ? v1Markdown(body) : (id.startsWith(aiPages + path.sep) ? stripExampleMeta(body) : body).trim()
  return [
    String(compiled.value).replaceAll("import.meta.env.BASE_URL", JSON.stringify(set.base)),
    `export const frontmatter = ${JSON.stringify(parsed.data)}`,
    `export const headings = ${JSON.stringify(compiled.data.headings ?? [])}`,
    `export const stale = ${stale}`,
    `export const markdown = ${JSON.stringify(
      `# ${parsed.data.title}\n\n${
        translation ? localizeMarkdownLinks(markdown, { base, setBase: set.base, pages, files: set.files }) : markdown
      }`,
    )}`,
  ].join("\n")
}

/** A translated page's language and slug, from its file under the latest docs' content folder. */
function translationOf(id: string) {
  const folder = path.join(repository, latestDocs.content) + path.sep
  if (!id.startsWith(folder)) return
  return docsTranslation(path.relative(folder, id).replaceAll("\\", "/"))
}

// English heading ids and structure, by slug: a translated page reuses the ids in order
// (rehype-headings.ts) and must have kept the structure. Parsing the headings needs the English
// page's MDX, not a second Shiki pass, so it compiles with the same Markdown plugins and only the
// heading plugin.
type EnglishHeadings = { ids: string[]; depths: number[] }
const englishHeadings = new Map<string, Promise<EnglishHeadings>>()
function headingsOf(slug: string) {
  const known = englishHeadings.get(slug)
  if (known) return known
  const promise = readHeadings(slug)
  englishHeadings.set(slug, promise)
  return promise
}

export async function readHeadings(
  slug: string,
  folder = path.join(repository, latestDocs.content),
): Promise<EnglishHeadings> {
  const id = docsSource(folder, slug)
  if (!id) throw new Error(`docs: no English page for ${slug} in ${folder}`)
  const source = await readFile(id, "utf8")
  const match = /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/.exec(source)
  const file = new VFile({ path: id, value: match ? source.slice(match[0].length) : source })
  await compile(file, {
    jsx: true,
    format: "mdx",
    remarkPlugins: [remarkGfm, remarkSmartypants],
    rehypePlugins: [rehypeHeadings],
  })
  return {
    ids: ((file.data.headings ?? []) as DocsHeading[]).map((heading) => heading.slug),
    depths: headingDepths(source),
  }
}

/**
 * A translated page's Markdown twin links as its page does: docs pages in its language, docs files
 * under the English set base, other paths unchanged (remark-links.ts), outside fenced code.
 */
function localizeMarkdownLinks(markdown: string, links: DocsLinks) {
  let fenced = false
  return markdown
    .split("\n")
    .map((line) => {
      if (/^\s*(```|~~~)/.test(line)) {
        fenced = !fenced
        return line
      }
      if (fenced) return line
      return line.replace(/\]\((\/(?!\/)[^)\s]*)\)/g, (raw, url: string) => {
        const localized = docsLink(url, links)
        return localized === undefined ? raw : `](${localized})`
      })
    })
    .join("\n")
}

function v1Plugins(id: string) {
  const slug = docsSlug(path.relative(path.join(repository, v1Docs.content), id).replaceAll("\\", "/"))
  return [
    remarkGfm,
    remarkSmartypants,
    remarkDirective,
    remarkStarlight,
    [remarkStarlightLinks, { slug }],
  ] satisfies NonNullable<Parameters<typeof compile>[1]>["remarkPlugins"]
}

/** A V1 page's Markdown without its MDX imports and exports. */
function v1Markdown(body: string) {
  let fenced = false
  const lines = body.split("\n").filter((line) => {
    if (/^\s*(```|~~~)/.test(line)) fenced = !fenced
    return fenced || !/^(import|export) /.test(line)
  })
  return lines.join("\n").trim()
}
