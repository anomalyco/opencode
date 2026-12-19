// What's New after an update (`whats-new-machine.ts`, `whats-new.tsx`): at startup an unchanged
// version shows nothing; the first run, disabled release notes, and local/PR builds only remember
// the version (preserving any prior changelog tag); production builds load desktop highlights from
// `opencode.ai/changelog.json`, while `dev` channel builds (`0.0.0-dev-<run>`) load desktop
// highlights from `opencode.ai/update/api/dev/desktop/opencode` (aggregating skipped dev builds).

const whatsnew = {};

// Bounds the changelog request, so a stalled connection never opens a dialog mid-session.
whatsnew.TIMEOUT = 15;

whatsnew.CHANGELOG_URL = "https://opencode.ai/changelog.json";
whatsnew.DEV_FEED_URL = "https://opencode.ai/update/api/dev/desktop/opencode";

const DONE = Object.freeze({ status: "done" });

// Dev and prerelease build versions (such as `0.0.0-dev-<n>`, `0.0.0-pr-<n>`, `-dev`,
// `-alpha`, `-canary`, `-nightly`) are never listed in `opencode.ai/changelog.json`.
whatsnew.isDevVersion = function (version) {
    const v = normalize(version);
    if (!v) {
        return false;
    }
    const lower = v.toLowerCase();
    if (lower === "0.0.0" || lower.startsWith("0.0.0-") || lower.startsWith("0.0.0~")) {
        return true;
    }
    return /(?:^|[-.~+])(dev|alpha|canary|nightly)(?:$|[-.~+0-9])/.test(lower);
};

// Comparable `[run, attempt]` for published dev builds (`0.0.0-dev-<run>[.<attempt>]`), else `null`.
whatsnew.devRun = function (version) {
    const v = normalize(version);
    if (!v) {
        return null;
    }
    const match = /^0\.0\.0-dev-(\d+)(?:\.(\d+))?$/.exec(v);
    if (!match) {
        return null;
    }
    return [Number(match[1]), match[2] ? Number(match[2]) : 1];
};

whatsnew.isDevChannelBuild = function (channel, version) {
    return channel === "dev" && whatsnew.devRun(version) !== null;
};

whatsnew.init = function (input) {
    const version = trimmedString(input.version);
    const previousVersion = trimmedString(input.previousVersion);
    const previousTag = trimmedString(input.previousTag);
    if (!version || previousVersion === version) {
        return [DONE, []];
    }
    const devBuild = whatsnew.isDevChannelBuild(input.channel, version);
    if (!previousVersion || !input.enabled || (!devBuild && (input.channel === "dev" || whatsnew.isDevVersion(version)))) {
        return [DONE, [{ type: "mark-seen", version, tag: previousTag }]];
    }
    return [
        { status: "loading", version, previousTag },
        [
            {
                type: "load",
                source: devBuild ? "dev" : "latest",
                previousVersion,
                previousTag,
                version,
                timeout: whatsnew.TIMEOUT,
            },
        ],
    ];
};

whatsnew.transition = function (state, event) {
    if (state.status === "done") {
        return [state, []];
    }
    // A failed, abandoned, or not-yet-published load leaves the release unseen, so the next start
    // tries again.
    if (
        event.type === "load.failed" ||
        event.type === "load.timed-out" ||
        event.type === "disposed" ||
        (event.type === "loaded" && event.published === false)
    ) {
        return [DONE, [{ type: "abort-load" }]];
    }
    const tag = event.type === "loaded" ? text(event.tag) || state.previousTag || null : state.previousTag || null;
    const seen = [{ type: "abort-load" }, { type: "mark-seen", version: state.version, tag }];
    const content = event.type === "loaded" ? event.content : null;
    if (!content || !Array.isArray(content.highlights) || content.highlights.length === 0) {
        return [DONE, seen];
    }
    seen.push({ type: "open", content });
    return [DONE, seen];
};

// A trimmed, non-empty string (rejects non-strings such as numbers so startup state agrees with `init.js`).
function trimmedString(value) {
    if (typeof value !== "string") {
        return null;
    }
    const trimmed = value.trim();
    return trimmed === "" ? null : trimmed;
}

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

// Strips simple inline Markdown from `notes.features` text so plain `ui.text` reads cleanly.
function plainText(value) {
    const raw = text(value);
    if (!raw) {
        return null;
    }
    const clean = raw
        .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
        .replace(/\*\*([^*]+)\*\*/g, "$1")
        .replace(/__([^_]+)__/g, "$1")
        .replace(/`([^`]+)`/g, "$1")
        .trim();
    return clean === "" ? null : clean;
}

// Only allow explicit `https://` URLs with a non-empty host so untrusted changelog media can
// never resolve to local plugin files or authenticated requests against the active server.
function isHttpsUrl(value) {
    return /^https:\/\/[^\s/?#\\]+[^\s]*$/i.test(value);
}

function parseMedia(value, fallbackAlt) {
    if (value === null || typeof value !== "object") {
        return null;
    }
    let kind = text(value.type);
    const src = text(value.src) || text(value.url);
    kind = kind ? kind.toLowerCase() : null;
    if (!src || !isHttpsUrl(src) || (kind !== "image" && kind !== "video")) {
        return null;
    }
    return { type: kind, src, alt: text(value.alt) || fallbackAlt };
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
    return { title, description, media: parseMedia(item.media, title) };
}

// A `notes.features` entry applies to Desktop when its `areas` list includes Desktop or is empty
// (untagged top-level highlights such as cross-app releases).
function desktopArea(areas) {
    if (!Array.isArray(areas) || areas.length === 0) {
        return true;
    }
    for (const area of areas) {
        const label = text(area);
        if (label && label.toLowerCase().includes("desktop")) {
            return true;
        }
    }
    return false;
}

function noteHighlights(release) {
    const notes = release.notes !== null && typeof release.notes === "object" ? release.notes : null;
    const features = notes && Array.isArray(notes.features) ? notes.features : [];
    if (features.length === 0) {
        return [];
    }
    const rawMedia = notes && Array.isArray(notes.media) ? notes.media : [];
    const mediaList = [];
    for (const m of rawMedia) {
        const parsed = parseMedia(m, "");
        if (parsed) {
            mediaList.push(parsed);
        }
    }
    const items = [];
    for (const feature of features) {
        if (feature === null || typeof feature !== "object" || !desktopArea(feature.areas)) {
            continue;
        }
        const title = plainText(feature.title);
        if (!title) {
            continue;
        }
        const description =
            plainText(feature.body) || plainText(feature.description) || plainText(feature.shortDescription) || "";
        let media = parseMedia(feature.media, title);
        if (!media && mediaList.length > 0) {
            const titleLower = title.toLowerCase();
            for (const candidate of mediaList) {
                if (candidate.alt && candidate.alt.toLowerCase().includes(titleLower)) {
                    media = { type: candidate.type, src: candidate.src, alt: candidate.alt };
                    break;
                }
            }
        }
        items.push({ title, description, media });
    }
    if (items.length === 1 && !items[0].media && mediaList.length === 1) {
        const only = mediaList[0];
        items[0].media = { type: only.type, src: only.src, alt: only.alt || items[0].title };
    }
    return items;
}

function normalize(value) {
    const v = text(value);
    if (!v) {
        return null;
    }
    return v.startsWith("v") || v.startsWith("V") ? v.slice(1) : v;
}

// The desktop highlights of the releases from `current` back to `previous` (or `previousTag`),
// at most 5, each once, together with the newest tag covered and whether `current` is published in
// the changelog. Dev builds never match `opencode.ai/changelog.json` and return no highlights.
// When `current` is not found in the changelog, `published` is `false` so the caller leaves the
// release unseen and retries on the next launch instead of showing another release's notes. When
// `current` matches but neither `previous` nor `previousTag` is in the changelog (e.g., moving from
// a dev build without a prior production tag), only `current`'s own release is included.
whatsnew.resolve = function (changelog, current, previous, previousTag) {
    if (whatsnew.isDevVersion(current)) {
        return { highlights: [], tag: text(previousTag), published: false };
    }
    const releases =
        changelog !== null && typeof changelog === "object" && Array.isArray(changelog.releases)
            ? changelog.releases
            : changelog;
    if (!Array.isArray(releases)) {
        return { highlights: [], tag: text(previousTag), published: false };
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
            highlights: items.length > 0 ? items : noteHighlights(release),
        });
    }
    const now = normalize(current);
    const before = normalize(previous);
    const beforeTag = normalize(previousTag);
    let start = -1;
    for (let i = 0; i < list.length; i++) {
        if (now && normalize(list[i].tag) === now) {
            start = i;
            break;
        }
    }
    if (start === -1) {
        return { highlights: [], tag: text(previousTag), published: false };
    }
    let finish = list.length;
    let matchedPrevious = false;
    let matchedPreviousTag = false;
    for (let i = 0; i < list.length; i++) {
        if (before && normalize(list[i].tag) === before) {
            finish = i < start ? start : i;
            matchedPrevious = true;
            break;
        }
    }
    if (!matchedPrevious && beforeTag) {
        for (let i = 0; i < list.length; i++) {
            if (normalize(list[i].tag) === beforeTag) {
                finish = i < start ? start : i;
                matchedPreviousTag = true;
                break;
            }
        }
    }
    if (!matchedPrevious && !matchedPreviousTag) {
        finish = start + 1;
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
    const latestTag = list[start].tag || text(previousTag);
    return { highlights: out, tag: latestTag, published: true };
};

function devHighlights(items) {
    if (!Array.isArray(items)) {
        return [];
    }
    const out = [];
    for (const item of items) {
        if (item === null || typeof item !== "object") {
            continue;
        }
        const title = plainText(item.title);
        const description = plainText(item.description) || plainText(item.body);
        if (title && description) {
            out.push({ title, description, media: null });
        }
    }
    return out;
}

// Desktop highlights across `0.0.0-dev-<run>` builds from `current` back to `previous`, at most 5,
// read from `opencode.ai/update/api/dev/desktop/opencode` (`metadata.highlights` + `metadata.history`).
// Preserves `previousTag` so any saved stable tag remains intact. If `current` aged past the rolling
// 8-build history window (feed.version > current), returns `published: true` with empty highlights
// so the version marks seen once instead of re-fetching on every launch.
whatsnew.resolveDev = function (feed, current, previous, previousTag) {
    const curRun = whatsnew.devRun(current);
    if (!curRun) {
        return { highlights: [], tag: text(previousTag), published: true };
    }
    if (
        feed === null ||
        typeof feed !== "object" ||
        text(feed.channel) !== "dev" ||
        text(feed.name) !== "desktop" ||
        typeof feed.version !== "string" ||
        feed.metadata === null ||
        typeof feed.metadata !== "object"
    ) {
        return { highlights: [], tag: text(previousTag), published: false };
    }
    const list = [{ version: text(feed.version), highlights: devHighlights(feed.metadata.highlights) }];
    const history = Array.isArray(feed.metadata.history) ? feed.metadata.history : [];
    for (const entry of history) {
        if (entry !== null && typeof entry === "object" && text(entry.version)) {
            list.push({ version: text(entry.version), highlights: devHighlights(entry.highlights) });
        }
    }
    const now = normalize(current);
    const before = normalize(previous);
    let start = -1;
    for (let i = 0; i < list.length; i++) {
        if (now && normalize(list[i].version) === now) {
            start = i;
            break;
        }
    }
    if (start === -1) {
        // Distinguish a stale cached feed (feed.version older than current -> retry next launch)
        // from a build that genuinely aged past the 8-build history window (-> mark seen once).
        const topRun = whatsnew.devRun(feed.version);
        const stale = !topRun || topRun[0] < curRun[0] || (topRun[0] === curRun[0] && topRun[1] < curRun[1]);
        return { highlights: [], tag: text(previousTag), published: !stale };
    }
    let finish = -1;
    for (let i = 0; i < list.length; i++) {
        if (before && normalize(list[i].version) === before) {
            finish = i <= start ? start : i;
            break;
        }
    }
    if (finish === -1) {
        const prevRun = whatsnew.devRun(previous);
        if (!prevRun) {
            finish = start + 1;
        } else if (prevRun[0] > curRun[0] || (prevRun[0] === curRun[0] && prevRun[1] >= curRun[1])) {
            finish = start;
        } else {
            finish = list.length;
        }
    }
    const seen = new Set();
    const out = [];
    for (let i = start; i < finish; i++) {
        for (const h of list[i].highlights) {
            const key = `${h.title}\n${h.description}`;
            if (!seen.has(key) && out.length < 5) {
                seen.add(key);
                out.push(h);
            }
        }
    }
    return { highlights: out, tag: text(previousTag), published: true };
};

whatsnew.highlights = function (changelog, current, previous, previousTag) {
    return whatsnew.resolve(changelog, current, previous, previousTag).highlights;
};

module.exports = whatsnew;
