---
name: machines
description: Use when pairing an OpenCode machine, working on a remote machine path, transferring a file or forwarding a port between machines, or diagnosing a worker connection.
---

# Machines

The OpenCode service is the home. A paired machine runs a compatible worker
and has its own filesystem and processes. The machine feature is experimental.

## Choose the operation

1. Check the current tool catalog and machine status before selecting a target.
   Use `machine.list` in Code Mode or `opencode machine list` on the home.
2. For a file or command on a connected machine, use a path such as
   `gpu:~/project` with the file tools or as the shell workdir. Search using
   the machine's shell; `grep` and `glob` do not search remote machines.
3. For a transfer or forward between two distinct paired machines, use the
   machine tools if both workers support the operation. A transfer is one
   file, not a directory. A forward listens on the `from` machine's loopback
   port and connects to the `to` machine's loopback port. Stop it with the
   returned ID when it is no longer needed. Neither endpoint can be `local`.
   If stopping it reports an unknown outcome, keep the ID. Retry after the
   workers are reachable when creation returned. When creation may still be in
   progress and the original peer link is alive, a retry cannot confirm cleanup.
   After that link is gone, successful revokes clear the record. Check the
   workers yourself before using `force`; `force` stops nothing.

## Pair and reconnect

Check that the home has the `experimental.machines` flag enabled and that a
compatible worker and its installation instructions exist for the target OS
and architecture. The machine CLI creates invitations; it does not install a
worker. Do not invent a release, download URL, checksum, or worker command.

Create the invitation on the home with `opencode machine add <name>`. Use
`--url` only for an address the target can reach and the user permits. Protect
the one-time join string as a secret, including from logs and conversation.
Follow the verified worker's instructions on the target, then confirm that the
machine is paired and connected. An expired or spent invitation needs a new
one. A reconnect uses the existing identity; do not replace a key or remove a
machine merely because it is offline.

When installation requires changing a service, network exposure, a pairing,
or stored identity, explain the impact and obtain the appropriate approval.
Keep a recovery path and preserve existing keys and state unless the user has
explicitly authorized their removal. Never restart or modify another machine's
worker as a side effect of fixing the selected machine.

## Work safely

The home and remote filesystems are separate unless the user has configured a
shared filesystem. Do not enable Remote Login or assume a mount exists. If a
connection drops during a command, report an unknown outcome rather than
rerunning a command that may have started. Check the worker, route, and status
before retrying an operation. Describe the observed connection path only when
the tools report it; do not claim a direct or relayed path by assumption.
