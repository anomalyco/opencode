# E16: the model picker experiment

**TypeScript.** `DialogModel` searches each model's title and provider name with fuzzysort
(`packages/tui/src/component/dialog-model.tsx:150-157`). The Experiments dialog lists no model picker experiment.

**Rust.** The Rust-only experiment `model-picker` (`experimental["model-picker"]` in `cli.json`, listed in the
Experiments dialog as "Model picker") changes the picker as follows. Off, the picker searches as in TypeScript, apart
from E16-model-search-ties.

1. Search by ID. The model ID and the provider ID are search keys next to the title and the provider name, so
   `gpt-6.2-sol` finds GPT-6.2 Sol. A query with `/` matches a model in either reading: the whole query against the
   model ID, which may hold a slash itself (`x-ai/grok` finds OpenRouter's `x-ai/grok-4.7`), or the provider's name or
   ID with the part before the first `/` and the model's title or ID with the part after it (`openai/gpt` and
   `openai/6.2`); an empty part matches every model.
2. Providers in the desktop app's order. Wherever models are grouped by provider, the providers follow the desktop
   app's `popularProviders` (`packages/app/src/providers/catalog/order.ts`: OpenCode Go, OpenCode, Google AI Plan,
   OpenAI, Anthropic, Claude Agent, GitHub Copilot, Google, OpenRouter, Vercel), then the others by name; inside a
   provider, the server's order (newest first), without moving free models first. TypeScript puts OpenCode Go and
   OpenCode first and the others by name, free models first. "List order" below means this order.
3. Search ranks in tiers. A match ranks by the first of these that holds: the query names its provider (the
   provider's name or ID starts with the query); the title starts with the query, or each word of the query starts a
   word of the title (`6.2 sol`, `gpt 6`); the title contains the query once punctuation and spaces are dropped
   (`gpt-6.2-sol`); any other fuzzy match. For a `provider/model` query the part after the `/` decides the tier.
   Inside a tier: favorites when the picker opened, then recent models by position, then list order. TypeScript ranks
   by fuzzysort's score, which favors short titles, then moves free models and favorites first.
4. Facts for the highlighted model. The picker opens at the Large size (88 columns). A row shows its title, with its
   variant, then the favorite marker. Where no header names the provider (Favorites, Recent, Free and search
   results), its provider shows between them, in a column as wide as the longest provider name (up to 32 cells) so
   that names such as `Anomaly / OpenCode Go` show whole; a row too narrow for both cuts its title. One line
   under the list shows the highlighted model's facts, each only when the model has it: the context window, the price
   in dollars per million input and output tokens or `Free`, the release month (UTC), and `beta` or `alpha` from the
   model's status, as in `1M context · $4/$20 per 1M tokens · Oct 2026`. The line stays while the highlight moves,
   empty on an `N older` row. TypeScript shows the title and, on search, Favorites and Recent rows, the provider
   inline.
5. Favorites and Recent are shortcuts. A model listed under Favorites or Recent stays in its provider group too, so
   no group loses rows. The current-model marker shows once, on the first copy, and the list opens with that copy
   highlighted. Favoriting either copy marks both, and the highlight stays on the copy it was on. TypeScript lists a
   model once: Favorites and Recent take it out of its provider group.
6. Variants in the picker. The current model's rows and the recent models' rows show the variant they run with, as
   `GPT-6.2 Sol · high`. In a search of several words, a word that equals a variant ID of the models the other words
   find (case aside) names that variant: `astra high` lists GPT-6 Astra as `GPT-6 Astra · high`, and Enter selects
   the model and sets the variant in one step, without the variant dialog. The variant is saved under the model's own
   key in `model.json`, as the variant dialog saves it. A search that names no variant works as above. TypeScript
   shows no variant in the picker, and `high` matches nothing.

**Reason.** A person often knows a model by its ID or as `provider/model`, the form the CLI and config use, and today
those queries find nothing. The rules sit behind one experiment so the lead can try them before they replace the
TypeScript behaviour (`next/model-picker/plan.md`). `parity/component/E.18a-settings.tsx` records the Experiments
dialog with the same registry as Rust, as it does for X02-new-designs-graduated.

## Collapse older versions (`model-picker-collapse`)

A second Rust-only experiment, `experimental["model-picker-collapse"]` ("Model picker: older versions" in the
Experiments dialog), takes effect only with `model-picker` on too. In the list without a search, each group shows the
newest version of a model, and the older versions sit under one muted `N older` row at the group's end; Enter on that
row lists them in its place. Versions of a model share their models.dev `family` and their title without version
numbers (`GPT-6.2 Sol` and `GPT-6.1 Sol`; not `GPT-6.2 Sol Healthcare`, `GPT-6.2 Sol (US)` or `gpt-oss-120b`), since
`family` alone groups a provider's sibling models together (OpenAI's `gpt-sol` holds GPT-6.2 Sol Healthcare and
Daybreak Blue, `gemini` holds Gemini 4's four models). A model without a `family` never collapses. The current,
favorite and recent models always show, and a search lists every model. TypeScript lists every version.
