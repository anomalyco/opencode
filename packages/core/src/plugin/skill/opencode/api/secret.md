# secret

## GET /api/experimental/secret (experimental)

List write-only secret metadata. Secret values are never returned.

Parameters:
- `projectID?: string` Optional project ID to include project-scoped secrets alongside global secrets.
- `scope?: "global" | "project"` Optional scope filter: global or project.

Returns: `{ data: Credential.SecretSummary[] }`

## PUT /api/experimental/secret (experimental)

Create or rotate a named secret in global or project scope.

Body:
- `name: string` POSIX-style uppercase secret name (for example, SSH_PASSWORD).
- `value: string`
- `scope: "global" | "project"`
- `projectID?: string`

Returns: `{ data: Credential.SecretSummary }`

## DELETE /api/experimental/secret (experimental)

Delete a named secret by scope.

Parameters:
- `name: string` POSIX-style uppercase secret name (for example, SSH_PASSWORD).
- `scope: "global" | "project"`
- `projectID?: string`

Returns: nothing

## Types

- `Credential.SecretSummary`: `{ id: string; name: string; scope: "global" | "project"; projectID?: string; timeCreated: number; timeUpdated: number }`
