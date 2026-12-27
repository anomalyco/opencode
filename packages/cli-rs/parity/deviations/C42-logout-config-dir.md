# C42: `auth logout` waits for the plugins of `OPENCODE_CONFIG_DIR`

TypeScript: before it removes the credential, `opencode auth logout` waits for the plugins of the global config
Location at `Global.Path.config` (`packages/cli/src/commands/handlers/auth/logout.ts:38`). That path ignores
`OPENCODE_CONFIG_DIR`, so with the variable set TS waits for a Location the server does not remove from.

Rust: `opencode-native auth logout` waits for the plugins of the config directory from `Paths::from_env`, which
honors `OPENCODE_CONFIG_DIR`. That is the directory of the server's `Global.Service.config`, the Location that
runs the removal and its remote revoke.

Reason: the wait exists so the sign-in method of the removing Location is loaded; Rust waits for that Location.
Without `OPENCODE_CONFIG_DIR` both sides read the same directory. No P-CLI case sets the variable for
`auth logout`.
