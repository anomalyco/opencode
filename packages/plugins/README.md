# Official plugins

Each directory is a separately installable OpenCode plugin. Plugins are currently installed from Git URLs, not npm. The URL can omit a branch name to use the repository's default branch.

These packages are not bundled with OpenCode or loaded automatically. Do not add them to Core's dependencies, its built-in plugin registry, or the repository's `.opencode/plugins/` directory.

| Plugin                                                 | Directory                               |
| ------------------------------------------------------ | --------------------------------------- |
| [Cloudflare artifacts](cloudflare-artifacts/README.md) | `packages/plugins/cloudflare-artifacts` |
| [Figma](figma/README.md)                               | `packages/plugins/figma`                |
| [Gimble](gimble/README.md)                             | `packages/plugins/gimble`               |
| [S3 artifacts](s3-artifacts/README.md)                 | `packages/plugins/s3-artifacts`         |
| [Vercel artifacts](vercel-artifacts/README.md)         | `packages/plugins/vercel-artifacts`     |
