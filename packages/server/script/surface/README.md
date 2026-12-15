# Interactive surfaces (development only)

Watch, take control, hand back. This runs an isolated OpenCode Server listener using its HTTP stack and authorization helper. Nothing registers on the normal Home, worker, or Box. No real account, extension attachment or server credential is needed.

```sh
bun install --frozen-lockfile
cd packages/server
bunx playwright-core install chromium --only-shell
bun script/surface/main.ts
```

Open the loopback URL printed in your terminal. Paste its viewer secret, click **List offers**, select the tab or drawing canvas, then **Watch**. Try **Take Control**, click the counter, type sample text, scroll, resize and **Hand Back**. The canvas supports just the pointer. Close the page to disconnect. Run `bun script/surface/verify.ts` for the headless walkthrough and `bun test test/surface.test.ts` for the contract. Set BROWSER_EXECUTABLE for another headless Chromium build.

The tab uses the CDP screenshot and input primitives used by Browse, on a new offline test page. Its simulated agent reads the counter and updates a label. The provider stops that loop before granting control. Disconnect or lease timeout leaves it paused. This does **not** isolate real agent tools or shells. Do not use secrets or sensitive content. The input-ack metric measures round trip to dispatch acknowledgement, not glass-to-glass latency. FPS counts changed images.

## Optional Mac capture

In a terminal already authorized for Screen Recording on macOS 14+, run `bun script/surface/main.ts --list` locally, then `bun script/surface/main.ts window ID` or `bun script/surface/main.ts display ID`. Only that target is added to the two fixtures. Every authenticated viewer can see it, including everything visible on the selected display. Watch-only: no system keyboard or mouse injection. Stop with Ctrl-C.

## Optional iPhone

Set `SURFACE_LAN` to one private IPv4 interface address before starting. This adds a dedicated HTTPS/WSS listener with an ephemeral certificate and independent random password. Transfer the printed pairing **file** over a trusted device channel into the Live Surface development app's Documents directory as surface.json. Keep the file private. Re-pair on every run. The app pins the certificate and sends Basic auth even at upgrade. Stop after testing; the listener also expires after eight hours. No service discovery, relay, firewall changes or persistent credentials. The shared demo password is a bearer credential, not a device identity.

## surface.v1

Same-origin Web on loopback only; native TLS rejects Origin. POST /api/experimental/surface/list and /ticket with Basic auth, x-surface-id and x-surface-input (comma-separated) at mint. Upgrade /connect with protocols surface.v1 and the single-use ticket. Never log the subprotocol header. Tickets expire in 30 seconds. One viewer per offer, initially watch-only.

JSON ready carries negotiated capabilities. Binary messages start with two big-endian u32s (frame, generation), then one WebP or JPEG. Acknowledge presented after decoding. Take requests a 10-second renewable lease. Input names its lease, generation, strictly increasing sequence and typed event. Only release resumes automation. Disable unadvertised controls, including clipboard, IME and native touch. Production use still needs enrolled device proof, scoped offers, policy revocation, observation isolation, and negotiated worker/Box paths.
