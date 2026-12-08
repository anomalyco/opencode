// @ts-check
// The plugin of the life machine (parity/machines/plugins.json), opencode-native script side, checked against
// the machine fixture and its frozen trace. A line in home.footer shows A or B, its build,
// then the pending keys while a sequence is pending. Life flip flips the line, Life throw throws, Life stall spins
// past the slice (stopped by the script budget), Life arm makes the next setup throw, Life dialog opens a
// prompt, Life confirm asks whether to flip the line, and Life alert flips it once it closes. With the option fail its
// setup throws, for the views machine. crates/tui/tests/all/plugin_machines.rs copies this file and rewrites `BUILD`
// to reload it.
import { define, show, text } from "opencode:plugin"
/** @import { CommandSpec } from "opencode:plugin" */

const BUILD = 1

export default define((setup) => {
  // The views machine: the setup fails as the plugin first loads, so its row is failed with an error.
  const options = /** @type {{ fail?: boolean } | null | undefined} */ (setup.options)
  if (options?.fail) {
    throw new Error("life setup fails as it loads")
  }
  // Storage outlives an activation, so an armed setup throws on the next enable, once.
  setup.storageKey("armed")
  const armed = /** @type {{ on?: boolean } | null | undefined} */ (setup.host.storageGet("armed"))
  if (armed?.on) {
    setup.host.storageSet("armed", { on: false })
    throw new Error("life setup armed to throw")
  }
  let side = "A"
  const flip = () => {
    side = side === "A" ? "B" : "A"
  }
  /**
   * @param {string} name
   * @param {string} title
   * @returns {CommandSpec}
   */
  const command = (name, title) => ({ name, title, palette: true })
  setup.command(command("life.flip", "Life flip"), () => {
    flip()
  })
  setup.command(command("life.throw", "Life throw"), () => {
    throw new Error("life command throws")
  })
  setup.command(command("life.stall", "Life stall"), () => {
    // Spin until the 100 ms ThreadCpu slice stops the call.
    while (true) {}
  })
  setup.command(command("life.arm", "Life arm"), (host) => {
    host.storageSet("armed", { on: true })
  })
  setup.command(command("life.dialog", "Life dialog"), async (host) => {
    await host.prompt({ title: "Life prompt" })
  })
  setup.command(command("life.confirm", "Life confirm"), async (host) => {
    if (await host.confirm({ title: "Life asks", message: "Flip the line?" })) {
      flip()
    }
  })
  setup.command(command("life.alert", "Life alert"), async (host) => {
    await host.alert({ title: "Life says", message: "The line flips as this closes." })
    flip()
  })
  setup.slot({ path: "home.footer" }, (read) => {
    const pending = read.keymapPending().map((part) => part.key)
    const keys = pending.length > 0 ? ` keys ${pending.join(" ")}` : ""
    return show(text(`life plugin: ${side} build ${BUILD}${keys}`))
  })
})
