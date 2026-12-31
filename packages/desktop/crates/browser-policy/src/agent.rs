//! Agent-specific browser URL, extension-origin, URL-glob, and typed DevTools policy helpers
//! (`packages/plugin-browser/src/rpc.ts`, `packages/gui-plugins/src/browser/{chromium,policy}.ts`).

use crate::check_cdp;

/// Whether a URL or origin belongs to a browser extension (`packages/plugin-browser/src/rpc.ts:29-36`):
/// its pages, frames, and `blob:` URLs it creates. Agent tools must never navigate to, inspect,
/// evaluate in, or click inside extension documents because they run with `chrome.*` privileges.
pub fn extension_origin(input: &str) -> bool {
    let mut check = input.trim();
    while let Some(rest) = strip_ascii_prefix(check, "blob:") {
        check = rest.trim();
    }
    let Some((scheme, _)) = check.split_once(':') else { return false };
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "chrome-extension"
            | "moz-extension"
            | "safari-web-extension"
            | "ms-browser-extension"
            | "extension"
    )
}

/// Refusal message when an agent attempts to open an extension page (`rpc.ts:39-41`).
pub fn extension_page_refusal(url: &str) -> String {
    format!(
        "Agent browser tools cannot open extension pages such as {url}: an extension page runs with that extension's privileges. Ask the user to open it from the extensions menu."
    )
}

/// Matches a URL against a plain substring or `*` glob (`packages/plugin-browser/src/rpc.ts:52-65`).
pub fn matches_url(url: &str, pattern: &str) -> bool {
    if !pattern.contains('*') {
        return url.contains(pattern);
    }
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let mut middle: Vec<&str> = parts.collect();
    let last = middle.pop().unwrap_or("");
    if !url.starts_with(first) || !url.ends_with(last) {
        return false;
    }
    let mut offset = first.len();
    for part in middle {
        if part.is_empty() {
            continue;
        }
        let Some(found) = url[offset..].find(part) else {
            return false;
        };
        offset += found + part.len();
    }
    offset + last.len() <= url.len()
}

fn strip_ascii_prefix<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() >= prefix.len() && input.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes()) {
        Some(&input[prefix.len()..])
    } else {
        None
    }
}

/// Validates a DevTools Protocol call issued exclusively by Rune's typed Rust `experimental.browser`
/// executors (never exposed to untrusted plugins or raw `browser_cdp`). Extends [`check_cdp`]
/// with read-only diagnostics, hit-testing, drag interception, and profiling while strictly
/// forbidding `userGesture: true`, raw filesystem paths (`DOM.setFileInputFiles`,
/// `Input.dispatchDragEvent` with `files`), cookie mutations, `Browser.*`, and `Extensions.*`.
pub fn check_typed_cdp(method: &str, params: &serde_json::Value, engine_has_policy: bool) -> Result<(), String> {
    if matches!(method, "Runtime.evaluate" | "Runtime.callFunctionOn" | "DOM.resolveNode") {
        if method != "DOM.resolveNode" {
            for flag in ["userGesture", "includeCommandLineAPI", "allowUnsafeEvalBlockedByCSP"] {
                if params
                    .get(flag)
                    .is_some_and(|v| !v.is_null() && v != &serde_json::Value::Bool(false))
                {
                    return Err(format!("DevTools method '{method}' cannot enable {flag}."));
                }
            }
        }
        if params.get("uniqueContextId").is_some_and(|v| !v.is_null()) {
            return Err(format!("DevTools method '{method}' cannot target 'uniqueContextId'."));
        }
        // Native Rust executors may pin an explicit positive integer `contextId` on
        // `Runtime.evaluate` or `executionContextId` on `Runtime.callFunctionOn` /
        // `DOM.resolveNode`; the engine's frame ledger verifies it belongs to a non-extension
        // frame on the same CDP session.
        let (allowed_ctx, forbidden_ctx) = if method == "Runtime.evaluate" {
            ("contextId", "executionContextId")
        } else {
            ("executionContextId", "contextId")
        };
        if params.get(forbidden_ctx).is_some_and(|v| !v.is_null()) {
            return Err(format!("DevTools method '{method}' cannot target '{forbidden_ctx}'."));
        }
        if let Some(cid) = params.get(allowed_ctx)
            && !cid.is_null()
        {
            if !engine_has_policy {
                return Err(format!(
                    "DevTools method '{method}' with {allowed_ctx} requires an updated browser engine that enforces URL policy."
                ));
            }
            if cid.as_i64().is_none_or(|n| n <= 0) {
                return Err(format!("DevTools method '{method}' requires a positive integer {allowed_ctx}."));
            }
            return Ok(());
        }
    }
    let base_err = match check_cdp(method, params, engine_has_policy) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };
    if !engine_has_policy {
        return Err(base_err);
    }
    match method {
        "Page.enable"
        | "Page.setLifecycleEventsEnabled"
        | "Page.getNavigationHistory"
        | "Page.navigateToHistoryEntry"
        | "Page.startScreencast"
        | "Page.stopScreencast"
        | "Page.screencastFrameAck"
        | "Accessibility.getPartialAXTree"
        | "Runtime.enable"
        | "Runtime.discardConsoleEntries"
        | "Runtime.releaseObjectGroup"
        | "Runtime.terminateExecution"
        | "Log.enable"
        | "Log.disable"
        | "Network.enable"
        | "Network.disable"
        | "Network.getRequestPostData"
        | "Network.getResponseBody"
        | "Network.emulateNetworkConditions"
        | "Network.emulateNetworkConditionsByRule"
        | "Emulation.clearDeviceMetricsOverride"
        | "Emulation.clearGeolocationOverride"
        | "Emulation.setDeviceMetricsOverride"
        | "Emulation.setEmulatedMedia"
        | "Emulation.setGeolocationOverride"
        | "Emulation.setTouchEmulationEnabled"
        | "Emulation.setUserAgentOverride"
        | "DOM.getNodeForLocation"
        | "Target.setAutoAttach"
        | "Target.detachFromTarget"
        | "Input.setInterceptDrags"
        | "Profiler.enable"
        | "Profiler.start"
        | "Profiler.stop"
        | "Profiler.disable"
        | "Tracing.end"
        | "HeapProfiler.enable"
        | "HeapProfiler.takeHeapSnapshot"
        | "HeapProfiler.disable" => Ok(()),
        "Page.createIsolatedWorld" => {
            for flag in ["grantUniveralAccess", "grantUniversalAccess"] {
                if params
                    .get(flag)
                    .is_some_and(|v| !v.is_null() && v != &serde_json::Value::Bool(false))
                {
                    return Err(format!("DevTools method 'Page.createIsolatedWorld' cannot enable {flag}."));
                }
            }
            Ok(())
        }
        "Page.navigate" => {
            let Some(url) = params.get("url").and_then(serde_json::Value::as_str) else {
                return Err("DevTools method 'Page.navigate' requires a string 'url'.".into());
            };
            let trimmed = url.trim();
            if trimmed.eq_ignore_ascii_case("about:blank") {
                return Ok(());
            }
            if extension_origin(trimmed) || crate::destination_origin(trimmed).is_none() {
                return Err("DevTools method 'Page.navigate' only permits http(s) URLs and about:blank.".into());
            }
            Ok(())
        }
        "Page.reload" => {
            if params.get("scriptToEvaluateOnLoad").is_some_and(|v| !v.is_null()) {
                return Err("DevTools method 'Page.reload' cannot set scriptToEvaluateOnLoad.".into());
            }
            Ok(())
        }
        "Page.printToPDF" => match params.get("transferMode") {
            None | Some(serde_json::Value::Null) => Ok(()),
            Some(v) if v.as_str() == Some("ReturnAsBase64") => Ok(()),
            Some(_) => Err("DevTools method 'Page.printToPDF' only permits transferMode 'ReturnAsBase64'.".into()),
        },
        "Page.setInterceptFileChooserDialog" => {
            if params.get("enabled") != Some(&serde_json::Value::Bool(true)) {
                return Err("DevTools method 'Page.setInterceptFileChooserDialog' cannot disable interception.".into());
            }
            Ok(())
        }
        "Tracing.start" => {
            if params.get("transferMode").and_then(serde_json::Value::as_str) != Some("ReportEvents") {
                return Err("DevTools method 'Tracing.start' only permits transferMode 'ReportEvents'.".into());
            }
            Ok(())
        }
        "Input.dispatchDragEvent" => {
            if params
                .get("data")
                .and_then(|d| d.get("files"))
                .and_then(|f| f.as_array())
                .is_some_and(|a| !a.is_empty())
            {
                return Err("DevTools method 'Input.dispatchDragEvent' cannot pass arbitrary host file paths.".into());
            }
            Ok(())
        }
        _ => Err(base_err),
    }
}
