// Rich media (RM): a user's image attachment shows as a media tile, and a click opens the media viewer over the
// session's media, with its header and the Details panel. `+` zooms the picture and shift and an arrow pan it, which
// the details report once the on-screen message has gone; then the Keys panel, and Escape closing each in turn.
import { assistant, defineApp, session, user } from "../../lib/app"

// packages/tui/test/fixture/media/image.png
const png = "iVBORw0KGgoAAAANSUhEUgAAAGAAAAAwCAIAAABhdOiYAAABX0lEQVR42u3XwQkCMRCF4eljwVoET3r1YAGCbCcebMMCrMEW7MWrLiysi+4ms5PJJDEP/lsu4WMGEtpf78gRgQBAAAIQgCSttse5o9ej/a0uoE6nj6kjNqKidX6NHDoyIypdZ2zk1REY6QPtDhdjncGoAKBOp89Ypy9roIFmnKUO3ygB0KSOohFTh2lkCuSg0WJapMMxsgNi6oQYCXS8RkZAi3RkRmIdh5HFO0hAI2AK1Jk0snhJB+owjVR0voyi/8VUaLxMijRz35EoQOo6k0aRdEKMKKHOl1FUHbERJaQZZ6AjM6KqdARGlJbGXmepEVWos8iI6tThG1ESmhx0mEZUsw7HiCrX8RoRdPrmLkxNe0aOAAQgAE32vJ3GAQgTBKBIyxW4aNSsN58wMh4gSHGBipVy7Jdsy3xA1Y8VgBSB8hb0Lpds0VSB/nESUwAVhZgrUDaOhQPFR6wAKMzxDTghptXEGbWAAAAAAElFTkSuQmCC"

const prompt = {
  ...user("msg_1", "Look at this"),
  files: [{ data: png, mime: "image/png", name: "photo.png", source: { type: "inline" } }],
}

export default defineApp({
  width: 100,
  height: 30,
  config: { experimental: { "new-designs": true, rich_media: true } },
  args: { sessionID: "ses_m" },
  routes: [
    { path: "/api/session/ses_m", json: { data: session("ses_m", "Media", { updated: 2 }) } },
    {
      path: "/api/session/ses_m/message",
      json: { data: [assistant("msg_2", "A photo."), prompt], cursor: {} },
    },
    { path: "/api/session/ses_m/inbox", json: { data: [] } },
  ],
  steps: [
    { checkpoint: "tile", until: "A photo." },
    { click: [8, 6] },
    { checkpoint: "viewer", until: "1 of 1" },
    { keys: ["i"] },
    { checkpoint: "details", until: "Details" },
    { type: "+" },
    // The "Zoom" message stays on the picture for 1.2 s.
    { wait: 1500 },
    { checkpoint: "zoomed", until: "% ·" },
    { keys: ["shift+right"] },
    { wait: 1500 },
    { checkpoint: "panned", until: "% ·" },
    { keys: ["?"] },
    { checkpoint: "keys", until: "Keys" },
    { keys: ["escape"] },
    { keys: ["escape"] },
    { checkpoint: "closed", until: "A photo." },
  ],
  requests: { deviation: "RM-session-asset" },
})
