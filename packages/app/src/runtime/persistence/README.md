# Persisted State

`persisted(target, schema, initial, platformOverride?)` creates a Solid store whose
type comes from an Effect Schema codec. The required `initial` value supplies
store defaults and is checked against that type. The function returns the store, setter, storage
initialization result, readiness accessor, and a `reload` that applies the stored value unless the
store has an unsaved edit or is still loading. Both web and desktop use this boundary, including cross-window updates.

```ts
const Preferences = Persistence.struct({
  visible: Schema.Boolean,
  mode: Schema.Literals(["normal", "shell"]),
  directory: Persistence.optional(Schema.String),
  recent: Persistence.array(Schema.String),
})

type Preferences = typeof Preferences.Type

const [preferences, setPreferences, , ready] = persisted(Persist.global("preferences"), Preferences, {
  visible: true,
  mode: "normal",
  recent: [],
})
```

Keep initialization defaults in `initial`, not repeated across schema fields.
Plain struct fields recover independently from the corresponding initial value;
the resulting state is validated before entering the store. Arrays replace rather
than index-merge, explicit `null` is retained when allowed, and missing optional
values can inherit dynamic initial defaults.

Field codecs decode atomically, so the persistence layer does not attempt to
interpret arbitrary transformations. Collection-entry recovery and genuine
migration rules remain explicit in their schemas.

- `Persistence.fallback(schema, factory)` deliberately recovers invalid values as
  well as missing or undefined input. Use it for domain-specific recovery, such as
  defaults inside collection entries, not ordinary store initialization.
- `Persistence.optional(schema)` omits invalid fields as well as accepting missing
  or undefined input. Use ordinary `Schema.optional` when no codec-local recovery
  is needed; the initialized store boundary still recovers fields from `initial`.
- `Persistence.struct(fields)` makes fields mutable for Solid stores while preserving
  each field's optionality and codec. It does not add defaults or error recovery.
- `Persistence.record(valueSchema)` creates a mutable string-keyed record, defaulting
  missing or invalid records to a fresh `{}`. Its value schema determines entry
  recovery: pass `valueSchema.pipe(Schema.catchDecoding(() => Effect.succeed(Option.none())))`
  to discard only invalid entries, or `Persistence.fallback(valueSchema, factory)` to
  replace those entries. Don't pass `Persistence.optional(valueSchema)`: Effect rejects
  optional record values, and the record throws when it is built.
- `Persistence.array(schema)` defaults to an empty mutable array and discards
  invalid entries individually. Valid entries still pass through their codecs.
- Recovery is not a substitute for an explicit historical shape transformation.

## Writes

The setter returned by `persisted()` only marks the store dirty (`persist.ts`). The store is
serialized once per save window (100 ms), on owner cleanup, and when the page
hides, and the write is skipped when the serialized form did not change. Reactive observers
therefore see every mutation immediately and a burst of setter calls costs one encode. Call
`flushPersisted()` when a test or a shutdown path needs the write to have happened; the
desktop platform calls it before flushing its namespaces on shutdown. A real unsaved local
change wins over a value arriving from another window, and over a stored value that finishes
loading after the user already edited. A remote value that arrives while the store is dirty
is held until the save runs; if the local setter calls turned out not to change the
serialized form, the remote value is adopted instead of being lost. The lifecycle is the pure
machine in `persist-machine.ts`; a failed write restores the record of what storage holds, so the
next save writes the value again even when it did not change.

On the web, a `localStorage` write that hits the quota evicts other `opencode.*` values, largest
first, and puts every one back when that still does not make room. A failed eviction waits out a
backoff (5 s doubling to 60 s) before the next one, but reads, writes and removals always try storage
again (`storage-machine.ts`). The first failed write shows a toast once per page.

## Namespaces

On desktop, `platform.storage(name)` returns a `NamespaceStorage` (`namespace.ts`): the
in-memory truth for one storage namespace, modelled on VS Code's `Storage` class. The
namespace is loaded from the host once, reads are Map lookups from then on, and writes
update the cache immediately while being batched into one host round trip per flush
window (100 ms). `flush()` hands the batch to the driver synchronously, so a
flush on page hide is on the wire before the page goes away; the desktop platform flushes
every namespace before the IPC runtime is disposed and whenever the window is hidden. Each
local write carries a sequence number that is kept until the host accepts that exact write;
until then neither the initial load, a change from another window (`accept`), nor the retry
of an older failed batch can replace the key. The host also stamps every update with a
monotonic revision, returned in the ack and carried by change events and loads, so an event
that reaches a window after a newer ack or load for the same key is recognised as stale and
dropped; an event held back during an in-flight write, or a snapshot that finishes during
one, is applied after the ack when the host ordered it later. A failed batch puts its
unsuperseded keys back in the queue and retries on its own, doubling the delay up to about
26 s; a failed load resolves the waiting reads from memory and the next read loads again.
`clear()` raises the revision floor to the newest revision the window knows, so neither a late
snapshot nor an older event brings a cleared key back. The phases and ordering rules live in
the pure machine in `namespace-machine.ts`.

## Migrations

Describe shipped representations with schemas and transform their typed values
using `Schema.decode` or `Schema.decodeTo` and `SchemaGetter`. For whole-object
migrations, pass `Persistence.migrate(currentSchema, storedCodec)` instead of the
plain schema. The stored codec runs before defaults are applied, preserving
distinctions such as an absent current field identifying an older format. It
returns a candidate in the current encoded shape; the current schema then owns
recovery and validation.

Plain structs strip fields they do not list, so build every struct level of a
migration reader, including structs nested in unions or nullable values, with
`Persistence.legacy(fields)`. It keeps the fields the reader does not name, so a
migration can describe only the fields it observes without dropping unrelated
saved preferences. The current schema strips fields outside its contract. Writes
use only the current schema's encoder, never the legacy reader's encoder.

`Persistence.withInitial(schemaOrMigration, initial)` exposes the same initialized
codec for focused tests. Test canonical encoding and decode/encode/decode stability
as well as historical fixtures.

The initial load normalizes stored JSON through decoding and encoding, writing back the
canonical representation when it changed, and falls back to initial state for an invalid
document; malformed individual values can instead be recovered by their schemas.
Cross-window values are decoded before entering the store. Writes use the same
codec's encoder.

Storage-key relocation (`previousKey`, workspace aliases, draft storage moves)
remains separate from schema migration. Draft blob externalization and hydration
also remain in the storage adapter: composer codecs receive hydrated references,
not raw ID-only blob documents.

## Large draft content

Draft documents never carry large text inline. Any string of `draftTextThreshold`
characters or more is split into `draftTextChunk`-sized content-addressed blobs and
stored as `{ blob: { kind: "text", ids: [...] } }`; reads join the chunks again. A
content-keyed cache means unchanged chunks are not hashed or sent on later saves, so
typing after a large paste uploads one chunk per save rather than the paste. Chunk
boundaries never split a surrogate pair, and a failed upload is evicted so the next save
retries it.

Blob collection is made safe by validation on write, not by timing. A strict document write
is refused while it references blob ids the store does not hold, so the previous document
stays visible; the renderer uploads the missing bytes again from the chunk text or the image
`Blob` it still holds, renames the references to the ids the uploads returned (content hashes
normally, fresh ids on a store without WebCrypto), and publishes. This covers a chunk another
tab collected, and an image the composer kept in its history long after its blob was
collected. The desktop host additionally refreshes `touched_at` for every blob a written
document references and collects only blobs unreferenced and untouched for `BLOB_GRACE_MS`, so
repairs stay rare.
`persisted()` hands the draft store the encoded document (`setDocument`) rather than
a serialized string, so the store does not re-parse the full document to externalize
it. Both blob collectors (desktop SQL, browser IndexedDB) keep chunk ids alive. This
follows VS Code's rule that editor content lives in per-resource backups, not in the
state database.
