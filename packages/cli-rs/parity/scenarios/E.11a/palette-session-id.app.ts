// Direct session ID lookup from the command palette and session list (#67779).
import { assistant, defineApp, HOME_PLACEHOLDER, session, user } from "../../lib/app"

const paletteID = "ses_dc99b02a4ffewLjRLvd2CpSsmr"
const listID = "ses_0123456789abcdefghijklmnop"
const remote = (id: string, title: string, name: string, reply: string, hold = false) => [
  { path: "/api/location", query: { "location[directory]": [`/tmp/opencode/${name}`] }, json: { directory: `/tmp/opencode/${name}`, project: { id: `proj_${name}`, directory: `/tmp/opencode/${name}`, canonical: `/tmp/opencode/${name}` } } },
  { path: `/api/session/${id}`, ...(hold ? { hold: true } : {}), json: { data: { ...session(id, title, { updated: 2, directory: `/tmp/opencode/${name}` }), projectID: `proj_${name}` } } },
  { path: `/api/session/${id}/message`, json: { data: [assistant(`msg_${name}2`, reply), user(`msg_${name}1`, name)], cursor: {} } },
  { path: `/api/session/${id}/inbox`, json: { data: [] } },
]

export default defineApp({
  routes: [
    { path: "/api/session", json: { data: [], cursor: {} } },
    ...remote(paletteID, "Investigate palette routing", "remote", "Remote palette reply.", true),
    ...remote(listID, "Direct ID session", "direct", "Direct ID reply."),
  ],
  steps: [
    { keys: ["ctrl+p"] },
    { checkpoint: "open", until: "Search commands", masks: [HOME_PLACEHOLDER] },
    { paste: `@session:${paletteID}` },
    { checkpoint: "searching", until: "Searching session…", masks: [HOME_PLACEHOLDER] },
    { release: `/api/session/${paletteID}` },
    { checkpoint: "palette", until: "Investigate palette routing", masks: [HOME_PLACEHOLDER] },
    { keys: ["enter"] },
    { checkpoint: "opened", until: "Remote palette reply." },
    { keys: ["ctrl+x", "l"] },
    { checkpoint: "list-open", until: "Search sessions" },
    { paste: listID },
    { checkpoint: "list", until: "Direct ID session" },
    { keys: ["enter"] },
    { checkpoint: "list-opened", until: "Direct ID reply." },
  ],
})
