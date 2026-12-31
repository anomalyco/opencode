// The review's path helpers (kinds.ts): each changed file's and folder's change kind, and the
// depth-first order with folders before their sibling files that the change tree and the file
// arrows follow.

const kinds = {};

// Each changed file's kind (`add`, `del`, `mix`) and each folder's above it: one kind while all
// its files changed the same way, else `mix` (`reviewDiffKinds`).
kinds.of = function (files) {
    const out = {};
    for (const f of files) {
        const kind = f.status === "added" ? "add" : f.status === "deleted" ? "del" : "mix";
        out[f.path] = kind;
        const parts = f.path.split("/");
        let dir = "";
        for (let i = 0; i < parts.length - 1; i++) {
            dir = dir === "" ? parts[i] : `${dir}/${parts[i]}`;
            const was = out[dir];
            out[dir] = was == null || was === kind ? kind : "mix";
        }
    }
    return out;
};

// Without `mix`: a change tree marks only added and deleted files, every row being a change.
kinds.marks = function (all) {
    const out = {};
    for (const [path, kind] of Object.entries(all)) {
        if (kind !== "mix") {
            out[path] = kind;
        }
    }
    return out;
};

// Depth first, a folder's subfolders before its files, each by name (`sortReviewPaths`).
kinds.sorted = function (paths) {
    const nodes = new Map();
    for (const p of paths) {
        const parts = p.split("/");
        let path = "";
        for (let i = 0; i < parts.length; i++) {
            const name = parts[i];
            path = path === "" ? name : `${path}/${name}`;
            if (!nodes.has(path)) {
                nodes.set(path, { name, path, file: i === parts.length - 1 });
            }
        }
    }
    const children = new Map();
    for (const node of nodes.values()) {
        const slash = node.path.lastIndexOf("/");
        const parent = slash !== -1 ? node.path.slice(0, slash) : "";
        let list = children.get(parent);
        if (list === undefined) {
            list = [];
            children.set(parent, list);
        }
        list.push(node);
    }
    for (const list of children.values()) {
        list.sort((a, b) => {
            if (a.file !== b.file) {
                return a.file ? 1 : -1;
            }
            return a.name < b.name ? -1 : a.name > b.name ? 1 : 0;
        });
    }
    const out = [];
    function walk(parent) {
        const list = children.get(parent);
        if (!list) {
            return;
        }
        for (const node of list) {
            if (node.file) {
                out.push(node.path);
            } else {
                walk(node.path);
            }
        }
    }
    walk("");
    return out;
};

// The paths in `files`.
kinds.paths = function (files) {
    const out = [];
    for (const f of files) {
        out.push(f.path);
    }
    return out;
};

module.exports = kinds;
