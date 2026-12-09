import type { SelectedTemplate } from './selected'

/**
 * Templates that call the Freebuff API (the ai-chat starter) run on the
 * owner's own prepaid API key. The key is a live credential, so the agent
 * never handles it; the README in the template says where it goes.
 */
export const FREEBUFF_API_TEMPLATE_IDS: ReadonlySet<string> = new Set(['ai-chat'])
export const FREEBUFF_API_TEMPLATE_GUIDANCE = `AI templates call the Freebuff API from their Worker with the owner's key in OPENAI_API_KEY. Never ask for this key in chat, print it, log it, commit it or put it in browser code. The owner makes one at https://freebuff.com/account/api. In Cloud it is a project secret named OPENAI_API_KEY; on Sites it goes in Sites → Secrets after the first deploy. Keep it in .env, not .dev.vars. Until the key is set, the app shows a setup card: that is expected. Keep the template's model allowlist and daily limit.`

const TEMPLATE_DEFAULTS = `Choose a template by what the user wants to build. Use its defaults; do not ask the user to pick a stack. If the user names a language or framework, use it. Sites cannot host Python servers: if a hosted Python API is required, say so first.`

/** Standing template guidance shared by Desktop and Cloud harnesses. */
export function templatesGuidance(
  mode: 'plan' | 'build',
  runtime: 'desktop' | 'cloud' = 'desktop',
  selectedTemplate?: SelectedTemplate,
): string {
  const preview = runtime === 'cloud'
    ? 'run bun install, start the dev server on 0.0.0.0 and show it with cloud_show_dev_server'
    : 'run bun install, start bun run dev and show it with register_preview'
  const run = `Its README.md has the run commands. For a website, ${preview}. For a command-line tool, run it and show the output; do not start a web server or deploy it. For a browser extension, build it and show the popup in a local browser; in Cloud, report the build result and say what the user must check.`
  if (selectedTemplate)
    return `# Starter templates

The user chose the ${JSON.stringify(selectedTemplate.name)} template (id: ${JSON.stringify(selectedTemplate.id)}) and its code is installed. The workspace files are the truth: read README.md and the source first, then ${mode === 'plan' ? 'plan changes to that code' : "change that code to fit the request"}. Do not apply another template unless the user asks.${
      mode === 'build'
        ? ` If the workspace is empty, the code is missing: say so in one sentence and install it with template_apply (id ${JSON.stringify(selectedTemplate.id)}) first.`
        : ''
    }

${TEMPLATE_DEFAULTS}

${mode === 'plan' ? 'In plan mode, do not install, start servers or edit files.' : `Change only what the request needs. ${run}`}${
      FREEBUFF_API_TEMPLATE_IDS.has(selectedTemplate.id) ? `\n\n${FREEBUFF_API_TEMPLATE_GUIDANCE}` : ''
    }`
  if (mode === 'plan')
    return `# Starter templates
template_list shows the starter templates. Check the workspace first: if it has code, plan changes to that code. Only for an empty workspace, name the template you would start from. Applying it is build work.

${TEMPLATE_DEFAULTS}`
  return `# Starter templates

template_list shows the starter templates: basic ones (website, web app, browser extension, command-line tool, API, script) and full ones (landing page, CRM, store, portfolio, flashcards, AI chat, games).

${TEMPLATE_DEFAULTS}

Check the workspace first. If it has code, build on it.

Use a template only when the workspace is empty and the user asks for one or the request clearly matches one. Call template_list, then template_apply with the closest id, then read its README.md. Change its names, text, data, colours and features to fit the request, and say you started from a template. If nothing matches, build without one.

After you apply it: ${run} Templates with a Sites deploy.json deploy with sites_deploy. Sites cannot run custom game servers; do not remove bindings to get around it. Sites app templates need sites_add_storage and sites_enable_auth before sign-in and saved data work.

${FREEBUFF_API_TEMPLATE_GUIDANCE}`
}
