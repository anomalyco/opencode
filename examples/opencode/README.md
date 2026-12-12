# OpenCode plugin: models-metadata

- Upstream: `sst/opencode`, tip `6e2ed792` (main).
- Deliverable: `models-metadata.ts`, `oracle.ts` and `grammar.v0.paths.tsv`, copied into
  `.opencode/plugins/models-metadata/`.
- Integration point: the Promise plugin API (`@opencode/plugin`, `Plugin.define`):
  `ctx.tool.transform` adds the `models_metadata` tool, `ctx.session.hook("http.response")` checks
  every `/models` response.
- Behavior: the response body is read through `event.response.clone()`, so the response is never
  altered or rejected. Keys outside the grammar are logged with `console.warn`; a body that is not
  JSON is logged as "not checked". The tool checks a facts document, a listing item, or lists the
  grammar paths.
- Verification: `bun build --no-bundle` transpiles the plugin. No type-check was run (the opencode
  checkout has no `node_modules`); the hook names and shapes come from
  `packages/plugin/src/effect/session.ts`.

- Draft PR: https://github.com/anomalyco/opencode/pull/68126
