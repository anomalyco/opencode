#!/usr/bin/env node
// 5-second zero-dependency scaffolder for OpenCode (Rune) PsychoScript plugins.
// Runs on Bun or Node.js >= 18.
//
// Usage:
//   bun scripts/new-plugin.mjs <name> [--ts|--tsx|--js] [--dir <parent-dir>] [--force]

import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const DTS_SOURCE = join(REPO_ROOT, "plugins", "opencode.d.ts");
const TYPES_SOURCE = join(REPO_ROOT, "plugins", "types");
const SCHEMA_SOURCE = join(REPO_ROOT, "plugins", "plugin.schema.json");
const CONTRACT_JSON = join(REPO_ROOT, "crates", "opencode-plugin-spec", "contract.json");
const BUILTINS_DIR = join(REPO_ROOT, "plugins");

function readContractVersion() {
  if (!existsSync(CONTRACT_JSON)) {
    throw new Error(`missing contract specification at ${CONTRACT_JSON}`);
  }
  const spec = JSON.parse(readFileSync(CONTRACT_JSON, "utf8"));
  if (!spec || typeof spec.contract !== "string" || !spec.contract.trim()) {
    throw new Error(`invalid "contract" version in ${CONTRACT_JSON}`);
  }
  return spec.contract.trim();
}

function listBuiltinIds() {
  const ids = new Set();
  if (!existsSync(BUILTINS_DIR)) {
    return ids;
  }
  for (const entry of readdirSync(BUILTINS_DIR, { withFileTypes: true })) {
    if (!entry.isDirectory()) {
      continue;
    }
    const manifestPath = join(BUILTINS_DIR, entry.name, "plugin.toml");
    if (!existsSync(manifestPath)) {
      continue;
    }
    const raw = readFileSync(manifestPath, "utf8");
    const m = raw.match(/^\s*id\s*=\s*"([^"]+)"/m);
    ids.add(m ? m[1] : entry.name);
  }
  return ids;
}

function usage() {
  return [
    "Usage:",
    "  bun scripts/new-plugin.mjs <name> [--ts|--tsx|--js] [--dir <parent-dir>] [--force]",
    "",
    "Options:",
    "  --ts                 Generate a TypeScript plugin (init.ts, default)",
    "  --tsx                Generate a zero-build TypeScript + JSX plugin (init.tsx)",
    "  --js                 Generate a JavaScript plugin (init.js)",
    "  --dir <parent-dir>   Parent directory to create <name>/ in (default: ./local-plugins)",
    "  --force              Overwrite an existing plugin directory or shadow a built-in plugin id",
    "  -h, --help           Show this help message",
    "",
    "Examples:",
    "  bun scripts/new-plugin.mjs hello-demo",
    "  bun scripts/new-plugin.mjs hello-demo --tsx --dir ./my-plugins",
    "  bun scripts/new-plugin.mjs hello-demo --ts --dir ./my-plugins",
    "  bun scripts/new-plugin.mjs quick-note --js",
  ].join("\n");
}

function parseArgs(argv) {
  let name = null;
  let lang = "ts";
  let dir = resolve(process.cwd(), "local-plugins");
  let force = false;
  let help = false;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "-h" || arg === "--help") {
      help = true;
    } else if (arg === "--ts") {
      lang = "ts";
    } else if (arg === "--tsx") {
      lang = "tsx";
    } else if (arg === "--js") {
      lang = "js";
    } else if (arg === "--force") {
      force = true;
    } else if (arg === "--dir") {
      const next = argv[++i];
      if (!next || next.startsWith("-")) {
        throw new Error("missing value for --dir");
      }
      dir = resolve(next);
    } else if (arg.startsWith("--dir=")) {
      const val = arg.slice("--dir=".length);
      if (!val || val.startsWith("-")) {
        throw new Error("missing value for --dir");
      }
      dir = resolve(val);
    } else if (arg.startsWith("-")) {
      throw new Error(`unknown option: ${arg}`);
    } else if (name === null) {
      name = arg;
    } else {
      throw new Error(`unexpected argument: ${arg}`);
    }
  }

  return { name, lang, dir, force, help };
}

function validateId(id) {
  if (!id) {
    throw new Error("missing plugin <name>");
  }
  if (id.length > 64) {
    throw new Error(`plugin id "${id}" exceeds 64 characters`);
  }
  if (!/^[a-z][a-z0-9-]*$/.test(id) || id.endsWith("-") || id.includes("--")) {
    throw new Error(
      `plugin id "${id}" must be lowercase kebab-case (^[a-z][a-z0-9-]*$, no trailing or repeated hyphens)`,
    );
  }
}

function toTitle(id) {
  return id
    .split("-")
    .map((part) => part[0].toUpperCase() + part.slice(1))
    .join(" ");
}

function writeUtf8Lf(filePath, content) {
  const normalized = content.replace(/\r\n/g, "\n");
  writeFileSync(filePath, normalized.endsWith("\n") ? normalized : `${normalized}\n`, "utf8");
}

function installedSchemaSupportsContract(schemaPath, required) {
  try {
    const raw = readFileSync(schemaPath, "utf8");
    const parsed = JSON.parse(raw);
    const pat = parsed?.properties?.contract?.pattern ?? "";
    const enumVals = parsed?.properties?.contract?.enum;
    if (Array.isArray(enumVals) && !enumVals.includes(required)) return false;
    if (pat && !new RegExp(pat).test(required)) return false;
    const dtsPath = join(dirname(schemaPath), "opencode.d.ts");
    if (!existsSync(dtsPath)) return false;
    const dtsHead = readFileSync(dtsPath, "utf8").slice(0, 512);
    const m = dtsHead.match(/contract\s+(\d+)\.(\d+)/i);
    if (!m) return false;
    const [reqMaj, reqMin] = required.split(".").map(Number);
    return Number(m[1]) === reqMaj && Number(m[2]) >= reqMin;
  } catch {
    return false;
  }
}

function findInstalledGuiTypes(startDir, contractVersion) {
  let cur = resolve(startDir);
  while (true) {
    const candidate = join(cur, "node_modules", "@opencode", "plugin", "gui-experimental", "plugin.schema.json");
    if (existsSync(candidate) && installedSchemaSupportsContract(candidate, contractVersion)) return candidate;
    const parent = dirname(cur);
    if (parent === cur) return null;
    cur = parent;
  }
}

function makeManifest(id, title, entry, contractVersion, schemaRef) {
  return [
    `#:schema ${schemaRef}`,
    `id = ${JSON.stringify(id)}`,
    `name = ${JSON.stringify(title)}`,
    `version = "0.1.0"`,
    `description = ${JSON.stringify(`${title} plugin for OpenCode (Rune)`)}`,
    `contract = ${JSON.stringify(contractVersion)}`,
    `entry = ${JSON.stringify(entry)}`,
    `capabilities = []`,
  ].join("\n");
}

function makeInitTs(id, title) {
  return `import plugin from "@opencode/plugin";
import ui from "@opencode/ui";

interface PluginState {
  clicks: number;
  status: string;
}

export default plugin.defineWindow((ctx) => {
  const { Layout, Toast } = ctx.services;
  const changed = ctx.CreateSignal();
  const state: PluginState = {
    clicks: 0,
    status: "Ready",
  };

  let resetTimer: number | null = null;

  // Clean up pending timers automatically on hot reload or teardown.
  task.signal.addEventListener(
    "abort",
    () => {
      if (resetTimer !== null) {
        clearTimeout(resetTimer);
        resetTimer = null;
      }
    },
    { once: true },
  );

  function triggerPing(): void {
    state.clicks += 1;
    state.status = "Working…";
    changed.Fire();

    if (resetTimer !== null) {
      clearTimeout(resetTimer);
    }
    resetTimer = setTimeout(() => {
      resetTimer = null;
      if (task.signal.aborted) {
        return;
      }
      state.status = "Ready";
      changed.Fire();
      Toast.Success(${JSON.stringify(title)}, \`Completed ping #\${state.clicks}\`);
    }, 350);
  }

  ctx.AddCommand({
    id: "open",
    title: ${JSON.stringify(`Open ${title}`)},
    description: ${JSON.stringify(`Opens the ${title} panel and shows a toast`)},
    group: ${JSON.stringify(title)},
    requiresSession: true,
    run: () => {
      Layout.OpenPanel("main");
      Toast.Info(${JSON.stringify(title)}, "Panel opened");
    },
  });

  ctx.AddPanel({
    id: "main",
    title: ${JSON.stringify(title)},
    description: ${JSON.stringify(`Starter panel for ${id}`)},
    icon: "code",
    render: (view) => {
      return view.Memo(
        "panel-body",
        \`\${state.clicks}:\${state.status}\`,
        () =>
          ui.col({ w: "full", h: "full", pad: 16, gap: 12 }, [
            ui.text(${JSON.stringify(title)}, {
              size: 16,
              weight: "semibold",
              color: "text-strong",
            }),
            ui.rich(
              [
                "Plugin ",
                { text: ${JSON.stringify(id)}, mono: true, color: "text-interactive" },
                " is running on contract ",
                { text: ctx.contract, bold: true, mono: true },
                ". Status: ",
                {
                  text: state.status,
                  bold: true,
                  color: state.status === "Ready" ? "status-success" : "status-warning",
                },
                ".",
              ],
              { size: 13, lineHeight: 20, color: "text-base", wrap: true },
            ),
            ui.row({ gap: 8, align: "center" }, [
              ui.button({
                key: "${id}-ping",
                text: \`Run ping (\${state.clicks})\`,
                variant: "contrast",
                onPress: () => {
                  triggerPing();
                },
              }),
              ui.button({
                key: "${id}-log",
                text: "Log status",
                variant: "ghost",
                onPress: () => {
                  console.log(\`[${id}] clicks=\${state.clicks} status=\${state.status}\`);
                  Toast.Info(${JSON.stringify(title)}, "Logged status to Plugin Inspector");
                },
              }),
            ]),
          ]),
      );
    },
  });

  console.log(\`[${id}] loaded on contract \${ctx.contract}\`);
});
`;
}

function makeInitJs(id, title) {
  return `const plugin = require("@opencode/plugin");
const ui = require("@opencode/ui");

module.exports = plugin.defineWindow((ctx) => {
  const { Layout, Toast } = ctx.services;
  const changed = ctx.CreateSignal();
  const state = {
    clicks: 0,
    status: "Ready",
  };

  /** @type {number | null} */
  let resetTimer = null;

  // Clean up pending timers automatically on hot reload or teardown.
  task.signal.addEventListener(
    "abort",
    () => {
      if (resetTimer !== null) {
        clearTimeout(resetTimer);
        resetTimer = null;
      }
    },
    { once: true },
  );

  function triggerPing() {
    state.clicks += 1;
    state.status = "Working…";
    changed.Fire();

    if (resetTimer !== null) {
      clearTimeout(resetTimer);
    }
    resetTimer = setTimeout(() => {
      resetTimer = null;
      if (task.signal.aborted) {
        return;
      }
      state.status = "Ready";
      changed.Fire();
      Toast.Success(${JSON.stringify(title)}, \`Completed ping #\${state.clicks}\`);
    }, 350);
  }

  ctx.AddCommand({
    id: "open",
    title: ${JSON.stringify(`Open ${title}`)},
    description: ${JSON.stringify(`Opens the ${title} panel and shows a toast`)},
    group: ${JSON.stringify(title)},
    requiresSession: true,
    run: () => {
      Layout.OpenPanel("main");
      Toast.Info(${JSON.stringify(title)}, "Panel opened");
    },
  });

  ctx.AddPanel({
    id: "main",
    title: ${JSON.stringify(title)},
    description: ${JSON.stringify(`Starter panel for ${id}`)},
    icon: "code",
    render: (view) => {
      return view.Memo(
        "panel-body",
        \`\${state.clicks}:\${state.status}\`,
        () =>
          ui.col({ w: "full", h: "full", pad: 16, gap: 12 }, [
            ui.text(${JSON.stringify(title)}, {
              size: 16,
              weight: "semibold",
              color: "text-strong",
            }),
            ui.rich(
              [
                "Plugin ",
                { text: ${JSON.stringify(id)}, mono: true, color: "text-interactive" },
                " is running on contract ",
                { text: ctx.contract, bold: true, mono: true },
                ". Status: ",
                {
                  text: state.status,
                  bold: true,
                  color: state.status === "Ready" ? "status-success" : "status-warning",
                },
                ".",
              ],
              { size: 13, lineHeight: 20, color: "text-base", wrap: true },
            ),
            ui.row({ gap: 8, align: "center" }, [
              ui.button({
                key: "${id}-ping",
                text: \`Run ping (\${state.clicks})\`,
                variant: "contrast",
                onPress: () => {
                  triggerPing();
                },
              }),
              ui.button({
                key: "${id}-log",
                text: "Log status",
                variant: "ghost",
                onPress: () => {
                  console.log(\`[${id}] clicks=\${state.clicks} status=\${state.status}\`);
                  Toast.Info(${JSON.stringify(title)}, "Logged status to Plugin Inspector");
                },
              }),
            ]),
          ]),
      );
    },
  });

  console.log(\`[${id}] loaded on contract \${ctx.contract}\`);
});
`;
}

function makeInitTsx(id, title) {
  return `import plugin from "@opencode/plugin";

interface PluginState {
  clicks: number;
  status: "Ready" | "Working…";
}

interface StatBadgeProps {
  label: string;
  value: string;
  tone?: Tone;
}

function StatBadge({ label, value, tone = "accent" }: StatBadgeProps): UiNode {
  const accent: Color =
    tone === "success"
      ? "status-success"
      : tone === "warning"
        ? "status-warning"
        : tone === "danger"
          ? "status-danger"
          : "text-interactive";
  return (
    <row
      px={8}
      py={4}
      gap={6}
      radius={6}
      align="center"
      fill="surface-1"
      border="border-weak"
      borderWidth={1}
    >
      <text size={11} color="text-weak">
        {label}
      </text>
      <text size={11} weight="semibold" mono color={accent}>
        {value}
      </text>
    </row>
  );
}

export default plugin.defineWindow((ctx) => {
  const { Layout, Toast } = ctx.services;
  const changed = ctx.CreateSignal();
  const state: PluginState = {
    clicks: 0,
    status: "Ready",
  };

  let resetTimer: number | null = null;

  // Clean up pending timers automatically on hot reload or teardown.
  task.signal.addEventListener(
    "abort",
    () => {
      if (resetTimer !== null) {
        clearTimeout(resetTimer);
        resetTimer = null;
      }
    },
    { once: true },
  );

  function triggerPing(): void {
    state.clicks += 1;
    state.status = "Working…";
    changed.Fire();

    if (resetTimer !== null) {
      clearTimeout(resetTimer);
    }
    resetTimer = setTimeout(() => {
      resetTimer = null;
      if (task.signal.aborted) {
        return;
      }
      state.status = "Ready";
      changed.Fire();
      Toast.Success(${JSON.stringify(title)}, \`Completed ping #\${state.clicks}\`);
    }, 350);
  }

  ctx.AddCommand({
    id: "open",
    title: ${JSON.stringify(`Open ${title}`)},
    description: ${JSON.stringify(`Opens the ${title} panel and shows a toast`)},
    group: ${JSON.stringify(title)},
    requiresSession: true,
    run: () => {
      Layout.OpenPanel("main");
      Toast.Info(${JSON.stringify(title)}, "Panel opened");
    },
  });

  ctx.AddPanel({
    id: "main",
    title: ${JSON.stringify(title)},
    description: ${JSON.stringify(`Starter TSX panel for ${id}`)},
    icon: "code",
    render: (view) =>
      view.Memo("panel-body", \`\${state.clicks}:\${state.status}\`, () => (
        <col w="full" h="full" pad={16} gap={12}>
          <row gap={8} align="center">
            <icon size={16} color="text-interactive">
              code
            </icon>
            <text size={16} weight="semibold" color="text-strong">
              ${title}
            </text>
          </row>
          <row gap={8} align="center">
            <StatBadge label="Contract" value={ctx.contract} />
            <StatBadge
              label="Status"
              value={state.status}
              tone={state.status === "Ready" ? "success" : "warning"}
            />
            <StatBadge label="Pings" value={String(state.clicks)} />
          </row>
          <rich size={13} lineHeight={20} color="text-base" wrap>
            {"Plugin "}
            {{ text: ${JSON.stringify(id)}, mono: true, color: "text-interactive" }}
            {" renders native zero-build JSX directly into Rune elements."}
          </rich>
          <row gap={8} align="center">
            <button
              key="${id}-ping"
              text={\`Run ping (\${state.clicks})\`}
              variant="contrast"
              onPress={() => {
                triggerPing();
              }}
            />
            <button
              key="${id}-log"
              text="Log status"
              variant="ghost"
              onPress={() => {
                console.log(\`[${id}] clicks=\${state.clicks} status=\${state.status}\`);
                Toast.Info(${JSON.stringify(title)}, "Logged status to Plugin Inspector");
              }}
            />
          </row>
        </col>
      )),
  });

  console.log(\`[${id}] loaded TSX plugin on contract \${ctx.contract}\`);
});
`;
}

function makeTsconfig(lang, usePackageExtends) {
  if (usePackageExtends) {
    return JSON.stringify({ extends: "@opencode/plugin/gui-experimental/tsconfig.json" }, null, 2);
  }
  const isJs = lang === "js";
  const compilerOptions = {
    target: "ES2021",
    module: "Preserve",
    moduleResolution: "Bundler",
    jsx: "react",
    jsxFactory: "__rune_jsx",
    jsxFragmentFactory: "__rune_frag",
    strict: true,
    noEmit: true,
    esModuleInterop: true,
    allowJs: true,
    checkJs: true,
    lib: ["ES2023"],
    types: [],
    paths: {
      "@opencode/plugin": ["./types/plugin.d.ts"],
      "@opencode/ui": ["./types/ui.d.ts"],
      "@rune/ui": ["./types/ui.d.ts"],
    },
  };
  const include = isJs
    ? ["./opencode.d.ts", "./**/*.js", "./**/*.jsx"]
    : ["./opencode.d.ts", "./**/*.ts", "./**/*.tsx"];
  return JSON.stringify({ compilerOptions, include }, null, 2);
}

function quoteShellPath(p) {
  if (/^[A-Za-z0-9_./:\\-]+$/.test(p)) {
    return p;
  }
  if (process.platform === "win32") {
    return `"${p.replace(/"/g, '""')}"`;
  }
  return `'${p.replace(/'/g, "'\\''")}'`;
}

function main() {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
  } catch (err) {
    console.error(`error: ${err.message}\n`);
    console.error(usage());
    process.exit(1);
  }

  if (opts.help) {
    console.log(usage());
    process.exit(0);
  }

  try {
    validateId(opts.name);
  } catch (err) {
    console.error(`error: ${err.message}\n`);
    console.error(usage());
    process.exit(1);
  }

  let contractVersion;
  try {
    contractVersion = readContractVersion();
  } catch (err) {
    console.error(`error: ${err.message}`);
    process.exit(1);
  }

  const builtins = listBuiltinIds();
  if (builtins.has(opts.name) && !opts.force) {
    console.error(
      `error: plugin id "${opts.name}" shadows a built-in plugin in plugins/${opts.name}/plugin.toml.`,
    );
    console.error("Choose a different id or pass --force if you intentionally want to override it.");
    process.exit(1);
  }

  if (!existsSync(DTS_SOURCE)) {
    console.error(`error: missing ambient types at ${DTS_SOURCE}`);
    process.exit(1);
  }

  const targetDir = join(opts.dir, opts.name);
  if (existsSync(targetDir)) {
    if (!opts.force) {
      console.error(`error: directory already exists: ${targetDir}`);
      console.error("Pass --force to overwrite it.");
      process.exit(1);
    }
    if (!statSync(targetDir).isDirectory()) {
      console.error(`error: target path exists and is not a directory: ${targetDir}`);
      process.exit(1);
    }
  }

  const entry = opts.lang === "tsx" ? "init.tsx" : opts.lang === "ts" ? "init.ts" : "init.js";
  const title = toTitle(opts.name);

  mkdirSync(targetDir, { recursive: true });
  for (const stale of ["init.ts", "init.tsx", "init.js", "init.jsx"]) {
    if (stale !== entry) {
      rmSync(join(targetDir, stale), { force: true });
    }
  }
  const installedSchema = findInstalledGuiTypes(targetDir, contractVersion);
  const usePackage = installedSchema !== null;
  const schemaRef = usePackage ? relative(targetDir, installedSchema).replace(/\\/g, "/") : "./plugin.schema.json";
  writeUtf8Lf(join(targetDir, "plugin.toml"), makeManifest(opts.name, title, entry, contractVersion, schemaRef));
  writeUtf8Lf(
    join(targetDir, entry),
    opts.lang === "tsx"
      ? makeInitTsx(opts.name, title)
      : opts.lang === "ts"
        ? makeInitTs(opts.name, title)
        : makeInitJs(opts.name, title),
  );
  writeUtf8Lf(join(targetDir, "tsconfig.json"), makeTsconfig(opts.lang, usePackage));
  if (!usePackage) {
    copyFileSync(DTS_SOURCE, join(targetDir, "opencode.d.ts"));
    if (existsSync(SCHEMA_SOURCE)) copyFileSync(SCHEMA_SOURCE, join(targetDir, "plugin.schema.json"));
    if (existsSync(TYPES_SOURCE)) {
      mkdirSync(join(targetDir, "types"), { recursive: true });
      for (const f of readdirSync(TYPES_SOURCE)) {
        if (f.endsWith(".d.ts")) copyFileSync(join(TYPES_SOURCE, f), join(targetDir, "types", f));
      }
    }
  }

  console.log(`Created OpenCode plugin "${opts.name}" (${opts.lang.toUpperCase()}) in ${targetDir}`);
  console.log("");
  console.log("Files:");
  console.log(`  - ${join(targetDir, "plugin.toml")}`);
  console.log(`  - ${join(targetDir, entry)}`);
  console.log(`  - ${join(targetDir, "tsconfig.json")}`);
  console.log(`  - ${join(targetDir, "opencode.d.ts")}`);
  console.log("");
  console.log("Next:");
  console.log(`  opencode-desktop --plugin-dir ${quoteShellPath(targetDir)} --plugin-hot`);
}

main();
