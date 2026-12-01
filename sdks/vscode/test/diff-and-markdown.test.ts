import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { splitUnifiedPatch } from "../src/diff.js";
import { renderMarkdown } from "../src/webview/markdown.js";

describe("splitUnifiedPatch", () => {
  it("extracts clean before and after text views across multiple hunks", () => {
    const patch = [
      "--- a/src/file.ts",
      "+++ b/src/file.ts",
      "@@ -1,3 +1,3 @@",
      " const a = 1;",
      "-const b = 2;",
      "+const b = 3;",
      " const c = 4;",
      "@@ -10,2 +10,3 @@",
      " return a;",
      "+// added comment",
      " }",
    ].join("\n");

    const result = splitUnifiedPatch(patch);
    assert.equal(result.before, "const a = 1;\nconst b = 2;\nconst c = 4;\n\nreturn a;\n}");
    assert.equal(result.after, "const a = 1;\nconst b = 3;\nconst c = 4;\n\nreturn a;\n// added comment\n}");
  });
});

describe("renderMarkdown", () => {
  it("escapes HTML safely while rendering code blocks and clickable file mentions", () => {
    const html = renderMarkdown(
      [
        "# Summary",
        "",
        "Updated @src/extension.ts#10-20 with **strict** checks and `<script>alert(1)</script>`.",
        "",
        "```ts",
        "const x = '<img src=x onerror=alert(1)>';",
        "```",
      ].join("\n"),
    );

    assert.equal(html.includes("<script>"), false);
    assert.equal(html.includes("<img "), false);
    assert.ok(html.includes('<h1 class="oc-h1">Summary</h1>'));
    assert.ok(html.includes('data-open-file="src/extension.ts" data-line="10"'));
    assert.ok(html.includes('<span class="oc-code-lang">ts</span>'));
    assert.ok(html.includes("data-copy-code="));
  });
});
