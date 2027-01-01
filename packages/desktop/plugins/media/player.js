const ui = require("@opencode/ui");
const rates = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 1.75, 2];

// A replay of the same file owns a new run. A late completion or menu choice
// from the previous run must never change the new player.
function step(current, event) {
    if (event.type === "finished") {
        if (current.run !== event.run) return null;
        return { next: event.ok ? { status: "idle" } : { status: "failed", src: current.src } };
    }
    if (event.type === "stop") return { next: { status: "idle" } };
    if (event.type === "sound") {
        if (current.run !== event.run) return null;
        const restore = event.committed && event.value > 0 ? event.value : current.sound.restore;
        const sound = { level: event.value, restore };
        return { next: { ...current, sound }, effect: "sound" };
    }
    if (event.type === "seek") {
        if (current.run !== event.run) return null;
        const { status, run, src, sound } = current;
        const resume = status === "scrubbing" ? current.resume : status;
        if (event.committed) {
            return { next: { status: resume, run, src, sound }, effect: status === "scrubbing" && resume === "playing" ? "seekResume" : "seek" };
        }
        return {
            next: { status: "scrubbing", run, src, sound, resume, time: event.time },
            effect: status === "playing" ? "pause" : "preview",
        };
    }
    if (current.src === event.src && current.status === "scrubbing") return null;
    if (current.src === event.src && current.status === "playing") {
        if (!event.canPause) return { next: { status: "idle" } };
        return { next: { ...current, status: "paused" }, effect: "pause" };
    }
    if (current.src === event.src && current.status === "paused") {
        return { next: { ...current, status: "playing" }, effect: "resume" };
    }
    return { next: { status: "playing", src: event.src, run: {}, sound: { level: 1, restore: 1 } }, effect: "play" };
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
    if (effect === "sound") {
        const muted = next.sound.level === 0;
        if (run.video == null) return env.Audio.SetVolume(next.sound.level);
        if (!muted) env.Video.SetVolume(run.video, next.sound.level);
        return env.Video.SetMuted(run.video, muted);
    }
    if (effect === "pause") {
        if (run.video != null) env.Video.Pause(run.video);
        else env.Audio.Pause();
    }
    if (next.status === "scrubbing") {
        // Show video frames as the thumb moves. Keep audio silent until release.
        if (run.video != null) env.Video.Seek(run.video, next.time);
        return;
    }
    if (effect === "seek" || effect === "seekResume") {
        if (run.video != null) env.Video.Seek(run.video, event.time);
        else env.Audio.Seek(event.time);
    }
    if (effect === "resume" || effect === "seekResume") return run.video != null ? env.Video.Play(run.video) : env.Audio.Resume();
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
        if ((status === "ended" && env.state.playback.status !== "scrubbing") || status === "failed") {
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

function controls(env, item, expanded, width, button) {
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
    const { duration, rate } = position;
    const time = current.status === "scrubbing" ? current.time : position.time;
    const speed = env.I18n.T("rune.video.speed");
    const label = `${rate}×`;
    const speedKey = `media-rate-${key}`;
    const muted = current.sound.level === 0;
    const expand = run.video != null && !expanded;
    const total = duration ? clock(duration) : "–:––";
    // Reserve space for the widest rate and both timestamps, even at the start.
    const extra = Math.max(0, total.length - 4);
    const showVolume = expanded || width >= (expand ? 246 : 228) + extra * 6;
    const compact = !expanded && width < (expand ? 230 : 205) + (showVolume ? 54 : 0) + extra * 16;
    const sound = (value, committed) => dispatch(env, { type: "sound", run, value, committed });
    return ui.col({ w: "full", px: 8, pb: 5, gap: 1, dir: "ltr" }, [
        ui.slider({
            key: `media-seek-${key}`, w: "full", size: "small", help: env.I18n.T("rune.video.seek"),
            value: time, max: duration, disabled: !duration,
            onChange: (event) => dispatch(env, { type: "seek", run, time: event.numberValue, committed: event.committed }),
        }),
        ui.row({ w: "full", h: 28, align: "center", gap: 2 }, [
            button,
            ui.text(compact ? `${clock(time)}\n/ ${total}` : `${clock(time)} / ${total}`, {
                size: compact ? 10 : 12, lineHeight: compact ? 13 : 16, color: "text-base", tabular: true, noWrap: !compact, shrink: true, minW: 0,
            }),
            ui.row({ grow: 1 }, []),
            ui.iconButton({
                key: `media-mute-${key}`, icon: muted ? "volume-off" : "volume",
                label: env.I18n.T(muted ? "rune.video.unmute" : "rune.video.mute"), size: "small", variant: "ghost",
                onPress: () => sound(muted ? current.sound.restore : 0, true),
            }),
            showVolume ? ui.slider({
                key: `media-volume-${key}`, w: expanded ? 72 : 48, size: "small", help: env.I18n.T("rune.video.volume"),
                value: current.sound.level, max: 1, step: 0.01,
                onChange: (event) => sound(event.numberValue, event.committed),
            }) : null,
            ui.row({
                key: speedKey, w: 54, h: 24, gap: 3, center: true, radius: 5, hover: "surface-hover",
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
            expand ? ui.iconButton({
                key: `media-expand-${key}`, icon: "outline-expand", label: env.I18n.T("expand"), size: "small", variant: "ghost-muted",
                onPress: () => env.Dialog.Open("video", item),
            }) : null,
        ]),
    ]);
}

function player(env, item, expanded = false, width = 0) {
    const src = item.file.clip;
    const kind = item.type;
    const current = env.state.playback;
    const active = current.status === "scrubbing" ? current.resume : current.status;
    const status = current.src === src ? active : "idle";
    const canPause = kind === "video" || env.App.Platform !== "linux";
    const playing = status === "playing";
    const icon = playing ? (canPause ? "pause" : "stop") : "play";
    const help = status === "paused" ? "resume" : status === "failed" ? "retry" : icon;
    const press = () => dispatch(env, { type: "toggle", src, kind, canPause });
    const typeIcon = kind === "video" ? "video-camera" : "waveform";
    const bar = canPause && (playing || status === "paused") ? controls(env, item, expanded, width, ui.iconButton({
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
