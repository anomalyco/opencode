# plugin

## GET /api/plugin

Retrieve enabled server plugins and their current status.

Returns: `{ location: Location.PublicRef; data: Plugin.Info[] }`

## POST /api/plugin/check

Check one or all package plugins for available updates.

Body:
- `target?: string`

Returns: `{ location: Location.PublicRef; data: Plugin.Info[] }`

## Types

- `Location.PublicRef`: `{ directory: string }`
- `Plugin.Features`: `{ server?: true; tui?: true; rpc?: true; gui?: true }`
- `Plugin.Info`: `{ id?: string; source: Plugin.Source; features: Plugin.Features; state: Plugin.State }`
- `Plugin.Source`: `{ type: "builtin" } | { type: "package"; target: string; version?: string; outdated?: true; updating?: true; checkError?: string } | { type: "local"; path: string } | { type: "sdk" }`
- `Plugin.State`: `{ status: "active" } | { status: "failed"; error: string; ref?: string }`
