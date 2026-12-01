export function escapeHtml(input: string): string {
  return input
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

function renderInline(raw: string): string {
  const segments: string[] = [];
  let remaining = escapeHtml(raw);

  // Protect inline code spans before transforming bold/italic/links.
  remaining = remaining.replace(/`([^`\n]+)`/g, (_match, code: string) => {
    const token = `\u0000CODE${segments.length}\u0000`;
    segments.push(`<code class="oc-inline-code">${code}</code>`);
    return token;
  });

  // Markdown links [label](https://...)
  remaining = remaining.replace(
    /\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g,
    '<a class="oc-link" href="$2" data-external-url="$2">$1</a>',
  );

  // Bold and italic
  remaining = remaining.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
  remaining = remaining.replace(/\*([^*\n]+)\*/g, "<em>$1</em>");

  // File references like @src/foo.ts#12-20 or explicit relative paths with line numbers
  remaining = remaining.replace(
    /(^|[\s(])@([A-Za-z0-9_./\\-]+\.[A-Za-z0-9]+)(?:#(\d+)(?:-\d+)?)?/g,
    (_m, lead: string, filePath: string, line?: string) => {
      const label = line ? `@${filePath}#${line}` : `@${filePath}`;
      const lineAttr = line ? ` data-line="${line}"` : "";
      return `${lead}<button type="button" class="oc-file-ref" data-open-file="${filePath}"${lineAttr}>${label}</button>`;
    },
  );

  for (let i = 0; i < segments.length; i += 1) {
    remaining = remaining.replace(`\u0000CODE${i}\u0000`, segments[i]!);
  }

  return remaining;
}

/**
 * Lightweight, XSS-safe Markdown to HTML renderer tailored for VS Code Webviews.
 */
export function renderMarkdown(markdown: string): string {
  if (!markdown) {
    return "";
  }

  const lines = markdown.replace(/\r\n/g, "\n").split("\n");
  const out: string[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i]!;

    // Fenced code blocks
    const fenceMatch = /^```([^\s`]*)\s*$/.exec(line);
    if (fenceMatch) {
      const lang = fenceMatch[1] ?? "";
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !/^```\s*$/.test(lines[i]!)) {
        codeLines.push(lines[i]!);
        i += 1;
      }
      if (i < lines.length) {
        i += 1;
      }
      const codeText = codeLines.join("\n");
      const escapedCode = escapeHtml(codeText);
      const encodedCopy = escapeHtml(codeText);
      const langBadge = lang ? `<span class="oc-code-lang">${escapeHtml(lang)}</span>` : "";
      out.push(
        `<div class="oc-code-block"><div class="oc-code-header">${langBadge}<button type="button" class="oc-copy-btn" data-copy-code="${encodedCopy}">Copy</button></div><pre><code>${escapedCode}</code></pre></div>`,
      );
      continue;
    }

    // Blank line
    if (!line.trim()) {
      i += 1;
      continue;
    }

    // Headings
    const headingMatch = /^(#{1,6})\s+(.+)$/.exec(line);
    if (headingMatch) {
      const level = headingMatch[1]!.length;
      out.push(`<h${level} class="oc-h${level}">${renderInline(headingMatch[2]!)}</h${level}>`);
      i += 1;
      continue;
    }

    // Horizontal rule
    if (/^(\*{3,}|-{3,}|_{3,})\s*$/.test(line)) {
      out.push('<hr class="oc-hr" />');
      i += 1;
      continue;
    }

    // Blockquote
    if (/^>\s?/.test(line)) {
      const quoteLines: string[] = [];
      while (i < lines.length && /^>\s?/.test(lines[i]!)) {
        quoteLines.push(lines[i]!.replace(/^>\s?/, ""));
        i += 1;
      }
      out.push(`<blockquote class="oc-quote">${quoteLines.map(renderInline).join("<br />")}</blockquote>`);
      continue;
    }

    // Unordered list
    if (/^\s*[-*+]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*[-*+]\s+/.test(lines[i]!)) {
        items.push(`<li>${renderInline(lines[i]!.replace(/^\s*[-*+]\s+/, ""))}</li>`);
        i += 1;
      }
      out.push(`<ul class="oc-list">${items.join("")}</ul>`);
      continue;
    }

    // Ordered list
    if (/^\s*\d+\.\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i]!)) {
        items.push(`<li>${renderInline(lines[i]!.replace(/^\s*\d+\.\s+/, ""))}</li>`);
        i += 1;
      }
      out.push(`<ol class="oc-list">${items.join("")}</ol>`);
      continue;
    }

    // Paragraph
    const paraLines: string[] = [];
    while (
      i < lines.length &&
      lines[i]!.trim() &&
      !/^```/.test(lines[i]!) &&
      !/^#{1,6}\s+/.test(lines[i]!) &&
      !/^>\s?/.test(lines[i]!) &&
      !/^\s*[-*+]\s+/.test(lines[i]!) &&
      !/^\s*\d+\.\s+/.test(lines[i]!)
    ) {
      paraLines.push(lines[i]!);
      i += 1;
    }
    out.push(`<p>${paraLines.map(renderInline).join("<br />")}</p>`);
  }

  return out.join("");
}
