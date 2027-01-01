# mcp

## GET /api/mcp

Retrieve configured MCP servers and their connection status.

Returns: `{ location: Location.PublicRef; data: Mcp.Server[] }`

## POST /api/mcp/{server}/connect

Connect an MCP server at runtime, overriding a disabled configuration until restart.

Returns: nothing

## POST /api/mcp/{server}/disconnect

Disconnect an MCP server at runtime, removing its tools until reconnected.

Returns: nothing

## GET /api/mcp/resource

Retrieve resources and resource templates from connected MCP servers.

Returns: `{ location: Location.PublicRef; data: Mcp.ResourceCatalog }`

## Types

- `Location.PublicRef`: `{ directory: string }`
- `Mcp.Resource`: `{ server: string; name: string; uri: string; description?: string; mimeType?: string }`
- `Mcp.ResourceCatalog`: `{ resources: Mcp.Resource[]; templates: Mcp.ResourceTemplate[] }`
- `Mcp.ResourceTemplate`: `{ server: string; name: string; uriTemplate: string; description?: string; mimeType?: string }`
- `Mcp.Server`: `{ name: string; status: Mcp.Status.Connected | Mcp.Status.Pending | Mcp.Status.Disabled | Mcp.Status.Failed | Mcp.Status.NeedsAuth; title?: string; integrationID?: string }`
- `Mcp.Status.Connected`: `{ status: "connected" }`
- `Mcp.Status.Disabled`: `{ status: "disabled" }`
- `Mcp.Status.Failed`: `{ status: "failed"; error: string }`
- `Mcp.Status.NeedsAuth`: `{ status: "needs_auth"; error: string }`
- `Mcp.Status.Pending`: `{ status: "pending" }`
