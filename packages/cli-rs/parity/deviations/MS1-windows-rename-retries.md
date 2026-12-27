# MS1: Windows atomic rename retries under reader contention

TypeScript retries a busy atomic replacement 20 times at 10 ms intervals (`writeJsonAtomic`). On Unix, the native
client keeps that count (`RENAME_TRIES = 20`, though `busy` is always false there). On Windows, `busy::rename`
(`crates/util/src/busy.rs`) sleeps 2 ms between attempts until a 1 s wall-clock `Instant` deadline expires, always
making at least one retry after the initial busy error.

Multiple Windows readers opening the destination without `FILE_SHARE_DELETE` can leave only short gaps between opens;
the 2 ms wait retries more often when the timer is fine, while the 1 s wall-clock deadline bounds permanently locked
files and genuine access-denied errors to roughly 1 s even though Windows's default ~15.6 ms timer tick rounds short
sleeps up. `Storage::update` holds its lock during these retries. A path that stays busy still returns an error, and
the original file stays intact until the rename succeeds.
