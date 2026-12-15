// Synthetic three-tab workload. `bun perf/tab-switch.mjs /tmp/tab-switch.json`
// Then: cargo run --profile perf --features frame-profile --bin opencode-desktop --
//   --profile-tabs --snap unused.png --fixture /tmp/tab-switch.json --tab-layout horizontal
import { writeFileSync } from "node:fs";

const now = 1792659400000;
const count = Number(process.argv[3] || 480);
const worktrees = Number(process.argv[4] || 0);
const directory = i => `/workspace/worktrees/example-project/long-lived-feature-branch-${String(i).padStart(5, "0")}`;
const project = "project_profile";
const tabs = ["ses_profile_tab1", "ses_profile_tab2", "ses_profile_tab3"];
const markdown = "# Review the change\n\nA **completed** response with `inline code`, [documentation](https://example.com), and a list.\n\n- Keep the cached page.\n- Refresh after a stream gap.\n\n```typescript\nexport function open(id: string) {\n  return pages.get(id)\n}\n```\n\n| Field | Value |\n| --- | --- |\n| Ready | Yes |\n\n".repeat(12);
const messages = Object.fromEntries(tabs.map((sid, tab) => [sid, Array.from({ length: count }, (_, i) => {
  const id = `msg_profile_${tab}_${String(i).padStart(5, "0")}`;
  const created = now - (count - i) * 1000;
  if (i % 12 === 0) return { id, type: "user", text: `Review change ${i / 12} in tab ${tab + 1}.`, time: { created } };
  return {
    id, type: "assistant", agent: "build", model: { id: "example", providerID: "example" },
    time: { created, completed: created + 500 }, finish: "stop",
    content: [
      { type: "text", text: `Tab ${tab + 1}, step ${i}.\n\n${markdown}` },
      { type: "tool", id: `call_${tab}_${i}`, name: "execute", executed: true,
        state: { status: "completed", input: { code: 'return await tools.read({path:"src/example.ts"})' }, content: [{ type: "text", text: markdown.repeat(16) }] } },
      { type: "tool", id: `edit_${tab}_${i}`, name: "edit", executed: true,
        state: { status: "completed", input: { filePath: "/workspace/example.ts", oldString: "return read(id)", newString: "return pages.get(id)" } } },
    ],
  };
})]));
writeFileSync(process.argv[2], JSON.stringify({
  now, home: "/workspace", projects: worktrees ? [{ id: project, canonical: "/workspace/main", vcs: "git", sandboxes: Array.from({ length: worktrees }, (_, i) => directory(i)) }] : [], tabs, open: tabs[0], messages,
  sessions: [...tabs, ...Array.from({length: 1497}, (_, i) => `ses_sidebar_${i}`)].map((id, i) => ({
    id, title: `Heavy tab ${i + 1}`, projectID: worktrees ? project : "", location: { directory: worktrees ? directory(i % worktrees) : "/workspace" },
    time: { created: now - 500000, updated: now, idle: now, viewed: now },
  })),
}));
