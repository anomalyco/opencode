# Gimble

An opt-in OpenCode plugin for [Gimble](https://gimble.app) that wires two secretless capabilities without placing plaintext credentials in OpenCode config, process memory, or model context:

1. **MCP server registration:** Registers Gimble's local MCP server (`gimble --mcp --agent OpenCode`) so agents can invoke Touch ID–gated `request_secret`, `request_sign_in`, and `request_app_access` tools.
2. **Automatic local proxy env injection:** Hooks `shell.create.before` to read non-secret proxy and CA bundle environment variables from `gimble proxy env --json` (`HTTPS_PROXY`, `NO_PROXY`, `NODE_USE_ENV_PROXY`, `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`, `GIT_SSL_CAINFO`, `DENO_CERT`) when Gimble Desktop's selective proxy is running. Format-preserving secret placeholders in `.env` are swapped on the wire only for their pinned hostnames.

When Gimble is not installed or Gimble Desktop is not running, the shell hook fails open and leaves shell environments unchanged.

## Install

Install directly from Git:

```sh
opencode plugin add 'git+https://github.com/anomalyco/opencode.git#path:packages/plugins/gimble'
```

For local development, add the directory to `plugins` in `opencode.jsonc`:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "plugins": ["./packages/plugins/gimble"],
}
```

## Options

Configure plugin options in `opencode.jsonc` if you need non-default behavior:

| Option          | Type      | Default      | Description                                                                |
| --------------- | --------- | ------------ | -------------------------------------------------------------------------- |
| `binary`        | `string`  | `"gimble"`   | Path or command name for the local Gimble CLI / native-host binary.        |
| `agent`         | `string`  | `"OpenCode"` | Agent display name passed to `gimble --mcp --agent <name>`.                |
| `mcp`           | `boolean` | `true`       | Register `mcp.servers.gimble` if not already configured by the user.       |
| `proxy`         | `boolean` | `true`       | Inject Gimble's local proxy and CA bundle env vars into shell invocations. |
| `overrideProxy` | `boolean` | `false`      | Replace an already-set `HTTPS_PROXY` pointing to another proxy.            |

Existing `mcp.servers.gimble` configuration takes precedence, including disabled servers and custom arguments.

## Remove

```sh
opencode plugin remove 'git+https://github.com/anomalyco/opencode.git#path:packages/plugins/gimble'
```
