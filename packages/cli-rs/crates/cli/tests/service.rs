//! Runs service and pairing commands with an isolated home, channel and fake server binary.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Command, Output};

use opencode_service::ts_command::write_script;

const SERVICE: &str = r#"
import { appendFile, rename, writeFile } from "node:fs/promises"
const [registration, log] = process.argv.slice(2)
if (process.env.OPENCODE_TEST_EXIT_IF_REGISTERED === "1" && (await Bun.file(registration).exists())) process.exit(0)
const urls = (process.env.FAKE_URLS ?? "").split(",").filter(Boolean)
const handoff = {
  directory: registration + ".daemon",
  instanceID: "instance-1",
  ticket: "ticket-1",
  expiresAt: Date.now() + 30_000,
}
const server = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  async fetch(request) {
    const path = new URL(request.url).pathname
    await appendFile(log, `${process.pid} ${request.method} ${path}\n`)
    if (path === "/api/info")
      return Response.json({ version: "fake", pid: process.pid, urls: [...urls, server.url.origin], paths: { tmp: "/tmp" } })
    if (path === "/api/experimental/persistent-pty/handoff") return Response.json({ handoff })
    if (path === "/api/experimental/persistent-pty/shutdown") return new Response(null, { status: 204 })
    if (path === "/api/pair") return Response.json({ code: "CODE7", expires_in: 300 })
    if (path === "/api/config") return Response.json([])
    return new Response(null, { status: 404 })
  },
})
process.on("SIGTERM", async () => {
  await appendFile(log, `${process.pid} SIGTERM\n`)
  process.exit(0)
})
await appendFile(log + ".handoff", `${process.pid}\t${process.env.OPENCODE_PTY_HANDOFF ?? "unset"}\n`)
const delay = Number(process.env.OPENCODE_TEST_REGISTER_DELAY_MS ?? "0")
if (delay > 0) await Bun.sleep(delay)
await writeFile(registration + ".tmp", JSON.stringify({ id: crypto.randomUUID(), version: "fake", url: server.url.origin, pid: process.pid, password: "private" }))
await rename(registration + ".tmp", registration)
"#;

struct Sandbox {
    root: opencode_util::temp::TempDir,
}

impl Sandbox {
    fn new() -> Option<Self> {
        if Command::new("bun").arg("--version").output().is_err() {
            assert!(
                std::env::var_os("OPENCODE_RS_REQUIRE_TS").is_none(),
                "OPENCODE_RS_REQUIRE_TS is set, but skipped: bun is not on PATH"
            );
            eprintln!("skipped: bun is not on PATH");
            return None;
        }
        let sandbox = Self { root: opencode_util::temp::tempdir().unwrap() };
        for dir in ["home", "state/opencode", "config/opencode", "data", "cache", "work"] {
            std::fs::create_dir_all(sandbox.path(dir)).unwrap();
        }
        std::fs::write(sandbox.path("service.ts"), SERVICE).unwrap();
        let script = format!(
            r#"#!/bin/sh
echo "$*" >> '{log}'
case "$*" in
  "serve --service") exec bun '{service}' "${{OPENCODE_TEST_REGISTRATION:-{registration}}}" '{log}' ;;
  "service set remote true")
    mkdir -p '{data}/opentunnel/default'
    printf '{{"hostname":"t1.tunnel.test","id":"t","certificateExpiry":"2099-01-01T00:00:00.000Z"}}' > '{data}/opentunnel/default/tunnel.json'
    for name in token private-key.pem certificate.pem; do printf x > "{data}/opentunnel/default/$name"; done
    : > '{data}/opentunnel/default/chain.pem'
    config='{config}'
    if [ -f "$config" ]; then body=$(sed 's/}}$//' "$config" | tr -d '\n'); else body='{{'; fi
    case "$body" in "{{") sep="" ;; *) sep="," ;; esac
    printf '%s%s"remote":{{"route":"r0ute"}}}}\n' "$body" "$sep" > "$config"
    ;;
  *) exit 9 ;;
esac
"#,
            log = sandbox.path("log").display(),
            service = sandbox.path("service.ts").display(),
            registration = sandbox.path("state/opencode/service-local.json").display(),
            data = sandbox.path("data").display(),
            config = sandbox.path("config/opencode/service-local.json").display(),
        );
        write_script(&sandbox.path("opencode-ts"), &script);
        Some(sandbox)
    }

    fn path(&self, part: &str) -> PathBuf {
        self.root.path().join(part)
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_opencode-native"));
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.path("home"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("OPENCODE_CONFIG_DIR", self.path("config/opencode"))
            .env("OPENCODE_CHANNEL", "local")
            .env("OPENCODE_CLI_NAME", "opencode")
            .env("OPENCODE_TS_BIN", self.path("opencode-ts"))
            .current_dir(self.path("work"));
        for (name, value) in env {
            command.env(name, value);
        }
        command.output().unwrap_or_else(|error| panic!("opencode-native {args:?}: {error}"))
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    fn registration(&self) -> Option<serde_json::Value> {
        self.registration_at("state/opencode/service-local.json")
    }

    fn registration_at(&self, relative: &str) -> Option<serde_json::Value> {
        let text = std::fs::read_to_string(self.path(relative)).ok()?;
        serde_json::from_str(&text).ok()
    }

    // The OPENCODE_PTY_HANDOFF the service with this pid received when it started, or "unset".
    fn handoff_env(&self, pid: u64) -> String {
        let prefix = format!("{pid}\t");
        std::fs::read_to_string(self.path("log.handoff"))
            .unwrap_or_default()
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("no handoff environment recorded for pid {pid}"))
            .to_owned()
    }

    fn config(&self) -> serde_json::Value {
        let text =
            std::fs::read_to_string(self.path("config/opencode/service-local.json")).unwrap_or_else(|_| "{}".into());
        serde_json::from_str(&text).unwrap()
    }

    // Lines of the request log from the service with this pid.
    fn requests(&self, pid: u64) -> Vec<String> {
        let prefix = format!("{pid} ");
        self.log()
            .lines()
            .filter_map(|line| line.strip_prefix(&prefix).map(str::to_owned))
            .filter(|line| line != "GET /api/info")
            .collect()
    }

    // Waits for a second startup attempt a `service start` left to end. A start slower than the pool's spawn delay
    // starts one; it exits once the registered service answers, but one still starting when that service stops binds
    // the port and registers in its place.
    fn settle(&self) {
        let Some(registration) = self.registration() else { return };
        let registered = pid(&registration);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while self.serving().into_iter().any(|service| service != registered) {
            assert!(std::time::Instant::now() < deadline, "a second startup attempt is still running");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    // PIDs of this sandbox's `serve --service` processes: the environment of the TypeScript service names its home,
    // and only a `bun` process can be one (`/proc` exists on Linux; elsewhere none are seen).
    fn serving(&self) -> Vec<u64> {
        let home = format!("HOME={}", self.path("home").display());
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse::<u64>().ok()?;
                let comm = std::fs::read_to_string(entry.path().join("comm")).ok()?;
                (comm.trim_end() == "bun").then_some(pid)
            })
            .filter(|pid| {
                let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
                environ.split(|byte| *byte == 0).any(|item| item == home.as_bytes())
            })
            .filter(|pid| {
                let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                let args: Vec<&[u8]> = cmdline.split(|byte| *byte == 0).filter(|arg| !arg.is_empty()).collect();
                args.windows(2).any(|pair| pair[0] == b"serve" && pair[1] == b"--service")
            })
            .collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // `/proc` does not exist on macOS, so also stop any process still recorded in a sandbox registration file.
        for entry in std::fs::read_dir(self.path("state/opencode")).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("service") || !name.ends_with(".json") {
                continue;
            }
            let pid = std::fs::read_to_string(entry.path())
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .and_then(|value| value["pid"].as_i64())
                .and_then(|pid| i32::try_from(pid).ok())
                .filter(|&pid| pid > 0)
                .and_then(rustix::process::Pid::from_raw);
            if let Some(pid) = pid {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
        }
        let needle = self.root.path().as_os_str().as_encoded_bytes().to_vec();
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|pid| pid.parse::<i32>().ok()) else { continue };
            let named = std::fs::read(entry.path().join("cmdline"))
                .is_ok_and(|cmdline| cmdline.windows(needle.len()).any(|window| window == needle.as_slice()));
            if named && let Some(pid) = rustix::process::Pid::from_raw(pid) {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
        }
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn pid(registration: &serde_json::Value) -> u64 {
    registration["pid"].as_u64().unwrap()
}

#[test]
fn start_status_stop_and_restart() {
    let Some(sandbox) = Sandbox::new() else { return };
    let status = sandbox.run(&["service", "status"], &[]);
    assert_eq!(text(&status.stdout), "stopped\n");

    let start = sandbox.run(&["service", "start"], &[]);
    assert!(start.status.success(), "{}", text(&start.stderr));
    let first = sandbox.registration().unwrap();
    assert_eq!(text(&start.stdout), format!("{}\n", first["url"].as_str().unwrap()));
    // A second start reuses the running service.
    let again = sandbox.run(&["service", "start"], &[]);
    assert_eq!(again.stdout, start.stdout);
    assert_eq!(sandbox.log().matches("serve --service").count(), 1);
    assert_eq!(text(&sandbox.run(&["service", "status"], &[]).stdout), text(&start.stdout));

    // Restart: publish persistent terminals, SIGTERM the old service, then start a new one with the handoff.
    let restart = sandbox.run(&["service", "restart"], &[]);
    assert!(restart.status.success(), "{}", text(&restart.stderr));
    let second = sandbox.registration().unwrap();
    assert_ne!(pid(&second), pid(&first));
    assert_eq!(text(&restart.stdout), format!("{}\n", second["url"].as_str().unwrap()));
    assert_eq!(sandbox.requests(pid(&first)), ["POST /api/experimental/persistent-pty/handoff", "SIGTERM"]);
    let handoff: serde_json::Value = serde_json::from_str(&sandbox.handoff_env(pid(&second))).unwrap();
    assert_eq!(handoff["ticket"], "ticket-1");

    let stop = sandbox.run(&["service", "stop"], &[]);
    assert!(stop.status.success(), "{}", text(&stop.stderr));
    assert_eq!(text(&stop.stdout), "");
    assert!(sandbox.registration().is_none());
    assert_eq!(sandbox.requests(pid(&second)), ["SIGTERM"]);
    assert_eq!(text(&sandbox.run(&["service", "status"], &[]).stdout), "stopped\n");
}

#[test]
fn restart_hands_a_ticket_to_a_replacement_in_another_channel() {
    let Some(sandbox) = Sandbox::new() else { return };
    let other = "state/opencode/service-oc-y.json";
    let registration = sandbox.path(other);
    let env = [("OPENCODE_TEST_REGISTRATION", registration.to_str().unwrap())];
    let start = sandbox.run(&["service", "start"], &env);
    assert!(start.status.success(), "{}", text(&start.stderr));
    let first = sandbox.registration_at(other).unwrap();
    assert!(sandbox.registration().is_none());

    let restart = sandbox.run(&["service", "restart"], &env);
    assert!(restart.status.success(), "{}", text(&restart.stderr));
    let second = sandbox.registration_at(other).unwrap();
    assert_ne!(pid(&second), pid(&first));
    assert_eq!(text(&restart.stdout), format!("{}\n", second["url"].as_str().unwrap()));
    assert!(sandbox.registration().is_none());
    assert_eq!(sandbox.requests(pid(&first)), ["POST /api/experimental/persistent-pty/handoff", "SIGTERM"]);
    let handoff: serde_json::Value = serde_json::from_str(&sandbox.handoff_env(pid(&second))).unwrap();
    assert_eq!(handoff["ticket"], "ticket-1");
    assert_eq!(handoff["instanceID"], "instance-1");
    assert!(!sandbox.path("state/opencode/service-oc-y.json.pty-handoff").exists());

    let stop = sandbox.run(&["service", "stop"], &env);
    assert!(stop.status.success(), "{}", text(&stop.stderr));
    assert!(sandbox.registration_at(other).is_none());
}

#[test]
fn restart_waits_for_its_replacement_when_another_channel_is_running() {
    let Some(sandbox) = Sandbox::new() else { return };
    let start = sandbox.run(&["service", "start"], &[]);
    assert!(start.status.success(), "{}", text(&start.stderr));
    let first = sandbox.registration().unwrap();

    // Start an unrelated second channel directly so discovery does not reuse channel `local`.
    let other = "state/opencode/service-oc-b.json";
    let mut other_child = Command::new("bun")
        .arg(sandbox.path("service.ts"))
        .arg(sandbox.path(other))
        .arg(sandbox.path("log"))
        .spawn()
        .unwrap();
    // Reap the direct child as soon as it exits so `service stop` does not see a zombie via `kill(pid, 0)`.
    let other_reaper = std::thread::spawn(move || other_child.wait());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let second_channel = loop {
        if let Some(info) = sandbox.registration_at(other) {
            break info;
        }
        assert!(std::time::Instant::now() < deadline, "second channel did not register");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };

    // Delay the replacement's registration past several poll intervals so `started_elsewhere` sees `oc-b` first.
    let restart = sandbox.run(&["service", "restart"], &[("OPENCODE_TEST_REGISTER_DELAY_MS", "200")]);
    assert!(restart.status.success(), "{}", text(&restart.stderr));
    let replacement = sandbox.registration().unwrap();
    assert_ne!(pid(&replacement), pid(&first));
    assert_ne!(pid(&replacement), pid(&second_channel));
    assert_ne!(replacement["url"], second_channel["url"]);
    assert_eq!(text(&restart.stdout), format!("{}\n", replacement["url"].as_str().unwrap()));
    assert_eq!(sandbox.requests(pid(&first)), ["POST /api/experimental/persistent-pty/handoff", "SIGTERM"]);
    assert!(sandbox.requests(pid(&second_channel)).is_empty());
    assert_eq!(sandbox.registration_at(other).as_ref(), Some(&second_channel));
    let handoff: serde_json::Value = serde_json::from_str(&sandbox.handoff_env(pid(&replacement))).unwrap();
    assert_eq!(handoff["ticket"], "ticket-1");
    assert_eq!(handoff["directory"], format!("{}.daemon", sandbox.path("state/opencode/service-local.json").display()));
    assert!(!sandbox.path("state/opencode/service-local.json.pty-handoff").exists());

    let stop_local = sandbox.run(&["service", "stop"], &[]);
    assert!(stop_local.status.success(), "{}", text(&stop_local.stderr));
    let stop_other = sandbox.run(&["service", "stop"], &[("OPENCODE_CHANNEL", "oc-b")]);
    assert!(stop_other.status.success(), "{}", text(&stop_other.stderr));
    let _ = other_reaper.join();
    assert!(sandbox.registration().is_none());
    assert!(sandbox.registration_at(other).is_none());
}

#[test]
fn restart_accepts_incumbent_when_contender_exits_cleanly() {
    let Some(sandbox) = Sandbox::new() else { return };
    // Start the fake binary's own `local` channel first; a later contender exits 0 when it is already registered.
    let start = sandbox.run(&["service", "start"], &[]);
    assert!(start.status.success(), "{}", text(&start.stderr));
    let local = sandbox.registration().unwrap();

    // Start the discovered `latest` channel in `service.json` directly so discovery stops it on restart.
    let shared_path = "state/opencode/service.json";
    let mut shared_child = Command::new("bun")
        .arg(sandbox.path("service.ts"))
        .arg(sandbox.path(shared_path))
        .arg(sandbox.path("log"))
        .spawn()
        .unwrap();
    let shared_reaper = std::thread::spawn(move || shared_child.wait());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let shared = loop {
        if let Some(info) = sandbox.registration_at(shared_path) {
            break info;
        }
        assert!(std::time::Instant::now() < deadline, "shared channel did not register");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };

    let started = std::time::Instant::now();
    let restart = sandbox
        .run(&["service", "restart"], &[("OPENCODE_CHANNEL", "latest"), ("OPENCODE_TEST_EXIT_IF_REGISTERED", "1")]);
    assert!(restart.status.success(), "{}", text(&restart.stderr));
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "restart took {:?}", started.elapsed());
    assert_eq!(text(&restart.stdout), format!("{}\n", local["url"].as_str().unwrap()));
    assert_eq!(sandbox.registration().as_ref(), Some(&local));
    assert!(sandbox.registration_at(shared_path).is_none());
    assert_eq!(sandbox.requests(pid(&shared)), ["POST /api/experimental/persistent-pty/handoff", "SIGTERM"]);
    assert!(sandbox.requests(pid(&local)).is_empty());
    assert!(!sandbox.path("state/opencode/service.json.pty-handoff").exists());
    assert_eq!(sandbox.log().matches("serve --service").count(), 2);
    let _ = shared_reaper.join();

    let stop = sandbox.run(&["service", "stop"], &[]);
    assert!(stop.status.success(), "{}", text(&stop.stderr));
    assert!(sandbox.registration().is_none());
}

#[test]
fn restart_no_handoff_drops_persistent_terminals() {
    let Some(sandbox) = Sandbox::new() else { return };
    let start = sandbox.run(&["service", "start"], &[]);
    assert!(start.status.success(), "{}", text(&start.stderr));
    let first = sandbox.registration().unwrap();

    let restart = sandbox.run(&["service", "restart", "--no-handoff"], &[]);
    assert!(restart.status.success(), "{}", text(&restart.stderr));
    let second = sandbox.registration().unwrap();
    assert_ne!(pid(&second), pid(&first));
    assert_eq!(text(&restart.stdout), format!("{}\n", second["url"].as_str().unwrap()));
    assert_eq!(sandbox.requests(pid(&first)), ["SIGTERM"]);
    assert_eq!(sandbox.handoff_env(pid(&second)), "unset");
    assert!(!sandbox.path("state/opencode/service-local.json.pty-handoff").exists());

    let stop = sandbox.run(&["service", "stop"], &[]);
    assert!(stop.status.success(), "{}", text(&stop.stderr));
    assert!(sandbox.registration().is_none());
}

#[test]
fn invalid_service_config_is_not_overwritten_while_status_and_stop_still_work() {
    let Some(sandbox) = Sandbox::new() else { return };
    let start = sandbox.run(&["service", "start"], &[]);
    assert!(start.status.success(), "{}", text(&start.stderr));
    let url = text(&start.stdout);
    let registration_before = std::fs::read_to_string(sandbox.path("state/opencode/service-local.json")).unwrap();

    let file = sandbox.path("config/opencode/service-local.json");
    let raw = "{\"hostname\":\"127.0.0.1\",\"port\":\"4096\",\"password\":\"keep-me\",\"env\":{\"KEEP\":\"1\"}}\n";
    std::fs::write(&file, raw).unwrap();

    for args in [
        &["service", "get"][..],
        &["service", "get", "password"][..],
        &["service", "set", "port", "4097"][..],
        &["service", "set", "remote", "true"][..],
        &["service", "unset", "port"][..],
        &["service", "start"][..],
        &["service", "restart"][..],
    ] {
        let output = sandbox.run(args, &[]);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let stderr = text(&output.stderr);
        assert!(
            stderr.contains(&format!("ServiceConfig.InvalidError: Invalid service config at {}", file.display())),
            "{args:?}: {stderr}"
        );
        assert!(stderr.contains(r#"["port"]"#), "{args:?}: {stderr}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), raw, "{args:?}");
        assert_eq!(
            std::fs::read_to_string(sandbox.path("state/opencode/service-local.json")).unwrap(),
            registration_before,
            "{args:?}"
        );
    }

    let status = sandbox.run(&["service", "status"], &[]);
    assert!(status.status.success(), "{}", text(&status.stderr));
    assert_eq!(text(&status.stdout), url);

    let stop = sandbox.run(&["service", "stop"], &[]);
    assert!(stop.status.success(), "{}", text(&stop.stderr));
    assert!(sandbox.registration().is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), raw);
}

#[test]
fn set_stops_the_service_without_ending_terminals() {
    let Some(sandbox) = Sandbox::new() else { return };
    assert!(sandbox.run(&["service", "start"], &[]).status.success());
    let first = sandbox.registration().unwrap();
    // `set disabled false` does not stop the service.
    assert!(sandbox.run(&["service", "set", "disabled", "false"], &[]).status.success());
    assert!(sandbox.registration().is_some());
    let set = sandbox.run(&["service", "set", "port", "5000"], &[]);
    assert!(set.status.success(), "{}", text(&set.stderr));
    assert!(sandbox.registration().is_none());
    assert_eq!(sandbox.requests(pid(&first)), ["SIGTERM"]);
    assert_eq!(sandbox.config(), serde_json::json!({ "disabled": false, "port": 5000 }));
}

#[test]
fn set_remote_true_runs_the_typescript_command() {
    let Some(sandbox) = Sandbox::new() else { return };
    let set = sandbox.run(&["service", "set", "remote", "true"], &[]);
    assert!(set.status.success(), "{}", text(&set.stderr));
    assert_eq!(sandbox.log(), "service set remote true\n");
    assert_eq!(text(&sandbox.run(&["service", "get", "remote"], &[]).stdout), "true\n");
    // A failure of the TS command is the exit code.
    write_script(&sandbox.path("opencode-ts"), "#!/bin/sh\necho tunnel failed >&2\nexit 4\n");
    let failed = sandbox.run(&["service", "set", "remote", "true"], &[]);
    assert_eq!(failed.status.code(), Some(4));
    assert_eq!(text(&failed.stderr), "tunnel failed\n");
}

#[test]
fn pair_remote_enables_remote_access_and_waits_for_the_tunnel() {
    let Some(sandbox) = Sandbox::new() else { return };
    let pair = sandbox.run(&["pair", "--remote", "--yes"], &[("FAKE_URLS", "https://r0ute.t1.tunnel.test")]);
    assert!(pair.status.success(), "{}", text(&pair.stderr));
    let stdout = text(&pair.stdout);
    // `--yes` still shows the warning, then the tunnel link with its QR code.
    assert!(stdout.contains("This will expose your OpenCode server to the internet."), "{stdout}");
    assert!(stdout.contains("expire in 5 minutes."), "{stdout}");
    assert!(stdout.contains("  https://r0ute.t1.tunnel.test/auth/connect/CODE7\n\n  ██"), "{stdout}");
    assert!(!stdout.contains("127.0.0.1"), "{stdout}");
    assert_eq!(text(&pair.stderr), "");
    assert_eq!(
        // The fake binary's arguments; the service's request lines start with its pid.
        sandbox.log().lines().filter(|line| !line.starts_with(|c: char| c.is_ascii_digit())).collect::<Vec<_>>(),
        ["service set remote true", "serve --service"]
    );
    assert_eq!(sandbox.config(), serde_json::json!({ "remoteAccepted": true, "remote": { "route": "r0ute" } }));
    // Accepted once: a second pair does not ask, and remote access is already on.
    let again = sandbox.run(&["pair", "--remote"], &[("FAKE_URLS", "https://r0ute.t1.tunnel.test")]);
    assert!(again.status.success(), "{}", text(&again.stderr));
    assert!(!text(&again.stdout).contains("This will expose"));
    assert_eq!(sandbox.log().matches("service set remote true").count(), 1);
}

#[test]
fn pair_prints_links_and_the_ssh_hint() {
    let Some(sandbox) = Sandbox::new() else { return };
    let pair = sandbox.run(&["pair"], &[]);
    assert!(pair.status.success(), "{}", text(&pair.stderr));
    let url = sandbox.registration().unwrap()["url"].as_str().unwrap().to_owned();
    let port = url.rsplit(':').next().unwrap();
    assert_eq!(
        text(&pair.stdout),
        format!(
            "\n  Open a link to connect. Links work once and expire in 5 minutes.\n\n  {url}/auth/connect/CODE7\n\n"
        )
    );
    assert!(
        text(&pair.stderr).contains(&format!("  ssh -L {port}:127.0.0.1:{port} <host>\n")),
        "{}",
        text(&pair.stderr)
    );
    let pid = pid(&sandbox.registration().unwrap());
    assert_eq!(sandbox.requests(pid), ["POST /api/pair"]);
}

// Interop with the real TS CLI from source, in the same sandbox: a service TS started is seen, stopped, and
// restarted by Rust, and the other way round. The TS CLI runs under `env -i` with only the sandbox's variables,
// on a free port from its service config. Needs a TS checkout with `node_modules` (`OPENCODE_TS_ROOT`, else this
// repository); without one the test passes with a note.
#[test]
fn interop_with_a_typescript_service() {
    let root = std::env::var_os("OPENCODE_TS_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../..")));
    if !root.join("node_modules").is_dir() || !root.join("packages/cli/src/index.ts").is_file() {
        assert!(
            std::env::var_os("OPENCODE_RS_REQUIRE_TS").is_none(),
            "OPENCODE_RS_REQUIRE_TS is set, but skipped: no TypeScript checkout with node_modules; set OPENCODE_TS_ROOT"
        );
        eprintln!("skipped: no TypeScript checkout with node_modules; set OPENCODE_TS_ROOT");
        return;
    }
    let Some(sandbox) = Sandbox::new() else { return };
    let vars = [
        ("HOME", "home"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
        ("OPENCODE_CONFIG_DIR", "config/opencode"),
    ]
    .map(|(name, dir)| format!("{name}='{}'", sandbox.path(dir).display()))
    .join(" ");
    let wrapper = sandbox.path("opencode-ts-source");
    write_script(
        &wrapper,
        &format!(
            "#!/bin/sh\ncd '{}/packages/cli' || exit 1\nexec env -i PATH=\"$PATH\" {vars} OPENCODE_DISABLE_MODELS_FETCH=1 OPENCODE_DISABLE_AUTOUPDATE=1 bun run --silent src/index.ts \"$@\"\n",
            root.display()
        ),
    );
    let port = free_port();
    std::fs::write(sandbox.path("config/opencode/service-local.json"), format!("{{\"port\":{port}}}\n")).unwrap();
    let ts = |args: &[&str]| {
        let output = Command::new(&wrapper).args(args).output().unwrap();
        assert!(output.status.success(), "ts {args:?}: {}", text(&output.stderr));
        text(&output.stdout)
    };
    let ts_bin = wrapper.to_str().unwrap();
    let rs = |args: &[&str]| {
        let output = sandbox.run(args, &[("OPENCODE_TS_BIN", ts_bin)]);
        assert!(output.status.success(), "rs {args:?}: {}", text(&output.stderr));
        text(&output.stdout)
    };
    let url = format!("http://127.0.0.1:{port}\n");

    assert_eq!(ts(&["service", "start"]), url);
    // The TypeScript start is the one that may have left a second attempt; now the service is the only one.
    sandbox.settle();
    let started = pid(&sandbox.registration().unwrap());
    assert_eq!(rs(&["service", "status"]), url);
    assert_eq!(rs(&["service", "stop"]), "");
    assert_eq!(ts(&["service", "status"]), "stopped\n");
    assert!(!std::path::Path::new(&format!("/proc/{started}")).exists());
    eprintln!("ts start, rs stop: pid {started} stopped");

    assert_eq!(rs(&["service", "start"]), url);
    let rust_started = pid(&sandbox.registration().unwrap());
    assert_eq!(ts(&["service", "status"]), url);
    assert_eq!(rs(&["service", "restart"]), url);
    let restarted = pid(&sandbox.registration().unwrap());
    assert_ne!(restarted, rust_started);
    assert_eq!(ts(&["service", "status"]), url);
    eprintln!("rs start: pid {rust_started}; rs restart: pid {restarted}; ts status: {}", url.trim());

    let moved = free_port();
    assert_eq!(rs(&["service", "set", "port", &moved.to_string()]), "");
    assert_eq!(ts(&["service", "status"]), "stopped\n");
    assert_eq!(ts(&["service", "get", "port"]), format!("{moved}\n"));
    assert_eq!(ts(&["service", "set", "hostname", "127.0.0.1"]), "");
    assert_eq!(rs(&["service", "get"]), ts(&["service", "get"]));
    assert_eq!(rs(&["service", "get", "password"]), ts(&["service", "get", "password"]));

    assert_eq!(rs(&["service", "start"]), format!("http://127.0.0.1:{moved}\n"));
    assert_eq!(ts(&["service", "stop"]), "");
    assert_eq!(rs(&["service", "status"]), "stopped\n");
    eprintln!("rs set port {moved}, ts get port, rs start there, ts stop: ok");
}

/// A free port on 127.0.0.1 for a service that binds it later, below the kernel's ephemeral range: a port of that range
/// goes to any port-0 listener or outgoing connection on the machine, and may be taken before the service starts.
/// Never one given before in this process.
fn free_port() -> u16 {
    static GIVEN: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
    let range = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").unwrap_or_default();
    let below = range.split_whitespace().next().and_then(|first| first.parse().ok()).filter(|&first| first > 10_000);
    let below: u16 = below.unwrap_or(32_768);
    loop {
        let random = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 0);
        let port = 10_000 + (random % u64::from(below - 10_000)) as u16;
        let mut given = GIVEN.lock().unwrap();
        if !given.contains(&port) && std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            given.push(port);
            return port;
        }
    }
}
