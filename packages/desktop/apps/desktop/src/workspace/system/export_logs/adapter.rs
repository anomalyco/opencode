//! Desktop host adapter implementing `ExportLogsHost` for `App`, slot ownership, and the
//! `settings.json` projection over `opencode-feature-settings`.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
mod imp {
    use opencode_kernel::Slot;

    use crate::App;

    #[derive(Default)]
    pub(crate) struct ExportLogs;

    pub(crate) static EXPORT_LOGS: Slot<ExportLogs> = Slot::new();

    pub(crate) fn poll(_: &mut App) -> bool {
        false
    }

    impl App {
        pub(crate) fn export_logs(&mut self) {}
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::path::PathBuf;

    use opencode_feature_export_logs::host::{
        BrowserSnapshot, BuildInfo, ExportLogsHost, ExportPaths, FailedApply, InstalledRelease,
        PluginEntry, PluginsSnapshot, PreviousExit, ReadFile, ServerEntry, ServersSnapshot,
        SettingsSnapshot, UpdaterDiagnostic, UpdaterStoreDiagnostic, WindowSnapshot, WorkerHooks,
    };
    #[cfg(feature = "perf-monitor")]
    use opencode_feature_export_logs::host::{MaintenanceReclaim, PerfSnapshot};
    use opencode_feature_export_logs::{ExportLogs, sanitize_safe_id};
    use opencode_feature_settings::{CODE_FONTS, Choice, Settings, TERMINAL_FONTS, UI_FONTS};
    use opencode_kernel::Slot;
    use rune::{Tracked, Waker};
    use serde_json::{Map, Value, json};

    use crate::App;
    #[cfg(feature = "perf-monitor")]
    use crate::Route;
    use crate::launch::last_exit::{
        self, FLAG_HEAP_ALLOC, FLAG_OS_EXCEPTION, FLAG_PANIC, Previous, RECORD_BYTES, Reason,
    };
    use crate::plugin_host::{Life, Tier};
    use crate::status_toast;
    use crate::updater::DiagnosticSnapshot;

    /// Per-window export-logs state machine slot.
    pub(crate) static EXPORT_LOGS: Slot<ExportLogs> = Slot::new();

    impl App {
        /// Captures lightweight diagnostic snapshots on the UI thread, writes the anonymized debug
        /// archive off-thread, reveals it in the file manager, and reports status via toasts.
        pub(crate) fn export_logs(&mut self) {
            opencode_feature_export_logs::start(self);
        }
    }

    /// Polls an in-flight log export; does zero work while idle.
    pub(crate) fn poll(s: &mut App) -> bool {
        opencode_feature_export_logs::poll(s)
    }

    impl ExportLogsHost for App {
        fn state_untracked(&self) -> &ExportLogs {
            self.kernel.slots.untracked(&EXPORT_LOGS)
        }

        fn state_mut(&mut self) -> &mut ExportLogs {
            self.kernel.slots.get_mut(&EXPORT_LOGS)
        }

        fn export_paths(&self) -> Option<ExportPaths> {
            let downloads = crate::dirs::downloads()?;
            Some(ExportPaths {
                downloads,
                data_dir: crate::dirs::data(),
                logs_dir: crate::dirs::logs(),
                updates_dir: crate::dirs::updates(),
                home: crate::dirs::home(),
            })
        }

        fn now_ms(&self) -> i64 {
            *self.now_ms
        }

        fn format_iso(&self, ms: f64) -> String {
            crate::motion_log::iso(ms)
        }

        fn waker(&self) -> Option<Waker> {
            (*self.waker).clone()
        }

        fn worker_hooks(&self) -> WorkerHooks {
            WorkerHooks {
                build: BuildInfo {
                    name: crate::launch::window_title(),
                    version: crate::updater::build_version(),
                    channel: crate::updater::build_channel(),
                    commit: crate::updater::build_commit(),
                },
                last_exit_record_bytes: RECORD_BYTES as u64,
                decode_last_exit,
                format_utc_iso: last_exit::format_utc_iso,
                read_updater_store,
                suppress_reveal,
            }
        }

        fn window_snapshot(&self) -> WindowSnapshot {
            let win_id = Tracked::untracked(&self.window).id.clone();
            let display_hz = self
                .kernel
                .slots
                .try_untracked(&crate::app::DISPLAY_HZ)
                .and_then(|d| d.0.get());
            WindowSnapshot {
                handle: crate::windows::handle(&win_id),
                display_hz,
                window_scale: crate::windows::view_scale(self),
                window_count: crate::windows::host_window_count(),
            }
        }

        fn settings_snapshot(&self) -> SettingsSnapshot {
            SettingsSnapshot {
                json: build_settings_json(&self.settings),
                theme: self.settings.theme.clone(),
                text_renderer: self.settings.text_renderer.name(),
                scheme: self.settings.scheme.name(),
                reduce_motion: self.settings.reduce_motion.name(),
                screen_reader: self.settings.screen_reader.name(),
            }
        }

        fn plugins_snapshot(&self) -> PluginsSnapshot {
            let plugins = Tracked::untracked(&self.plugins);
            let installed = plugins
                .list
                .iter()
                .map(|p| {
                    let tier = match p.tier {
                        Tier::Dev => "dev",
                        Tier::Override => "override",
                        Tier::Bundled => "bundled",
                        Tier::User => "installed",
                        Tier::Package => "package",
                    };
                    let (status, enabled, has_error) = match &p.life {
                        Life::Discovered => ("discovered", true, false),
                        Life::Refused(_) => ("refused", false, true),
                        Life::AwaitingTrust => ("awaiting_trust", false, false),
                        Life::Disabled => ("disabled", false, false),
                        Life::Dormant => ("dormant", true, false),
                        Life::Loading => ("loading", true, false),
                        Life::Running(_) => ("running", true, false),
                        Life::Reloading(_) => ("reloading", true, false),
                        Life::Errored { .. } => ("errored", true, true),
                    };
                    PluginEntry {
                        id: p.manifest.id.clone(),
                        version: p.manifest.version.clone(),
                        tier,
                        status,
                        enabled,
                        has_error,
                        failed_slots_count: p.half.failed.borrow().len(),
                        memory_bytes: p.memory_bytes(),
                    }
                })
                .collect();
            PluginsSnapshot {
                dark: plugins.dark.get(),
                installed,
                console_lines: crate::plugin_host::console::lines(self),
            }
        }

        fn servers_snapshot(&self) -> ServersSnapshot {
            let entries = crate::servers::registry::list(self);
            let listed = crate::servers::runtime::listed();
            let entries = entries
                .into_iter()
                .map(|entry| {
                    let key = entry.key();
                    let signed_out = listed.iter().any(|l| l.key == key && l.signed_out);
                    let health = crate::servers::health::get(&key);
                    ServerEntry {
                        conn: entry.conn,
                        signed_out,
                        health,
                    }
                })
                .collect();
            ServersSnapshot {
                entries,
                local_server_disabled: crate::servers::local_server_disabled(),
                sidecar_managed: crate::servers::sidecar::managed(),
                cached_cli_version: crate::servers::sidecar::cached_cli_version(),
            }
        }

        fn browser_snapshot(&self) -> BrowserSnapshot<'_> {
            let browser = Tracked::untracked(&self.workspace_panes.browser);
            BrowserSnapshot {
                host: &browser.host,
                pane_count: browser.panel_surfaces.try_borrow().map_or(0, |ps| ps.len()),
                tab_group_count: browser.session_tabs.len(),
            }
        }

        fn previous_exit(&self) -> Option<PreviousExit> {
            last_exit::peek_previous().map(map_previous_exit)
        }

        fn updater_diagnostic(&self) -> UpdaterDiagnostic {
            map_updater_diagnostic(crate::updater::diagnostic_snapshot(self))
        }

        #[cfg(feature = "perf-monitor")]
        fn perf_snapshot(&self) -> PerfSnapshot {
            let snap = crate::shell::perf::snapshot_for_export(self);
            let plugins = Tracked::untracked(&self.plugins);
            let (plugin_memo_hits, plugin_renders) = (plugins.hits.get(), plugins.renders.get());
            let running_plugin_count = plugins.running().count();
            let plugins_vm_bytes: u64 =
                plugins.list.iter().map(|pl| pl.memory_bytes() as u64).sum();
            let route_kind = if self.window.is_settings() || self.settings_open() {
                "settings"
            } else {
                match *Tracked::untracked(&self.route) {
                    Route::Home => "home",
                    Route::Draft(_) => "draft",
                    Route::Session { .. } => "session",
                    Route::Automations => "automations",
                }
            };
            let window_kind = match self.window.kind {
                crate::windows::Kind::Main => "main",
                crate::windows::Kind::Settings => "settings",
            };
            let last_maintenance_reclaim = crate::shell::perf::maintenance_reclaim_for_window(self)
                .map(|r| MaintenanceReclaim {
                    at_ms: r.at_ms_since(rune_perf_monitor::ui::launch_origin()),
                    kind: r.kind.as_str(),
                    delta_bytes: r.delta_bytes,
                    primary_delta_bytes: r.primary_delta_bytes,
                    commit_delta_bytes: r.commit_delta_bytes,
                    heap_live_delta_bytes: r.heap_live_delta_bytes,
                    count: r.count,
                });
            let dep_stamps =
                crate::plugin_host::ui::dep_stamps::report(plugin_renders, plugin_memo_hits)
                    .and_then(|r| {
                        let mut buf = Vec::new();
                        r.write_json(&mut buf).ok()?;
                        let text = std::str::from_utf8(&buf).ok()?;
                        serde_json::from_str::<Value>(text).ok()
                    });
            PerfSnapshot {
                panel: snap.panel(),
                observed: snap.window.observed,
                pose_telemetry: snap.window.pose_telemetry,
                fast_paths: snap.window.fast_paths.clone(),
                pub_version: crate::shell::perf::pub_version(self),
                panel_open: crate::shell::perf::active_edge(self).is_some(),
                dark: plugins.dark.get(),
                tab_count: Tracked::untracked(&self.tabs).len(),
                route_kind,
                window_kind,
                plugin_memo_hits,
                plugin_renders,
                running_plugin_count,
                plugins_vm_bytes,
                server_count: crate::servers::runtime::listed().len(),
                last_maintenance_reclaim,
                dep_stamps,
            }
        }

        fn toast_waiting(&mut self, title: &str) -> u64 {
            status_toast::waiting(self, title)
        }

        fn toast_dismiss(&mut self, id: u64) {
            status_toast::dismiss_id(self, id);
        }

        fn toast_fail(&mut self, title: &str, description: &str) {
            status_toast::fail(self, title, description);
        }

        fn toast_fail_error(&mut self, title: &str, error: &str) {
            status_toast::fail(self, title, status_toast::plain(error));
        }

        fn toast_done(&mut self, title: &str, reveal_label: &str, path: PathBuf) {
            let (title, description) =
                status_toast::noted(self, title.to_owned(), path.display().to_string());
            let entry = status_toast::Entry {
                icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
                action: Some(status_toast::ToastAction::Reveal(
                    reveal_label.to_owned(),
                    path,
                )),
                ..status_toast::Entry::new(title, description, false)
            };
            status_toast::show(self, entry, Some(status_toast::DURATION));
        }
    }

    fn suppress_reveal() -> bool {
        crate::headless() || crate::dirs::rooted()
    }

    fn decode_last_exit(bytes: &[u8]) -> Option<PreviousExit> {
        let arr: [u8; RECORD_BYTES] = bytes.try_into().ok()?;
        last_exit::decode_record(&arr, false).map(|(prev, _)| map_previous_exit(prev))
    }

    fn map_previous_exit(prev: Previous) -> PreviousExit {
        match prev {
            Previous::Clean => PreviousExit::Clean,
            Previous::Interrupted {
                pid: _,
                seq,
                recorded_at_ms,
            } => PreviousExit::Interrupted {
                seq,
                recorded_at_ms,
            },
            Previous::Ended {
                reason,
                flags,
                code,
                pid: _,
                requested_bytes,
                avail_commit_bytes,
                seq,
                session_hash: _,
                consecutive,
                opened_home,
                recorded_at_ms,
            } => PreviousExit::Ended {
                reason: match reason {
                    Reason::OutOfMemory => "out_of_memory",
                    Reason::StackOverflow => "stack_overflow",
                    Reason::Fatal => "fatal",
                },
                flag_kind: match flags {
                    FLAG_HEAP_ALLOC => "heap_alloc",
                    FLAG_OS_EXCEPTION => "os_exception",
                    FLAG_PANIC => "panic",
                    _ => "unknown",
                },
                code,
                is_os_exception: flags == FLAG_OS_EXCEPTION,
                requested_bytes,
                avail_commit_bytes: (avail_commit_bytes != u64::MAX).then_some(avail_commit_bytes),
                seq,
                consecutive,
                opened_home,
                recorded_at_ms,
            },
        }
    }

    fn map_updater_diagnostic(snap: DiagnosticSnapshot) -> UpdaterDiagnostic {
        UpdaterDiagnostic {
            phase: snap.phase,
            version: snap.version,
            staging_version: snap.staging_version,
            stage: snap.stage,
            progress: snap.progress,
            bytes_downloaded: snap.bytes_downloaded,
            total_bytes: snap.total_bytes,
            has_error: snap.has_error,
            start_decision: snap.start_decision,
            suppressed: snap.suppressed,
            auto_check: snap.auto_check,
            install_on_quit: snap.install_on_quit,
            supports_install_on_quit: snap.supports_install_on_quit,
            custom_feed_configured: snap.custom_feed_configured,
        }
    }

    fn read_updater_store(read_file: ReadFile) -> Option<UpdaterStoreDiagnostic> {
        crate::updater::read_store_diagnostic_with(read_file).map(|s| UpdaterStoreDiagnostic {
            ready_version: s.ready_version,
            installed_release: s.installed_release.map(|r| InstalledRelease {
                version: r.version,
                sequence: r.sequence,
                has_sha256: r.has_sha256,
            }),
            has_staged_bundle: s.has_staged_bundle,
            has_installed_bundle: s.has_installed_bundle,
            failed_apply: s.failed_apply.map(|f| FailedApply {
                version: f.version,
                count: f.count,
                kind: f.kind,
            }),
        })
    }

    /// Builds `settings.json` strictly from an explicit typed allowlist of safe non-PII
    /// appearance, editor, layout, and perf fields (never starting from raw `Settings::to_json()`).
    fn build_settings_json(st: &Settings) -> Value {
        let ui_font = if st.ui_font_name.is_empty() {
            UI_FONTS[st.ui_font.min(UI_FONTS.len() - 1)].name
        } else {
            UI_FONTS
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(&st.ui_font_name))
                .map_or("<custom>", |f| f.name)
        };
        let code_font = if st.code_font_name.is_empty() {
            CODE_FONTS[st.code_font.min(CODE_FONTS.len() - 1)].name
        } else {
            CODE_FONTS
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(&st.code_font_name))
                .map_or("<custom>", |f| f.name)
        };
        let terminal_font = TERMINAL_FONTS
            .get(st.terminal_font)
            .copied()
            .unwrap_or(TERMINAL_FONTS[0]);
        let terminal_font_custom = !st.terminal_font_name.is_empty()
            && !TERMINAL_FONTS
                .iter()
                .any(|f| f.eq_ignore_ascii_case(&st.terminal_font_name));
        let theme = sanitize_safe_id(&st.theme, 64).unwrap_or_else(|| "<custom>".to_owned());
        let language = st
            .language
            .as_deref()
            .filter(|l| opencode_i18n::locales().iter().any(|loc| loc.id() == *l));

        let mut s = Map::with_capacity(57);
        s.insert("appearance".into(), st.scheme.name().into());
        s.insert("theme".into(), theme.into());
        s.insert("reduceMotion".into(), st.reduce_motion.name().into());
        s.insert("screenReader".into(), st.screen_reader.name().into());
        s.insert("textRenderer".into(), st.text_renderer.name().into());
        s.insert("uiFont".into(), ui_font.into());
        s.insert("codeFont".into(), code_font.into());
        s.insert("terminalFont".into(), terminal_font.into());
        s.insert("terminalFontCustom".into(), terminal_font_custom.into());
        s.insert("pinchZoom".into(), st.pinch_zoom.into());
        s.insert("readability".into(), st.readability().into());
        s.insert("smoothTimelineV2".into(), st.smooth_timeline().into());
        s.insert("styledMenus".into(), st.styled_menus().into());
        s.insert("timelineTiles".into(), st.timeline_tiles().into());
        s.insert(
            "effectiveTabLayout".into(),
            st.effective_tab_layout().name().into(),
        );
        s.insert("sharedSidePanel".into(), st.shared_side_panel.into());
        s.insert("dictationKeepUnfocused".into(), st.dictation_keep_unfocused.into());
        s.insert("mobileDiffWrap".into(), st.mobile_diff_wrap.into());
        s.insert(
            "mobileTitlebarPosition".into(),
            st.mobile_titlebar.name().into(),
        );
        s.insert("snoozeTabs".into(), st.snooze_tabs().into());
        s.insert(
            "newNavigation".into(),
            json!({
                "mode": st.new_navigation.mode.name(),
                "sidebarSort": st.new_navigation.sidebar_sort.name(),
                "groupBy": st.new_navigation.group_by.name(),
                "manualGroupBy": st.new_navigation.manual_group_by.name(),
                "needsAttentionOnly": st.new_navigation.needs_attention_only,
                "rowDetails": st.new_navigation.row_details.name(),
                "subagents": st.new_navigation.subagents,
                "archived": st.new_navigation.archived,
                "runningAtBottom": st.new_navigation.running_at_bottom,
            }),
        );
        s.insert("showAgentPicker".into(), st.show_agent.into());
        s.insert("foldUserMessages".into(), st.fold_user.into());
        s.insert("followUpBehavior".into(), st.follow_up.name().into());
        s.insert(
            "newCodeModeTimeline".into(),
            st.new_code_mode_timeline().into(),
        );
        s.insert("transcriptMedia".into(), st.transcript_media().into());
        s.insert("modelRoles".into(), st.model_roles().into());
        s.insert("timelineDetail".into(), st.timeline_detail.to_json());
        s.insert("timelineWidth".into(), st.timeline_width.name().into());
        s.insert(
            "backgroundActivity".into(),
            st.background_activity.name().into(),
        );
        s.insert("showTurnDiffs".into(), st.turn_diffs.into());
        s.insert("wrapCodeBlocks".into(), st.wrap_code_blocks.into());
        s.insert(
            "scrollToBottomOnSubmit".into(),
            st.scroll_to_bottom_on_submit.into(),
        );
        s.insert("fileLinks".into(), st.file_links.name().into());
        s.insert("spellcheck".into(), st.spellcheck.into());
        s.insert(
            "spellcheckLanguageCount".into(),
            st.spellcheck_languages.len().into(),
        );
        s.insert("language".into(), language.map_or(Value::Null, Value::from));
        s.insert(
            "terminal".into(),
            json!({
                "placement": st.terminal_placement.name(),
                "optionAsMeta": st.terminal_option_meta,
                "marksCount": st.terminal_marks.len(),
                "leaderKeySet": st.terminal_leader_key().is_some(),
            }),
        );
        s.insert(
            "workspaces".into(),
            json!({
                "startIn": st.start_in.name(),
                "worktree": st.worktree.name(),
                "lastUsedCount": st.last_used.len(),
            }),
        );
        s.insert("developer".into(), json!({ "rewind": st.record_glitches }));
        s.insert("keepServiceRunning".into(), st.keep_service_running.into());
        s.insert("disableLocalServer".into(), st.disable_local_server.into());
        s.insert("keepScreenActive".into(), st.keep_screen_active.into());
        s.insert("notifications".into(), st.notify.to_json());
        s.insert("soundsInterfaceEnabled".into(), st.sounds.interface.into());
        s.insert(
            "permissions".into(),
            json!({
                "autoApprove": st.auto_accept,
                "projectOverridesCount": st.project_auto_accept.len(),
            }),
        );
        s.insert("customKeybindsCount".into(), st.keybinds.len().into());
        json!({ "schema": "opencode.export.settings.v1", "settings": Value::Object(s) })
    }
}

pub(crate) use imp::{EXPORT_LOGS, poll};
