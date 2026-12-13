import { existsSync } from "node:fs"
import { join } from "node:path"
import { dialog } from "electron"
import { Effect, Exit, Schema, Scope } from "effect"
import { builtinMainContext } from "@opencode/plugin/gui/builtin"
import { MenubarItem, type Plugin } from "@opencode/plugin/gui/main"
import { Updater } from "@opencode/plugin/gui/updater"
import { UpdaterPreferences } from "./contract"
import { logContext } from "./log"
import { make } from "./machine"

const setup: Plugin.MainSetup = async (ctx) => {
  const builtin = builtinMainContext(ctx)
  const build = ctx.app
  const lifecycle = builtin.lifecycle
  // electron-updater reads its feed from app-update.yml. Distro packages that update the app themselves (such as the
  // AUR's opencode-desktop-bin) delete it, and every check would then fail.
  const enabled = build.packaged && existsSync(join(process.resourcesPath, "app-update.yml"))
  // Holds no resources, so it needs no cleanup.
  const context = logContext(ctx.log.write)
  const runPromise = Effect.runPromiseWith(context)
  const runFork = Effect.runForkWith(context)

  if (build.packaged && !enabled) runFork(Effect.logInfo("auto updater disabled, app-update.yml is missing"))

  // The update main staged for the next start; stored before in the updater's settings file.
  const ready = builtin.storage.store("ready", {
    schema: Schema.NullOr(Schema.Struct({ version: Schema.String })),
    initial: null,
    from: { settings: "ready", file: "opencode.updater" },
  })

  // Opt-out preference: check for updates at launch and every 10 minutes. Networks that block the update service
  // would otherwise see a failed connection every 10 minutes; the menu and Settings still check on request.
  const autoCheck = ctx.storage.store("autoCheck", {
    schema: Schema.Boolean,
    initial: true,
  })

  // Opt-in preference: install a downloaded update automatically when the app quits.
  const installOnQuit = ctx.storage.store("installOnQuit", {
    schema: Schema.Boolean,
    initial: false,
  })

  const publishPreferences = { changed: () => {} }

  // electron-updater loads only in packaged builds with a feed, after the first window is up.
  const platform = enabled
    ? await import("./platform").then((module) =>
        runPromise(
          module.make(build.channel, {
            installOnQuit: installOnQuit.value,
            onQuitPendingChanged: () => publishPreferences.changed(),
          }),
        ),
      )
    : undefined

  if (ctx.signal.aborted) return
  const scope = Scope.makeUnsafe()
  ctx.onCleanup(() => runPromise(Scope.close(scope, Exit.void)))
  const publish = { changed: () => {} }

  const preferences = ctx.provide(UpdaterPreferences, {
    state: () => ({
      autoCheck: autoCheck.value,
      installOnQuit: installOnQuit.value,
      pendingQuitInstall: platform?.isPendingQuitInstall() ?? false,
    }),
    setAutoCheck: (value) => {
      autoCheck.set(value)
      preferences.changed()
    },
    setInstallOnQuit: (value) => {
      installOnQuit.set(value)
      platform?.setInstallOnQuit(value)
      preferences.changed()
    },
  })

  publishPreferences.changed = () => preferences.changed()

  const updater = await runPromise(
    make({
      currentVersion: build.version,
      platform,
      automaticChecks: () => autoCheck.value,
      // The updater stays active through the handoff, so a failed install returns to a state the user can retry.
      restart: (handoff) =>
        Effect.tryPromise({
          try: () => lifecycle.restart(() => runPromise(handoff)),
          catch: (error) => error,
        }),
      persistence: {
        get: Effect.sync(() => ready.value ?? undefined),
        set: (value) => Effect.sync(() => ready.set(value)),
        clear: Effect.sync(() => ready.set(null)),
      },
      changed: () => publish.changed(),
    }).pipe(Scope.provide(scope)),
  )

  const provider = ctx.provide(Updater, {
    state: () => updater.state(),
    check: () => runPromise(updater.check),
    install: () => runPromise(updater.install),
  })

  publish.changed = () => provider.changed()

  const show = Effect.gen(function* () {
    const state = yield* updater.check

    if (state.status === "error") {
      yield* promise(() =>
        dialog.showMessageBox({
          type: "error",
          message: ctx.t("dialog.checkFailed.message"),
          title: ctx.t("dialog.checkFailed.title"),
        }),
      )

      return
    }

    if (state.status === "up-to-date") {
      yield* promise(() =>
        dialog.showMessageBox({
          type: "info",
          message: ctx.t("dialog.upToDate.message"),
          title: ctx.t("dialog.upToDate.title"),
        }),
      )

      return
    }

    if (state.status !== "ready") return

    const response = yield* promise(() =>
      dialog.showMessageBox({
        type: "info",
        message: ctx.t("dialog.ready.message", { version: state.version }),
        title: ctx.t("dialog.ready.title"),
        buttons: [ctx.t("dialog.restart"), ctx.t("dialog.later")],
        defaultId: 0,
        cancelId: 1,
      }),
    )

    // A failed install returns the updater to ready, so the user can retry from the menu.
    if (response.response === 0)
      yield* updater.install.pipe(
        Effect.catch((error) => Effect.logWarning("update install failed", { message: error.message })),
      )
  })

  ctx.add(
    MenubarItem,
    (): MenubarItem => ({
      menu: "app",
      id: "check",
      label: ctx.t("menu.check"),
      after: "about",
      enabled: () => enabled,
      run(window) {
        // Beta builds check in the focused window, which reports the result in-app.
        if (build.channel !== "beta") return void runFork(show)

        if (window) provider.emit("check", null, window.id)
      },
    }),
  )
}

function promise<A>(evaluate: () => Promise<A>) {
  return Effect.tryPromise(evaluate).pipe(Effect.orDie)
}

export default setup
