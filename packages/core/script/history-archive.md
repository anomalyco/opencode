# Offline session archive (experimental)

Use Node 24.10+ and a trusted local copy of your **own** database. Stop all writers first and keep them stopped until you have finished. Never place an output beside stale `-wal` or `-shm` files. Keep the original database, WAL and media together as a backup. These commands never replace the input or install the result. A new directory is required each time.

```sh
node history-archive.mjs save source.db SESSION_ID cold
node history-archive.mjs restore current.db cold/session-*.sqlite.gz recovered
```

`save` copies one already archived, idle, independent session. `restore` adds it to a fresh copy of the same database lineage where that session is absent. It preserves subsequent changes to active history. It refuses occupied IDs, missing projects, different columns or conflicting shared bytes. The session retains its archived status. The archive records the applied migration IDs. Restore before upgrading the database. The tool only supports the 78-migration schema ending in `20261211112203_session_asset`.

Keep the archive's filename: it contains the SHA-256 of the compressed file. The checksum detects accidental damage, not tampering. Both outputs contain private, unencrypted data. Keep them private. Restoring requires free space for a database copy, inflated archive and SQLite journals. On failure, keep the source; ignore partial files and retry in a new directory. Only a successful exit and `recovered/opencode.db` indicate a finished restore.

For recovery without OpenCode or Node, open a decompressed copy with stock SQLite:

```sh
gzip -dc cold/session-*.sqlite.gz > session.sqlite
shasum -a 256 cold/session-*.sqlite.gz
sqlite3 -readonly session.sqlite 'PRAGMA integrity_check; SELECT id,type,seq FROM session_message ORDER BY seq;'
```

Legacy v1 rows remain in place. Finish any v1 import before archiving. The archive stores raw rows, including separate parts, instruction history, events and referenced SQLite blobs. It excludes unrelated projects, credentials and other sessions. It needs the original database for a runnable restore. External files stay in place. Sessions with v2 media dependencies, links to parents, children or forks, queued work, jobs, automations, shares or artifacts stay in the active database.

## Create a smaller active copy

```sh
node history-archive.mjs offload source.db SESSION_ID split
node history-archive.mjs restore split/opencode.db split/session-*.sqlite.gz recovered
```

`offload` works on a private backup. It publishes the verified archive, removes the selected session and its event sequence from the backup, then runs `VACUUM` and integrity checks before publishing `split/opencode.db`. Allow room for the copy, another copy during `VACUUM`, and the archive plus two uncompressed staging files. Shared blobs stay in the active copy.

Older builds see ordinary active history. They cannot list or open the offloaded session. Restore using the most recent compatible active database, including edits made in the meantime. A successful command produces a snapshot, and any later writes to the source stay there. The tool never switches databases for you.
