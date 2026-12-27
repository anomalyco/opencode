// Serves a local office-engine package directory on http://127.0.0.1:47982 for Windows debug builds.
import { join, resolve } from "node:path";

const dir = resolve(process.argv[2] ?? join(import.meta.dir, "..", "target", "package"));
const port = Number(process.env.PORT ?? 47982);

const server = Bun.serve({
  hostname: "127.0.0.1",
  port,
  async fetch(req) {
    const pathname = decodeURIComponent(new URL(req.url).pathname).replace(/^\/+/, "");
    if (!pathname || pathname.includes("..") || pathname.includes("\\")) {
      return new Response("Not found", { status: 404 });
    }
    const file = Bun.file(join(dir, pathname));
    if (!(await file.exists())) {
      return new Response("Not found", { status: 404 });
    }
    return new Response(file);
  },
});

console.log(`Serving office-engine from ${dir} at http://127.0.0.1:${server.port}/index.json`);
