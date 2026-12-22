//! Lazy WebAssembly code-splitting boundary (`#[rune::split("workspace_markdown")]`) for
//! `opencode-feature-files`' rendered Markdown viewer, block virtualizer, table planner, virtual
//! cache, heading/find actions, tall table/fence virtualization, and YAML frontmatter.
//!
//! `opencode-feature-files` has no `build.rs` check-cfg for `rune_wasm_split`, so its
//! `markdown::split_bridge` compiles under `target_arch = "wasm32"`. Unsplit `wasm32` builds
//! install `MarkdownCoreOps`, `workspace_markdown` hooks, and tall table/fence hooks synchronously
//! via [`install_eager`] before Frame 0. Split `wasm32` builds poll `MarkdownCoreOps` from
//! `workspace_code` and `workspace_markdown` concurrently (installing `MarkdownCoreOps` before
//! returning `HookModule`) so `workspace_markdown` never coerces `App` to `dyn FilesHost` or pulls
//! `workspace_code`-owned helpers into `shared.wasm`, and install tall table/fence hooks right
//! after `install_for` (which populates `TallHostOps`) inside `install_hooks` with `0` separate
//! chunk, slot, or wake key.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    opencode_feature_files::markdown::split_bridge::install_core_for::<crate::App>();
    opencode_feature_files::markdown::split_bridge::install_for::<crate::App>();
    let _deferred = opencode_feature_files::markdown::split_bridge::install_tall();
    let _waiting = opencode_feature_files::markdown::split_bridge::install_markdown_find(
        rune_kit::markdown::find_with,
    );
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{on_close, setup_waker};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::future::poll_fn;
    use std::pin::pin;
    use std::task::Poll;

    use opencode_feature_files::markdown::split_bridge::{self, LoadState, MarkdownCoreOps};
    use opencode_kernel::Slot;
    use rune::{Tx, WakeKey, Waker};

    use crate::App;
    use crate::surfaces::split::hook_driver::{
        HookFuture, HookMode, HookModule, HookSplitDriver, HookSplitLocal, HookSplitSpec,
        StaleToast, invalidate_instant, reload_or_toast,
    };

    /// Unique even ASCII `WakeKey` (`b"ws_md_sp"`, LSB `0`).
    const WORKSPACE_MARKDOWN_WAKE_KEY: WakeKey = WakeKey::new(0x7773_5f6d_645f_7370);
    const SURFACE_NAME: &str = "Markdown preview";

    static WORKSPACE_MARKDOWN_SPLIT: Slot<HookSplitDriver> = Slot::new_untracked_mut();
    thread_local! { static LOCAL: HookSplitLocal = const { HookSplitLocal::new() }; }

    static SPEC: HookSplitSpec = HookSplitSpec {
        slot: &WORKSPACE_MARKDOWN_SPLIT,
        local: &LOCAL,
        wake_key: WORKSPACE_MARKDOWN_WAKE_KEY,
        load: load_boxed,
        poll_fn: poll,
        register_host: || {
            split_bridge::register_host(|| SPEC.wake(), |h| reload_or_toast(h, SURFACE_NAME));
        },
        has_request: split_bridge::has_request,
        take_requests: split_bridge::take_requests,
        set_loading: || split_bridge::set_state(LoadState::Loading),
        set_failed: |stale| split_bridge::set_state(LoadState::Failed { stale }),
        on_close_discard: Some(split_bridge::reset_on_close),
        mode: HookMode::Retryable {
            surface: SURFACE_NAME,
            stale_toast: StaleToast::Once,
            on_failed: Some(|_, tx, changed| {
                if changed && split_bridge::has_deferred() {
                    invalidate_instant(tx);
                }
            }),
            on_retry_pending: Some(|_, tx| {
                if split_bridge::has_deferred() {
                    invalidate_instant(tx);
                }
            }),
        },
    };

    fn install_hooks(s: &mut App, tx: &mut Tx) {
        split_bridge::install_for::<App>();
        let tall_deferred = split_bridge::install_tall();
        let deferred = split_bridge::take_deferred() || tall_deferred;
        if s.kernel.slots.try_untracked(&crate::files::FILES).is_some() {
            split_bridge::replay_pending_host(s, tx);
            if deferred {
                s.kernel.slots.touch(&crate::files::FILES);
            }
        } else {
            split_bridge::clear_pending();
        }
        if deferred {
            tx.invalidate_memos_by_prefix("");
        }
        tx.instant();
    }

    #[allow(unused_braces)]
    mod loader {
        use opencode_feature_files::markdown::split_bridge::{self, MarkdownCoreOps};

        use super::install_hooks;
        use crate::App;
        use crate::surfaces::split::hook_driver::HookModule;

        #[rune::split("workspace_markdown")]
        pub(super) async fn load_workspace_markdown_module() -> HookModule {
            HookModule(install_hooks)
        }

        #[rune::split("workspace_code", symbol = "markdown_core_ops")]
        pub(super) async fn load_markdown_core_ops() -> MarkdownCoreOps {
            split_bridge::build_core_ops::<App>()
        }
    }

    fn load_boxed() -> HookFuture {
        Box::pin(async {
            if split_bridge::has_core_ops() {
                return loader::load_workspace_markdown_module().await;
            }
            let mut core_fut = pin!(loader::load_markdown_core_ops());
            let mut module_fut = pin!(loader::load_workspace_markdown_module());
            let mut core_out: Option<MarkdownCoreOps> = None;
            let mut module_out: Option<HookModule> = None;
            let (ops, module) = poll_fn(|cx| {
                if core_out.is_none() {
                    match core_fut.as_mut().poll(cx) {
                        Poll::Ready(Ok(ops)) => core_out = Some(ops),
                        Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                        Poll::Pending => {}
                    }
                }
                if module_out.is_none() {
                    match module_fut.as_mut().poll(cx) {
                        Poll::Ready(Ok(module)) => module_out = Some(module),
                        Poll::Ready(Err(err)) => {
                            if let Some(ops) = core_out {
                                split_bridge::install_core_ops(ops);
                            }
                            return Poll::Ready(Err(err));
                        }
                        Poll::Pending => {}
                    }
                }
                match (core_out, module_out) {
                    (Some(ops), Some(module)) => Poll::Ready(Ok((ops, module))),
                    _ => Poll::Pending,
                }
            })
            .await?;
            split_bridge::install_core_ops(ops);
            Ok(module)
        })
    }

    fn poll(s: &mut App, tx: &mut Tx) -> bool {
        SPEC.poll(s, tx)
    }

    /// Wires the `jobs.poll`-backed `App::deliverer()` waker before Frame 0 with no poll system.
    pub(in super::super) fn setup_waker(s: &mut App, waker: Waker) {
        SPEC.setup_waker(s, waker);
    }

    pub(in super::super) fn on_close(s: &mut App) {
        SPEC.on_close(s);
    }
}
