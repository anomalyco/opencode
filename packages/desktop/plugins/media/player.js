const ui = require("@opencode/ui");
const rates = [0.5, 0.75, 1, 1.25, 1.5, 1.75, 2];

// A replay of the same file owns a new run. A late completion or menu choice
// from the previous run must never change the new player.
function step(current, event) {
    if (event.type === "finished") {
        if (current.run !== event.run) return null;
        return { next: event.ok ? { status: "idle" } : { status: "failed", src: current.src } };
    }
    if (event.type === "stop") return { next: { status: "idle" } };
    if (current.src === event.src && current.status === "playing") {
        if (!event.canPause) return { next: { status: "idle" } };
        return { next: { ...current, status: "paused" }, effect: "pause" };
    }
    if (current.src === event.src && current.status === "paused") {
        return { next: { ...current, status: "playing" }, effect: "resume" };
    }
    return { next: { status: "playing", src: event.src, run: {} }, effect: "play" };
}

async function dispatch(env, event) {
    const previous = env.state.playback.run;
    const transition = step(env.state.playback, event);
    if (!transition) return;
    const { next, effect } = transition;
    const run = next.run;
    env.state.playback = next;
    if (previous && previous !== run) {
        previous.watch.Disconnect();
        if (previous.timer != null) clearTimeout(previous.timer);
        if (previous.video != null) {
            previous.changes.Disconnect();
            env.Video.Release(previous.video);
        } else if (event.type !== "finished") {
            env.Audio.Stop();
        }
    }
    env.changed.Fire();
    if (effect === "pause") return run.video != null ? env.Video.Pause(run.video) : env.Audio.Pause();
    if (effect === "resume") return run.video != null ? env.Video.Play(run.video) : env.Audio.Resume();
    if (effect !== "play") return;

    run.watch = env.Sessions.RoutedChanged.Connect((session) => {
        if (env.state.playback.run !== run) return;
        if (!session || session.id !== env.state.session || session.serverId !== env.state.server) {
            dispatch(env, { type: "stop" });
        }
    });
    if (event.kind === "audio") {
        const ok = await env.Audio.PlayFileAsync(next.src).catch(() => false);
        return dispatch(env, { type: "finished", run, ok });
    }
    run.video = env.Video.Open(next.src, { playing: true });
    if (run.video == null) return dispatch(env, { type: "finished", run, ok: false });
    function update(id) {
        if (id !== run.video || env.state.playback.run !== run) return;
        const { status } = env.Video.State(id);
        if (status === "ended" || status === "failed") {
            dispatch(env, { type: "finished", run, ok: status === "ended" });
        }
    }
    run.changes = env.Video.Changed.Connect(update);
    update(run.video);
}

function clock(time) {
    const seconds = Math.floor(time);
    const minutes = Math.floor(seconds / 60);
    const hours = Math.floor(minutes / 60);
    const prefix = hours ? `${hours}:${String(minutes % 60).padStart(2, "0")}` : minutes;
    return `${prefix}:${String(seconds % 60).padStart(2, "0")}`;
}

function controls(env, item, expanded, button) {
    const key = expanded ? "expanded" : item.id;
    const current = env.state.playback;
    const run = current.run;
    const position = run.video != null ? env.Video.State(run.video) : env.Audio.Position();
    // Only a rendered player asks for another sample. The card and its expanded
    // view share both the native player and the timer.
    if ((current.status === "playing" || !position?.duration) && run.timer == null) {
        run.timer = setTimeout(() => {
            run.timer = null;
            if (env.state.playback.run === run) env.changed.Fire();
        }, 250);
    }
    if (!position) return null;
    const { time, duration, rate } = position;
    const speed = env.I18n.T("rune.video.speed");
    const label = `${rate}×`;
    const speedKey = `media-rate-${key}`;
    return ui.col({ w: "full", px: 8, pb: 5, gap: 1 }, [
        ui.row({ w: "full", h: 26, align: "center", gap: 4, dir: "ltr" }, [
            button,
            ui.text(`${clock(time)} / ${duration ? clock(duration) : "–:––"}`, {
                size: 12, lineHeight: 16, color: "text-base", tabular: true, noWrap: true, shrink: true, minW: 0,
            }),
            ui.row({ grow: 1 }, []),
            run.video != null && !expanded ? ui.iconButton({
                key: `media-expand-${key}`, icon: "outline-expand", label: env.I18n.T("expand"), size: "small", variant: "ghost-muted",
                onPress: () => env.Dialog.Open("video", item),
            }) : null,
            ui.row({
                key: speedKey, h: 24, px: 4, gap: 3, align: "center", radius: 5, hover: "surface-hover",
                role: "button", label: `${speed}: ${label}`, menuTrigger: true,
                async onPress() {
                    const items = rates.map((r) => ({ id: String(r), title: `${r}×`, checked: r === rate }));
                    const picked = await env.Menu.OpenAsync({ anchorKey: speedKey, label: speed, items, minWidth: 100 });
                    if (!picked || env.state.playback.run !== run) return;
                    if (run.video != null) env.Video.SetRate(run.video, Number(picked));
                    else env.Audio.SetRate(Number(picked));
                    env.changed.Fire();
                },
            }, [
                ui.text(label, { size: 12, lineHeight: 16, color: "text-chrome" }),
                ui.icon("select-chevron", { size: 12, color: "icon-weak" }),
            ]),
        ]),
        ui.row({ w: "full", px: 4, h: 18, align: "center", dir: "ltr" }, [
            ui.slider({
                key: `media-seek-${key}`, w: "full", size: "small", help: env.I18n.T("rune.video.seek"),
                value: time, max: duration, disabled: !duration,
                onChange(event) {
                    if (env.state.playback.run !== run) return;
                    if (run.video != null) env.Video.Seek(run.video, event.numberValue);
                    else env.Audio.Seek(event.numberValue);
                    env.changed.Fire();
                },
            }),
        ]),
    ]);
}

function player(env, item, expanded = false) {
    const src = item.file.clip;
    const kind = item.type;
    const current = env.state.playback;
    const status = current.src === src ? current.status : "idle";
    const canPause = kind === "video" || env.App.Platform !== "linux";
    const playing = status === "playing";
    const icon = playing ? (canPause ? "pause" : "stop") : "play";
    const help = status === "paused" ? "resume" : status === "failed" ? "retry" : icon;
    const press = () => dispatch(env, { type: "toggle", src, kind, canPause });
    const typeIcon = kind === "video" ? "video-camera" : "waveform";
    const bar = canPause && (playing || status === "paused") ? controls(env, item, expanded, ui.iconButton({
        key: `media-toggle-${expanded ? "expanded" : item.id}`, icon, label: env.I18n.T(help), size: "small", onPress: press,
    })) : null;
    // Separate identities keep Rune from morphing the play button into the seek bar.
    const face = bar ? ui.col({ key: "player", w: "full", h: "full", gap: 4 }, [
        ui.row({ w: "full", grow: 1, minH: 0, center: true }, [
            kind === "video" ? ui.video({ video: current.run.video, w: "full", h: "full", fit: "contain", label: item.file.name })
                : ui.icon(typeIcon, { size: 32, color: "icon-weak" }),
        ]),
        bar,
    ]) : ui.row({ key: "poster", w: "full", h: "full", center: true }, [
        ui.row({ pin: { left: 10, top: 10 } }, [ui.icon(typeIcon, { size: 16, color: "icon-weak" })]),
        ui.row({ w: 38, h: 38, radius: 19, center: true, fill: playing ? "accent" : "surface-4" }, [
            ui.icon(icon, { size: 18, color: playing ? "icon-on-accent" : "icon-strong" }),
        ]),
    ]);
    return {
        face, help, press,
        info: status === "idle" ? null : env.I18n.T(status === "failed" ? "playFailed" : status),
    };
}

module.exports = { dispatch, player };
