//! Heap snapshot captures (`Diagnostics.HeapSnapshotAsync()`).

use std::path::Path;
use std::time::Duration;

use opencode_plugin_runtime::bindings::TypedCompleter;
use opencode_plugin_spec as spec;
use rune::time::Instant;
use serde_json::{Value as Json, json};

use super::{iso, stamp};
use crate::plugin_host::cx;
use crate::plugin_host::services::{JsError, JsResult};

/// How long the server may take to write its heap snapshot before the manifest records it as
/// failed (`main.ts`).
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// `Diagnostics.HeapSnapshotAsync()` (`main.ts`, `server-heap.ts`): a new
/// `opencode-heap-<time>` folder in Downloads holding the app's own server's heap snapshot,
/// `memory.json` and `manifest.json`, written last so a script can wait for it. The app is
/// native, so its own process is measured rather than snapshotted.
pub(super) fn heap_snapshot(done: TypedCompleter<spec::SaveResult>) -> JsResult<()> {
    let started = cx::with_app(|app| *app.now_ms)
        .ok_or_else(|| JsError::runtime("Diagnostics.HeapSnapshotAsync needs a window"))?;
    let server = crate::servers::runtime::own_server();
    let failed = |e: String| spec::SaveResult { path: None, error: Some(e) };
    let Some(directory) =
        crate::dirs::downloads().map(|d| d.join(format!("opencode-heap-{}", stamp(started))))
    else {
        done.resolve(failed("There is no downloads folder".into()));
        return Ok(());
    };
    // Snapshots hold prompts, file contents and credentials.
    if let Err(e) = private_dir(&directory) {
        done.resolve(failed(e.to_string()));
        return Ok(());
    }
    crate::plugin_host::tasks::log(format!("capturing heap snapshots: {}", directory.display()));
    // Measurements first: writing a heap snapshot raises the memory of the process it serializes.
    let before: Json =
        serde_json::from_str(&crate::plugin_host::memory::report()).unwrap_or(Json::Null);
    let clock = Instant::now();
    crate::plugin_host::tasks::run_async(async move {
        let path = format!(
            "/api/debug/heap-dump?directory={}",
            crate::plugin_host::services::session::encode_uri(&directory.display().to_string())
        );
        let answer = match &server {
            Some(srv) => srv.call_within("POST", &path, None, SNAPSHOT_TIMEOUT).await,
            None => Err("There is no local server".to_owned()),
        };
        let server = match answer {
            Ok(v) if v.get("path").is_some() => v,
            Ok(v) => v["data"].clone(),
            Err(e) if e.contains("404") => {
                json!({ "error": "The server does not support heap dumps. Update and restart it." })
            }
            Err(e) => json!({ "error": e }),
        };
        let now = started + clock.elapsed().as_millis() as i64;
        let dir = directory.display().to_string();
        done.resolve(match write(&directory, &before, server, started, now) {
            Ok(None) => {
                crate::plugin_host::tasks::log(format!(
                    "heap snapshots captured: {dir} complete=true"
                ));
                spec::SaveResult { path: Some(dir), error: None }
            }
            Ok(Some(e)) => {
                crate::plugin_host::tasks::log(format!(
                    "heap snapshots captured: {dir} complete=false"
                ));
                spec::SaveResult { path: Some(dir), error: Some(e) }
            }
            Err(e) => {
                crate::plugin_host::tasks::log(format!("heap snapshot capture failed: {e}"));
                spec::SaveResult { path: None, error: Some(e.to_string()) }
            }
        });
    });
    Ok(())
}

fn private_dir(directory: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(directory)
}

/// Writes `memory.json` and `manifest.json`; the error of the snapshot that failed, if one did.
fn write(
    dir: &Path,
    before: &Json,
    server: Json,
    started: i64,
    now: i64,
) -> std::io::Result<Option<String>> {
    let snapshot = match server["path"].as_str() {
        Some(raw_path) => {
            let verified =
                browser_policy::verify_local_path(raw_path).ok().filter(|v| v.is_file);
            let path = Path::new(raw_path);
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let bytes = verified
                .as_ref()
                .and_then(|v| std::fs::metadata(&v.path).ok())
                .map(|m| m.len());
            // The server joins the directory and file name, so the same join recognizes a snapshot it wrote there.
            let place = if dir.join(&name) == path {
                json!({ "file": name })
            } else {
                json!({ "path": path.display().to_string() })
            };
            let mut entry = json!({
                "process": "server",
                "pid": server["pid"],
                "bytes": bytes,
                "memory": server["memory"],
            });
            if let (Some(o), Some(p)) = (entry.as_object_mut(), place.as_object()) {
                o.extend(p.clone());
            }
            entry
        }
        None => json!({
            "process": "server",
            "error": server["error"].as_str().unwrap_or("The server did not write its heap snapshot."),
        }),
    };
    let error = snapshot["error"].as_str().map(str::to_owned);
    let after: Json =
        serde_json::from_str(&crate::plugin_host::memory::report()).unwrap_or(Json::Null);
    let mibs = |v: &Json| -> Json {
        let Some(o) = v.as_object() else { return Json::Null };
        o.iter()
            .filter_map(|(k, v)| {
                Some((k.clone(), json!((v.as_f64()? / 1_048_576.0 * 10.0).round() / 10.0)))
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    let app = before;
    write_json(
        dir,
        "memory.json",
        &json!({
            "unit": "MiB",
            "app": {
                "footprint": mibs(&json!({ "footprint": app["footprint"], "footprintPeak": app["footprintPeak"], "resident": app["resident"] })),
                "heap": mibs(&app["heap"]),
                "heapTags": mibs(&app["heap"]["tags"]),
            },
            "server": if error.is_none() { mibs(&server["memory"]) } else { Json::Null },
            "note": "app: the app's process as the OS counts it, and what its allocator held, before the server's snapshot. server: the server's process.memoryUsage().",
        }),
    )?;
    // Written last, so a script can wait for it.
    write_json(
        dir,
        "manifest.json",
        &json!({
            "created": iso(now),
            "includeServer": true,
            "app": {
                "name": "OpenCode",
                "version": crate::updater::build_version(),
                "channel": crate::updater::build_channel(),
                "durationSeconds": (now - started) as f64 / 1000.0,
                "platform": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
            },
            "files": {
                "memory.json": "Where the memory is, per process, in MiB. Start here.",
                "*.heapsnapshot": "Heap snapshots. Open them in the Memory panel of Chrome DevTools.",
            },
            "snapshots": [snapshot],
            "before": app,
            "after": after,
        }),
    )?;
    Ok(error)
}

fn write_json(dir: &Path, name: &str, value: &Json) -> std::io::Result<()> {
    use std::io::Write as _;
    let file = std::fs::File::create(dir.join(name))?;
    let mut out = std::io::BufWriter::new(file);
    serde_json::to_writer_pretty(&mut out, value)?;
    out.flush()
}
