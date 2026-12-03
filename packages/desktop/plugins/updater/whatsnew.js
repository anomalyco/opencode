// What's New after an update (`whats-new-machine.ts`, `whats-new.tsx`): at startup an unchanged
// version shows nothing; the first run and disabled release notes only remember the version;
// otherwise the channel's notes load: on beta those the build carries since the commit seen last,
// elsewhere the changelog's desktop highlights since the version seen last. It only moves
// forward, so results match on the phase.

const whatsnew = {};

// Bounds the changelog request, so a stalled connection never opens a dialog mid-session.
whatsnew.TIMEOUT = 15;

whatsnew.CHANGELOG_URL = "https://opencode.ai/changelog.json";

const DONE = Object.freeze({ status: "done" });

whatsnew.init = function (input) {
    const version = input.version;
    if (!version || input.previousVersion === version) {
        return [DONE, []];
    }
    if (!input.previousVersion || !input.enabled) {
        return [DONE, [{ type: "mark-seen", version }]];
    }
    return [
        { status: "loading", version },
        [{ type: "load", previousVersion: input.previousVersion, version, timeout: whatsnew.TIMEOUT }],
    ];
};

whatsnew.transition = function (state, event) {
    if (state.status === "done") {
        return [state, []];
    }
    // A failed or abandoned load leaves the release unseen, so the next start tries again.
    if (event.type === "load.failed" || event.type === "load.timed-out" || event.type === "disposed") {
        return [DONE, [{ type: "abort-load" }]];
    }
    const seen = [{ type: "abort-load" }, { type: "mark-seen", version: state.version }];
    const content = event.type === "loaded" ? event.content : null;
    if (!content || !Array.isArray(content.highlights) || content.highlights.length === 0) {
        return [DONE, seen];
    }
    seen.push({ type: "open", content });
    return [DONE, seen];
};

// A trimmed, non-empty string, or a number written out.
function text(value) {
    if (typeof value === "number") {
        return String(value);
    }
    if (typeof value !== "string") {
        return null;
    }
    const trimmed = value.trim();
    return trimmed === "" ? null : trimmed;
}

function highlight(item) {
    if (item === null || typeof item !== "object") {
        return null;
    }
    const title = text(item.title);
    const description = text(item.description) || text(item.shortDescription);
    if (!title || !description) {
        return null;
    }
    const media = item.media !== null && typeof item.media === "object" ? item.media : null;
    let kind = media ? text(media.type) : null;
    const src = media ? text(media.src) || text(media.url) : null;
    kind = kind ? kind.toLowerCase() : null;
    const shown =
        src && (kind === "image" || kind === "video")
            ? { type: kind, src, alt: title }
            : null;
    return { title, description, media: shown };
}

function normalize(value) {
    const v = text(value);
    if (!v) {
        return null;
    }
    return v.startsWith("v") || v.startsWith("V") ? v.slice(1) : v;
}

// The desktop highlights of the releases from `current` back to `previous`, at most 5, each once.
whatsnew.highlights = function (changelog, current, previous) {
    const releases =
        changelog !== null && typeof changelog === "object" && Array.isArray(changelog.releases)
            ? changelog.releases
            : changelog;
    if (!Array.isArray(releases)) {
        return [];
    }
    const list = [];
    for (const release of releases) {
        if (release === null || typeof release !== "object") {
            continue;
        }
        const items = [];
        const groups = Array.isArray(release.highlights) ? release.highlights : [];
        for (const group of groups) {
            const source = group !== null && typeof group === "object" ? text(group.source) : null;
            if (!source || !source.toLowerCase().includes("desktop")) {
                continue;
            }
            if (Array.isArray(group.items)) {
                for (const item of group.items) {
                    const h = highlight(item);
                    if (h) {
                        items.push(h);
                    }
                }
            } else {
                const h = highlight(group);
                if (h) {
                    items.push(h);
                }
            }
        }
        list.push({
            tag: text(release.tag) || text(release.tag_name) || text(release.name),
            highlights: items,
        });
    }
    const now = normalize(current);
    const before = normalize(previous);
    let start = 0;
    for (let i = 0; i < list.length; i++) {
        if (now && normalize(list[i].tag) === now) {
            start = i;
            break;
        }
    }
    let finish = list.length;
    for (let i = start; i < list.length; i++) {
        if (before && normalize(list[i].tag) === before) {
            finish = i;
            break;
        }
    }
    const seen = new Set();
    const out = [];
    for (let i = start; i < finish; i++) {
        for (const h of list[i].highlights) {
            const key = `${h.title}\n${h.description}\n${h.media ? h.media.type : ""}\n${h.media ? h.media.src : ""}`;
            if (!seen.has(key) && out.length < 5) {
                seen.add(key);
                out.push(h);
            }
        }
    }
    return out;
};

module.exports = whatsnew;
