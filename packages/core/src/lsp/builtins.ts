import type { Lsp } from "@opencode/schema/lsp"

const TYPESCRIPT_EXTENSIONS = [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"]

// Defaults mirror the language servers OpenCode v1 started. A server only runs when a tool or plugin
// asks it something, so listing them costs nothing on startup.
export function make(): Lsp.Server[] {
  return [
    {
      name: "typescript",
      command: ["typescript-language-server", "--stdio"],
      extensions: TYPESCRIPT_EXTENSIONS,
      markers: ["tsconfig.json", "jsconfig.json", "package.json"],
      refresh: "change",
      languageIds: {
        ".ts": "typescript",
        ".mts": "typescript",
        ".cts": "typescript",
        ".tsx": "typescriptreact",
        ".js": "javascript",
        ".mjs": "javascript",
        ".cjs": "javascript",
        ".jsx": "javascriptreact",
      },
    },
    {
      name: "python",
      command: ["pyright-langserver", "--stdio"],
      extensions: [".py", ".pyi"],
      markers: ["pyproject.toml", "setup.py", "setup.cfg", "requirements.txt"],
      languageIds: { ".py": "python", ".pyi": "python" },
    },
    {
      name: "rust",
      command: ["rust-analyzer"],
      extensions: [".rs"],
      markers: ["Cargo.toml"],
      languageIds: { ".rs": "rust" },
    },
    {
      name: "go",
      command: ["gopls"],
      extensions: [".go"],
      markers: ["go.mod"],
      languageIds: { ".go": "go" },
    },
    {
      name: "php",
      command: ["intelephense", "--stdio"],
      extensions: [".php", ".phtml"],
      markers: ["composer.json", ".symfony-lsp.json"],
      languageIds: { ".php": "php", ".phtml": "php" },
    },
  ]
}
