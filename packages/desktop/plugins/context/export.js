// Paged session JSON export over `Server.RequestAsync` (no child processes or SQLite reads).
// Keeps memory under the 64 MB plugin VM cap by omitting huge inline media past 6 MB,
// capping total output at 12 MB, and skipping `json.pretty()` above 1.5 MB.

const json = require("./json");

const SLUG_SEP = /[^a-z0-9_]+/g;
const SLUG_EDGE = /^-+|-+$/g;
const MAX_VM_BYTES = 12 * 1024 * 1024;
const STRIP_MEDIA_AT = 6 * 1024 * 1024;

function exportFilename(info, id) {
    const name = (info && typeof info === "object" && ((typeof info.title === "string" && info.title) || (typeof info.slug === "string" && info.slug))) || id;
    const clean = String(name).toLowerCase().replace(SLUG_SEP, "-").slice(0, 250).replace(SLUG_EDGE, "");
    return `${clean || id}.json`;
}

function startExport(env, sid, bump) {
    if (!sid) return;
    env.state.export = { kind: "exporting", sessionId: sid };
    bump(env);
    task.spawn(async () => {
        const I18n = env.I18n;
        const done = () => { env.state.export = { kind: "idle" }; bump(env); };
        const failed = (err) => { done(); env.Toast.Error(I18n.T("export.failed.title"), err || I18n.T("export.failed.description")); };
        const res = await env.Server.RequestAsync("GET", `/api/session/${sid}`, null, { timeout: 60 });
        if (!res.ok) return failed(res.error);
        const info = json.member(res.text, "data") || res.text;
        const messages = [];
        let totalLen = (info || "").length, strippedMedia = false, truncated = false, cursor = null;
        do {
            const path = cursor ? `/api/session/${sid}/message?limit=40&cursor=${env.Server.EncodeUri(cursor)}` : `/api/session/${sid}/message?limit=40&order=asc`;
            const p = await env.Server.RequestAsync("GET", path, null, { timeout: 60 });
            if (!p.ok) return failed(p.error);
            let txt = json.member(p.text, "data") || "[]";
            if (totalLen + txt.length > STRIP_MEDIA_AT) {
                txt = txt.replace(/"(data|uri)"\s*:\s*"[^"]{65536,}"/g, (m, k) => {
                    strippedMedia = true;
                    return `"${k}":"[omitted ${Math.round(m.length / 1024)} KB inline media]"`;
                });
            }
            for (const item of json.items(txt)) {
                if (totalLen + item.length > MAX_VM_BYTES) { truncated = true; cursor = null; break; }
                messages.push(item);
                totalLen += item.length + 1;
            }
            const nxt = p.json && p.json.cursor && p.json.cursor.next;
            if (truncated || totalLen >= MAX_VM_BYTES) { if (typeof nxt === "string") truncated = true; break; }
            cursor = typeof nxt === "string" ? nxt : null;
        } while (cursor !== null);
        const raw = `{"info":${info || "{}"},"messages":[${messages.join(",")}]}`;
        const name = exportFilename(res.json && (res.json.data || res.json), sid);
        const saved = await env.Workspace.SaveDownloadAsync(name, raw.length <= 1500000 ? json.pretty(raw) : raw);
        done();
        if (saved.error) return env.Toast.Error(I18n.T("export.failed.title"), saved.error);
        const notes = [];
        if (strippedMedia) notes.push(I18n.T("export.note.mediaOmitted"));
        if (truncated) notes.push(I18n.T("export.note.truncated"));
        env.Toast.Info(I18n.T("export.success.title"), notes.length ? I18n.T("export.success.withNotes", { filename: name, notes: notes.join(", ") }) : I18n.T("export.success.description", { filename: name }));
    });
}

module.exports = { startExport, exportFilename };
