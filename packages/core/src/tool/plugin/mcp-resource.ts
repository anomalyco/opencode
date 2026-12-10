export * as McpResourceTools from "./mcp-resource.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { Tool } from "@opencode/schema/tool"
import { Effect, Schema } from "effect"
import { Mcp } from "../../mcp/index.js"
import { Permission } from "../../permission.js"
import { Mime } from "../../mime.js"
import { ReadToolFileSystem } from "../read-filesystem.js"

export const Plugin = {
  id: "opencode.tools.mcp-resources",
  effect: Effect.fn("McpResourceTools.Plugin")(function* (ctx: Context) {
    const mcp = yield* Mcp.Service
    const permission = yield* Permission.Service

    yield* ctx.tool
      .transform((editor) => {
        editor.add({
          name: "list_mcp_resources",
          options: { namespace: "opencode", codemode: { idempotent: true } },
          description:
            "List documents, records, and other data exposed by MCP servers. Use this when the user refers to something that is not a local file, such as a URI with a custom scheme, then load a match with read_mcp_resource. Each entry names the server to read it from. Templates are resources addressed by a parameter such as a record ID; fill in the uriTemplate placeholders before reading.",
          input: Schema.Struct({
            server: Schema.optionalKey(
              Schema.String.annotate({ description: "MCP server name as configured. Omit to list every server." }),
            ),
          }),
          output: Schema.Struct({
            resources: Schema.Array(Mcp.Resource),
            templates: Schema.Array(Mcp.ResourceTemplate),
          }),
          execute: (input, context) =>
            Effect.gen(function* () {
              // Listing every server checks each server name so per-server rules still apply.
              const servers =
                input.server === undefined ? (yield* mcp.servers()).map((server) => server.name) : [input.server]
              yield* permission.assert({
                action: "opencode_list_mcp_resources",
                resources: servers,
                save: servers,
                metadata: {},
                ...Permission.invocation(context),
              })
              const catalog =
                input.server === undefined ? yield* mcp.resourceCatalog() : yield* mcp.resources({ server: input.server })
              // MCP App views (`ui://`) are UI for the client to render, not content for the model.
              return {
                output: {
                  resources: catalog.resources.filter((resource) => !resource.uri.startsWith("ui://")),
                  templates: catalog.templates.filter((template) => !template.uriTemplate.startsWith("ui://")),
                },
              }
            }).pipe(Effect.mapError((error) => new ToolFailure({ message: error.message, error }))),
        })
        editor.add({
          name: "read_mcp_resource",
          options: { namespace: "opencode", codemode: { idempotent: true } },
          description:
            "Read one MCP resource by server and URI. Not for local files. Always return the full contents rather than slicing or filtering them; oversized output is truncated automatically and the full content is saved to a file you can read. Images and PDFs are shown to you directly.",
          input: Schema.Struct({
            server: Schema.String.annotate({
              description: "The server field of the discovered resource.",
            }),
            uri: Schema.String.annotate({
              description: "Exact resource URI from discovery, an expanded uriTemplate, or the user.",
            }),
          }),
          output: Mcp.ResourceContent,
          execute: (input, context) =>
            Effect.gen(function* () {
              yield* permission.assert({
                action: "opencode_read_mcp_resource",
                resources: [`${input.server}:${input.uri}`],
                save: [`${input.server}:*`],
                metadata: { server: input.server, uri: input.uri },
                ...Permission.invocation(context),
              })
              const resource = yield* mcp.readResource(input)
              if (!resource)
                return yield* new ToolFailure({
                  message: `MCP server "${input.server}" is not connected or does not expose resources`,
                })
              const content = resource.contents.flatMap((part): Tool.Content[] => {
                if (part.type === "text") {
                  const label = part.mimeType === undefined ? part.uri : `${part.uri} (${part.mimeType})`
                  return [{ type: "text", text: `[Resource ${label}]\n${part.text}` }]
                }
                const mime = part.mimeType === undefined ? undefined : Mime.essence(part.mimeType)
                if (mime !== undefined && ReadToolFileSystem.MEDIA_MIMES.has(mime))
                  return [{ type: "file", uri: `data:${mime};base64,${part.blob}`, mime }]
                // Other binary parts are only noted, so the model still sees they exist.
                const label = part.mimeType === undefined ? part.uri : `${part.uri} (${part.mimeType})`
                return [{ type: "text", text: `[Resource ${label}: binary content omitted]` }]
              })
              return {
                // A part's `_meta` is for MCP App hosts, such as a view's CSP, not for the model.
                output: { ...resource, contents: resource.contents.map(({ _meta: _, ...part }) => part) },
                // Without media the model reads the stringified output. With media it reads only `content`, so the
                // text parts go there too, labeled with their URIs.
                content: content.some((part) => part.type === "file") ? content : [],
              }
            }).pipe(
              Effect.mapError((error) =>
                error instanceof ToolFailure
                  ? error
                  : new ToolFailure({
                      message: `Unable to read MCP resource ${input.server}:${input.uri}: ${error.message}`,
                      error,
                    }),
              ),
            ),
        })
      })
      .pipe(Effect.orDie)
  }),
}
