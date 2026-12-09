import { DEV_SERVER_STARTUP_GUIDANCE } from '@codebuff/common/constants/dev-server-guidance'

/** Standing Sites guidance shared by Desktop and Cloud harnesses, never per-step injection. */
export function sitesGuidance(
  mode: 'plan' | 'build',
  runtime: 'desktop' | 'cloud' = 'desktop',
  options: { cloudBrowserAvailable?: boolean } = {},
): string {
  if (mode === 'plan')
    return `# Sites
Use sites_list and sites_inspect to see sites and whether each environment is published. A saved URL or deploy time does not mean it is published. Do not provision, deploy, or change secrets in plan mode.`
  const preview = runtime === 'cloud' ? 'cloud_show_dev_server' : 'register_preview'
  return `# Sites

Sites hosts a website on Cloudflare, with D1/R2 storage, realtime rooms and Sign in with Freebuff. Use it when the user asks for hosting. For other services (email, payments, AI, analytics), still use gravity_index if you have it.

## Rules
- Keep the site ID in the workspace, never in .freebuff/project-id.
- Check existing sites before you create one. Deploy to preview first. Production needs the user's OK. Preview URLs are public too.
- Published status is per environment: read it with sites_list or sites_inspect. A saved URL, deploy time or receipt does not prove it.
- To take a site offline, call sites_set_published with published=false. This keeps its data, secrets and URL. Never delete data for this.
- At most 20 sites can be published. A site counts if either environment is published.
- A running or unknown first deploy holds a slot. Check its receipt. To retry, reuse its requestId; do not switch environments.

## Preview
${runtime === 'cloud' ? 'Start a dev server on 0.0.0.0, then call cloud_show_dev_server with its port.' : 'Show the running dev server with register_preview (a loopback URL and the server PID) before any deploy. Reuse a running server.'} A dev-server preview is not a deploy and does not prove the site runs on Workers.
${runtime === 'desktop' ? `\n${DEV_SERVER_STARTUP_GUIDANCE}\n` : ''}
## What runs
- Prebuilt Worker fetch handlers (ES modules, optional WASM) and static assets. Static sites and Vite/React/Vue/Svelte work with a Worker that serves env.ASSETS.fetch(request). Hono works.
- Not supported: building on the server, npm, Node or Bun servers, containers, Python, native addons, a persistent filesystem, daemons.
- Next.js: call sites_prepare_next, then pass its manifestPath to sites_deploy. Do not upload a plain .next build or run OpenNext deploy. Do not bypass its version checks.

## Storage
sites_add_storage adds D1 (SQL, env.DB) or R2 (files, env.FILES), separate for preview and production. Use them only on the server, with bound SQL parameters. Create the schema in server code and test it with local Wrangler first. Deploy after you add storage. Data in memory is lost.

## Realtime
For live or multiplayer features, call sites_prepare_realtime and follow the README it returns. Add realtime:true to the manifest (Next.js: to sites_prepare_next). The ticket route must check the user with @freebuff/auth and room membership; the server sets permissions. Realtime messages are not stored: save data in D1/R2. Test two clients.${runtime === 'cloud' ? ' In the VM, expose the helper port and map its WebSocket URL.' : ''}

## Auth
For sign-in, call sites_enable_auth${runtime === 'desktop' ? " with the local Worker's loopback origin" : ''}, install @freebuff/auth and follow node_modules/@freebuff/auth/AGENTS.md. Never invent credentials.${runtime === 'cloud' ? ' The user cannot reach the VM: omit localOrigin and test sign-in on the deployed preview.' : ''} A static app needs a server Worker for auth. Never take baseUrl from the request Host.
- Protect every private API with getUser. Scope data by user.sub, never by an id or email from the client. Check isSameOriginRequest on writes. Mark personal responses no-store.
- Secrets: ask the user to add API keys in Sites → Secrets. Or use sites_set_secret with a file the user made; never read or print it. Deploy once first. At most 25 secrets across both environments.

## Next.js local preview
Use wrangler dev --config with the localWranglerConfigPath from sites_prepare_next. If the app uses getCloudflareContext, add one initOpenNextCloudflareForDev({configPath:"./freebuff.wrangler.jsonc"}) call to the Next config yourself, keep the rest of the config, restart next dev, and check a route before ${preview}.

## Before a deploy (only when the user asked to deploy)
Test locally with wrangler dev (workerd) with the same flags and bindings: routes, assets, D1/R2, signed-out 401s, a full sign-in and sign-out, two accounts' data kept apart, and 403 for another origin. Upload only the build output, with no secrets or source maps. After deploy, check it is published, then open it and check for errors and run the auth checks again. A 200 or a good upload does not prove it works. Report what you could not check.${runtime === 'cloud' && !options.cloudBrowserAvailable ? ' There is no browser here: ask the user to do the browser and sign-in checks, and report them as pending.' : ''}`
}
