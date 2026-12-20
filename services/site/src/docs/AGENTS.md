# Documentation feature guide

## Structure

- This folder is the docs on the site: content, components, styles, build and serving. Keep docs code here; the site's shared files only plug it in (`vite.config.ts`, `src/middleware.ts`, `script/build.ts`, `cloudflare.config.ts`).
- The docs are two sets (`config.ts` `docsSets`), each with its own mount path, MDX folder, files and search index, and one renderer, stylesheet and script: the V2 docs at `/docs` (`content/`), and the V1 docs at `/v1/docs`, in their old Starlight app's MDX (`v1/content`, in 18 languages). `remark-starlight.ts` turns Starlight's syntax into these components, `lib/v1-navigation.ts` is the V1 sidebar and languages, and V1 pages are noindex with a notice that links the latest docs.
- Content lives in `content/` as MDX. A file's path is its URL: `content/cli/keybinds.mdx` is `/docs/cli/keybinds/`. Other repositories read some of these files by path, so don't move them without checking.
- `lib/navigation.ts` is the source of truth for header sections and sidebar ordering.
- `frontmatter.ts` is the frontmatter schema; a page that doesn't match it fails the build.
- `config.ts` holds each set's mount path (`/docs/`) and the names of its own files beside the pages (`files`: `_build`, `assets`, `pagefind`, `llms.txt`, …), which no page may use. Build URLs from it (`docsHref`), never from the site's base. MDX reads it as `import.meta.env.BASE_URL`.
- Keep internal Markdown links docs-root-relative, for example `/config`; `remark-links.ts` adds `/docs`.
- Components used in MDX are registered in `document.tsx`. Named slots work as in Astro: `<div slot="go">` inside a component becomes that slot's content (`remark-slots.ts`, `components/Slot.tsx`).

## Languages

- The latest docs use the site's languages (`lib/language.ts`): English at `/docs/<slug>/`, every other language at `/<locale>/docs/<slug>/`. The V1 docs keep their own folders and URLs (`/v1/docs/ja/...`).
- A translation is `content/<locale>/<same path>.mdx`. A language without one renders the English page in its chrome, with a "not translated yet" notice; those pages canonicalise to English and stay out of that language's hreflang and sitemap entries (`route.ts`, `render.tsx`, `lib/sitemap.ts`). A translation with no English page is skipped with a warning, never a failed build (`content.ts`).
- A translated page reuses the English page's heading ids in order (`rehype-headings.ts`, `vite.ts`), so `#anchors` work in every language. Keep the English heading structure (order, depth and count) when translating. A translation whose heading depths no longer match is stale: the build warns, the page shows the English fallback with the notice, and it is left out of hreflang and the sitemap until it matches (`lib/heading-structure.ts`).
- Links in content stay docs-root-relative (`/config`): `remark-links.ts` prefixes the page's language, and the Markdown twins do too. Sidebar, pagination, the section links, the language picker and the footer follow the page's language.
- Every language is prerendered (`script/build.ts`), with its own Pagefind index beside its pages. `docs.translation.missing` in `src/i18n/<locale>.ts` is the fallback notice.
- Check translations from `services/site` with `bun src/docs/script/check-translations.ts [locale ...] [--stamp]`; stamps live in `src/docs/i18n/stamps/<locale>.json`. The translator subagent (`.opencode/agent/translator.md`) has the page rules and review checklist; `src/docs/i18n/glossary.md` has the shared rules and an index of each language's glossaries in `src/docs/i18n/glossary/<locale>.md`.

## Rendering

- The docs use the site's shell and David's docs components (the site's `DESIGN.md`, `component/site/docs-variants.css`), and every deploy builds the same docs.
- Pages are plain HTML in the site's docs layout (`layouts/DocsLayout.tsx`: the root attributes production renders, the logo and section lockup, the section nav, the article, search and Contents, and the site's footer). They render the site's own components on the server (`component/site/`: `DocsLockup`, `CodeFrame`, `FileTree`, `HeadingLink`, `OnThisPage`, `ContentsMenu`, the phone menu, the footer's parts) with the English strings, and never hydrate. Use those components instead of copying their markup; a component the docs need to drive from `client.ts` renders its state as attributes (`hidden`, `aria-expanded`, `data-state`, `data-code`).
- A page links its stylesheet, `styles/docs.css` (the site's stylesheets, `docs-variants.css` and the docs' own base rules, built with the site's production CSS plugins), and the one browser script, `client.ts`. They never load the site's built files, and the site's pages never load the docs'.
- Everything a page loads lives under `/docs` (the stylesheet, script and fonts are built to `/docs/_build`, images are in `public/docs/assets`), so the docs never depend on the site's files and never collide with them (the site's own build files are at `/_build`). The build fails otherwise.
- Interactive pieces (the theme switch, copy buttons, heading links, tabs, the lockup's menus, the phone menus, the Contents rail, search, the status bars) are delegated listeners in `client.ts`, keyed on the attributes the components render. What the site's pages do too comes from the site's framework-free modules, so it behaves as on the site's pages: the theme switch (`component/site/theme-switch.ts`), copy feedback and heading links (`copy-feedback.ts`), the Contents rail and its phone bar (`contents-spy.ts`), the section nav's scrolling (`site-frame.ts`) and the search shortcut (`search-key.ts`). Put shell behaviour both need there, not in `client.ts`. The lockup's and section menus are the docs' own. Don't add Solid state or effects to docs components; they only run on the server. `script/build.ts` fails when `client.ts` is over 8 kB gzipped or `docs.css` over 30 kB. The logo and product menus (`@opencode/nav-menus`) load on first use (`component/site/nav-intent.ts`).
- `client.ts` also reports the page to the Console's funnel, as the site's pages do (the site's `AGENTS.md`, "Funnel"). Its config (`lib/funnel-config.ts`) is built in, since a chunk would bring Vite's preload helper into every page. Code blocks are `data-funnel-copy` regions and tabs carry `data-funnel`; search reports counts, never the query.
- The theme is the site's (`opencode-theme`, the site's pre-paint script), inline in `layouts/DocsLayout.tsx` so pages never flash. Navigation is ordinary page loads, made instant by Speculation Rules and cross-document view transitions.
- `vite.ts` compiles MDX the way Astro's MDX integration did (GitHub-flavoured Markdown, smart punctuation, Shiki with the github-light and github-dark themes, GitHub-style heading ids). `rehype-shiki.ts` puts each fenced block in the site's `CodeFrame` (a terminal for shell, `FileTree` for a `├──` tree, the file's icon for a `title="file"`), and `rehype-headings.ts` wraps h2 and h3 in `HeadingLink`.

## Build and serving

- `script/build.ts` runs after the site's `vite build` (from `script/build.ts` at the site root): it builds the docs' stylesheet and script, prerenders every page, every content page's Markdown twin (`/docs/config.md`; the intro's is `/docs/index.md`), `llms.txt` and the sitemap into `.output/public`, builds the Pagefind index, and checks every link, that nothing loads from outside `/docs` and that no page takes a reserved file name. `llms.txt` and the sitemap list opencode.ai's URLs on dev.opencode.ai too, so dev never advertises its own.
- Pull requests that touch the site run the same build on its own (`.github/workflows/check-docs.yml`): `bun run generate`, then `bun src/docs/script/build.ts --out <dir>`.
- The Worker never renders docs. `middleware.ts` serves the prerendered files: docs URLs reach it first (`runWorkerFirst` in `cloudflare.config.ts`), so a page's URL answers `Accept: text/markdown` with its twin. `vite dev` has no prerendered files, so the development server renders on request.
- `/docs` still receives the V1 docs' old links, which had more pages and other languages (`/docs/ja/...`). `middleware.ts` redirects any `/docs` path that isn't a page here (`virtual:docs-pages`, the same list the build prerenders) to the same path on the V1 docs with a 302, so adding a page here takes its URL over. `route.ts` also answers the V1 app's other addresses (its language aliases, share links and schemas) and, ahead of docs.opencode.ai moving to this Worker, sends that host's paths to the same path under `/docs`. The old `/v2` URLs redirect to `/docs` permanently (`src/lib/legacy.ts`).

## Writing Style

- Keep prose sections brief and focused on one idea. Prefer one to three sentences over large paragraphs.
- Interleave explanations with concrete code, configuration, command, or output examples so pages do not become walls of text.
- Put the relevant example immediately after the text that introduces it, following `content/build/plugins/cli.mdx` as the reference pattern.
- Every subsection that explains syntax, fields, or an API concept must include its own minimal example. A larger example earlier on the page does not count.
- Split long explanations with meaningful headings and examples rather than accumulating caveats in one paragraph.
- Lead with the common task and working example; place edge cases and supporting details afterward.
- Do not stack several prose paragraphs without a visual break. After introducing a concept, use an example, list, table, or task-oriented subheading before covering the next concern.
- Use bullets or tables for independent rules, options, and constraints. Do not hide reference material in narrative paragraphs.
- Organize workflow documentation in the order readers perform it, with a working example at each major step.

## Validation

- Run `bun typecheck` and `bun run build` from `services/site` after changes. The build fails on invalid frontmatter, MDX errors and broken links.
- The `content/build/ai` pages sync their TypeScript and Rust code blocks from exact `#region` slices in `packages/ai/examples` and `packages/ai-rs/crates/opencode-ai/examples`. Run `bun run sync:ai-examples` from `services/site` after updating an example.
- Check desktop and mobile layouts, light and dark, when changing navigation or shared styles.
