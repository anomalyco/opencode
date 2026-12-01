/**
 * Reconstructs clean before/after text views from a unified diff patch so VS Code's
 * built-in `vscode.diff` editor can display rich side-by-side changes for any session diff.
 */
export function splitUnifiedPatch(patch: string): { readonly before: string; readonly after: string } {
  if (!patch.trim()) {
    return { before: "", after: "" };
  }

  const lines = patch.split(/\r?\n/);
  const beforeLines: string[] = [];
  const afterLines: string[] = [];
  let inHunk = false;

  for (const line of lines) {
    if (line.startsWith("@@")) {
      if (inHunk) {
        beforeLines.push("");
        afterLines.push("");
      }
      inHunk = true;
      continue;
    }

    if (!inHunk) {
      if (
        line.startsWith("diff --git") ||
        line.startsWith("index ") ||
        line.startsWith("--- ") ||
        line.startsWith("+++ ") ||
        line.startsWith("new file mode") ||
        line.startsWith("deleted file mode")
      ) {
        continue;
      }
      continue;
    }

    if (line.startsWith("\\ No newline at end of file")) {
      continue;
    }

    const prefix = line[0];
    const content = line.slice(1);
    if (prefix === "+") {
      afterLines.push(content);
    } else if (prefix === "-") {
      beforeLines.push(content);
    } else if (prefix === " ") {
      beforeLines.push(content);
      afterLines.push(content);
    }
  }

  return {
    before: beforeLines.join("\n"),
    after: afterLines.join("\n"),
  };
}
