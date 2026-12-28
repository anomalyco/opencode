import type { ContentBlock, ContentChunk, ResourceLink } from "@agentclientprotocol/sdk"
import path from "node:path"
import { fileURLToPath, pathToFileURL } from "node:url"
import { Result } from "effect"

export type PromptPart =
  | { readonly type: "text"; readonly text: string; readonly synthetic?: boolean; readonly ignored?: boolean }
  | { readonly type: "file"; readonly url: string; readonly filename?: string; readonly mime: string }

type ReplayPart = PromptPart | { readonly type: "reasoning"; readonly text: string }

export function promptContentToParts(content: readonly ContentBlock[]): PromptPart[] {
  return content.flatMap(contentBlockToParts)
}

function contentBlockToParts(block: ContentBlock): PromptPart[] {
  const audience = block.annotations?.audience
  const userOnly = audience?.length === 1 && audience[0] === "user"
  switch (block.type) {
    case "text": {
      if (audience?.length === 1 && audience[0] === "assistant") {
        return [{ type: "text", text: block.text, synthetic: true }]
      }
      if (userOnly) return [{ type: "text", text: block.text, ignored: true }]
      return [{ type: "text", text: block.text }]
    }
    case "image": {
      // Blocks meant only for the user never reach the model, as with user-only text.
      if (userOnly) return []
      const url = block.data ? `data:${block.mimeType};base64,${block.data}` : block.uri
      if (!url) return []
      const filename = filenameFromUri(block.uri ?? undefined) ?? "image"
      if (url.startsWith("data:")) return [{ type: "file", url, filename, mime: block.mimeType }]
      return [resourceLinkToPart({ uri: url, name: filename, mimeType: block.mimeType })]
    }
    case "resource_link":
      if (userOnly) return []
      return [resourceLinkToPart(block)]
    case "resource": {
      if (userOnly) return []
      if ("text" in block.resource) {
        const parsed = URL.canParse(block.resource.uri) ? new URL(block.resource.uri) : undefined
        const decoded =
          parsed?.protocol === "file:"
            ? Result.try(() => fileURLToPath(parsed)).pipe(
                Result.orElse(() => Result.try(() => decodeURIComponent(parsed.pathname))),
                Result.getOrUndefined,
              )
            : undefined
        if (!parsed || decoded === undefined)
          return [{ type: "text", text: `[${block.resource.uri}]\n${block.resource.text}` }]
        const line = parsed.hash.match(/^#L(\d+)/)?.[1]
        const filepath = path.sep === "\\" ? decoded.replace(/\\/g, "/") : decoded
        return [{ type: "text", text: `[${filepath}${line ? `:${line}` : ""}]\n${block.resource.text}` }]
      }
      const filename = filenameFromUri(block.resource.uri) ?? "file"
      // ACP makes `mimeType` optional, so infer it from the name rather than dropping the bytes.
      const mime = block.resource.mimeType || Bun.file(filename).type.split(";")[0] || "application/octet-stream"
      return [
        {
          type: "file",
          url: block.resource.uri.startsWith("data:")
            ? block.resource.uri
            : `data:${mime};base64,${block.resource.blob}`,
          filename,
          mime,
        },
      ]
    }
    default:
      return []
  }
}

export function partsToContentChunks(parts: readonly ReplayPart[]): ContentChunk[] {
  return parts.flatMap((part): ContentChunk[] => {
    if (part.type === "text") {
      if (!part.text) return []
      return [
        {
          content: {
            type: "text",
            text: part.text,
            ...(part.synthetic ? { annotations: { audience: ["assistant" as const] } } : {}),
            ...(!part.synthetic && part.ignored ? { annotations: { audience: ["user" as const] } } : {}),
          },
        },
      ]
    }
    if (part.type === "reasoning") {
      return part.text ? [{ content: { type: "text", text: part.text } }] : []
    }
    if (part.url.startsWith("file://")) {
      return [
        {
          content: {
            type: "resource_link",
            uri: part.url,
            name: part.filename ?? "file",
            mimeType: part.mime,
          },
        },
      ]
    }
    if (!part.url.startsWith("data:")) return []
    const match = /^data:([^;]+);base64,(.*)$/.exec(part.url)
    if (!match?.[1] || match[2] === undefined) return []
    const mime = match[1]
    const data = match[2]
    if (mime.startsWith("image/")) {
      return [
        {
          content: {
            type: "image",
            mimeType: mime,
            data,
            uri: pathToFileURL(part.filename ?? "image").href,
          },
        },
      ]
    }
    return [
      {
        content: {
          type: "resource",
          resource:
            mime.startsWith("text/") || mime === "application/json"
              ? {
                  uri: pathToFileURL(part.filename ?? "file").href,
                  mimeType: mime,
                  text: Buffer.from(data, "base64").toString("utf8"),
                }
              : {
                  uri: pathToFileURL(part.filename ?? "file").href,
                  mimeType: mime,
                  blob: data,
                },
        },
      },
    ]
  })
}

function resourceLinkToPart(link: ResourceLink): PromptPart {
  const parsed = URL.canParse(link.uri) ? new URL(link.uri) : undefined
  // `file:/path` and `file:///path` name the same file; the parsed URL spells both as the latter.
  if (parsed?.protocol === "file:") {
    return {
      type: "file",
      url: parsed.href,
      filename: link.name || filenameFromUri(link.uri) || "file",
      mime: link.mimeType ?? "text/plain",
    }
  }
  if (parsed?.protocol === "zed:") {
    const pathname = parsed.searchParams.get("path")
    if (pathname)
      return {
        type: "file",
        url: pathToFileURL(pathname).href,
        filename: link.name || path.basename(pathname) || "file",
        mime: link.mimeType ?? "text/plain",
      }
  }
  return linkReference(link.name, link.uri)
}

export function linkReference(name: string | undefined, uri: string): PromptPart {
  return { type: "text", text: name ? `[${name}](${uri})` : uri }
}

function filenameFromUri(uri: string | undefined): string | undefined {
  if (!uri || uri.startsWith("data:")) return undefined
  if (URL.canParse(uri)) {
    const url = new URL(uri)
    // Zed's `path` query is already decoded; a URL path is not.
    const zedPath = url.protocol === "zed:" ? url.searchParams.get("path") : null
    if (zedPath) return path.basename(zedPath) || undefined
    return decodeComponent(path.basename(url.pathname)) || undefined
  }
  return path.basename(uri) || undefined
}

function decodeComponent(value: string) {
  return Result.try(() => decodeURIComponent(value)).pipe(Result.getOrElse(() => value))
}
