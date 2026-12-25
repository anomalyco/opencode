// opencode:plugin: the plugin API module. The entry imports it before the plugin's modules, so it takes the host's
// functions from the run's global and seals them (`seal`) before any of the plugin's code runs: the plugin reaches them
// only through what this module exports.
const host = __opencode_host
host.seal()
const {
  clientKeys,
  done,
  fail,
  memoSame,
  next,
  parkDone,
  parkTry,
  rawChanged,
  rawClient,
  rawFetch,
  rawForeground,
  rawHost,
  rawLocate,
  rawOwner,
  rawRead,
  rawSetOwner,
  rawSetup,
  rawSleep,
  rawSnapshot,
  ready,
  regCodeBlock,
  regCommand,
  regLayer,
  regOnDispose,
  regOnEvent,
  regOnMount,
  regOnRouteMount,
  regRoute,
  regSlot,
  regStorageKey,
  regSurface,
  setCanWait,
  taskEnded,
} = host

export const contract = "2.0"
export const IMAGE_BOUNDS = "image-bounds"
export const FOCUS_INPUT = "focus-input"
export const FENCE_NODE = "fence-node"

export const KEEP = Object.freeze({ type: "keep" })
export const HIDE = Object.freeze({ type: "hide" })

const SLOTS = 64
const MAX_LOC_CACHE = 8
const CHANGED_LISTS = ["sessions", "lists", "messages", "locations"]
const handlers = []
// The promises of waits the host started, by its id; `dispatch` settles them.
const waits = new Map()
// Stamp-cached, deep-frozen snapshots for heavy reads; callers receive a shallow `.slice()` copy.
const snapshots = { models: new Map(), providers: new Map(), sessions: null, tabs: null }

function locKey(loc) {
  if (loc === undefined || loc === null) return ""
  if (typeof loc !== "object" || Array.isArray(loc) || typeof loc.directory !== "string") return null
  const ws = loc.workspace
  if (ws !== undefined && ws !== null && typeof ws !== "string") return null
  return ws === undefined || ws === null
    ? "0:" + loc.directory
    : "1:" + loc.directory.length + ":" + loc.directory + ":" + ws
}

function cachedList(slot, kind) {
  const hit = snapshots[slot]
  const res = rawSnapshot(kind, hit ? hit.stamp : 0)
  if (res === true) return hit.value.slice()
  snapshots[slot] = res[0] ? { stamp: res[0], value: res[1] } : null
  return res[1].slice()
}

function cachedCatalog(slot, kind, loc) {
  const key = locKey(loc)
  if (key === null) {
    const res = rawSnapshot(kind, 0, loc)
    return res === undefined ? undefined : res[1].slice()
  }
  const map = snapshots[slot]
  const hit = map.get(key)
  const res = rawSnapshot(kind, hit ? hit.stamp : 0, loc)
  if (res === undefined) {
    if (hit) map.delete(key)
    return undefined
  }
  if (res === true) return hit.value.slice()
  if (hit) {
    hit.stamp = res[0]
    hit.value = res[1]
  } else {
    if (map.size >= MAX_LOC_CACHE) map.delete(map.keys().next().value)
    map.set(key, { stamp: res[0], value: res[1] })
  }
  return res[1].slice()
}

// A wait's promise: `started` is its id, or why the host could not start it.
function wait(started) {
  if (typeof started === "string") return Promise.reject(hostError("HostError", started))
  return new Promise((resolve, reject) => waits.set(started, { resolve, reject }))
}

function hostError(name, message) {
  const err = new Error(message)
  err.name = name
  return err
}

// Each path of `client` calls its operation, and lists the paths under it.
function clientNode(prefix, node) {
  for (const key of clientKeys(prefix)) {
    const path = prefix ? prefix + "." + key : key
    let child = null
    Object.defineProperty(node, key, {
      enumerable: true,
      get: () => child || (child = clientNode(path, (input) => wait(rawClient(path, input)))),
    })
  }
  return Object.freeze(node)
}

export const client = clientNode("", {})
export const sleep = (ms) => wait(rawSleep(ms))

let activeHost = null

function isExpectedTaskError(err) {
  return err && typeof err === "object" && (err.name === "HostError" || err.name === "AbortError")
}

function registerHandler(fn, syncKind = null, origin = null) {
  const id = handlers.length
  handlers.push({
    fn,
    syncKind,
    origin: syncKind !== null ? origin || fn : null,
    stack: syncKind !== null ? new Error().stack || "" : "",
  })
  return id
}

function waitErrorStack(entry) {
  const loc = entry.origin ? rawLocate(Function.prototype.toString.call(entry.origin)) : undefined
  const name = entry.origin && entry.origin.name ? entry.origin.name : "<anonymous>"
  const frame = loc ? "    at " + name + " (" + loc + ")" : ""
  if (!frame) return entry.stack
  if (!entry.stack) return frame
  return frame + "\n" + entry.stack
}

// Always pass `changed` as a lazy facade backed by a bitmask and `rawChanged(field)` instead of guessing arity
// from `fn.length` (which stops at rest/default parameters and misses `...args` or `arguments`).
function makeChanged(flags) {
  if (flags === 1) return { all: true }
  if (flags === 0) return {}
  const c = {}
  if (flags & 1) c.all = true
  if (flags & 2) c.local = true
  if (flags & 4) c.size = true
  if (flags & 8) c.woken = true
  for (let i = 0; i < 4; i++) {
    if (flags & (16 << i)) {
      const idx = i
      let v
      Object.defineProperty(c, CHANGED_LISTS[idx], {
        enumerable: true,
        configurable: true,
        get() {
          return v !== undefined ? v : (v = rawChanged(idx))
        },
      })
    }
  }
  return c
}

function reportError(token, err) {
  if (err && typeof err === "object") {
    const name = typeof err.name === "string" ? err.name : "Error"
    const message = typeof err.message === "string" ? err.message : String(err)
    const stack = typeof err.stack === "string" ? err.stack : ""
    fail(token, name, message, stack)
    return
  }
  fail(token, "", String(err), "")
}

function reportTaskError(token, err) {
  if (isExpectedTaskError(err)) {
    taskEnded(err.name, typeof err.message === "string" ? err.message : String(err))
    if (token !== 0) done(token, undefined)
    return
  }
  reportError(token, err)
}

function dispatch(call) {
  if (call[1] < 0) {
    const asked = waits.get(call[2])
    waits.delete(call[2])
    if (asked) call[3] ? asked.resolve(call[4]) : asked.reject(hostError(call[5], call[4]))
    return
  }
  const token = call[0]
  const entry = handlers[call[1]]
  setCanWait(entry.syncKind === null)
  try {
    const value = entry.fn(call[2], call[3], call[4])
    if (value && typeof value.then === "function") {
      if (entry.syncKind) {
        fail(token, "TypeError", "a " + entry.syncKind + " cannot wait", waitErrorStack(entry))
        return
      }
      value.then(
        (res) => {
          try {
            done(token, res)
          } catch (err) {
            reportError(token, err)
          }
        },
        (err) => reportTaskError(token, err),
      )
      return
    }
    done(token, value)
  } catch (err) {
    if (entry.syncKind === null) {
      reportTaskError(token, err)
      return
    }
    reportError(token, err)
  } finally {
    // Continuations woken after dispatch return run as tasks.
    setCanWait(true)
  }
}

export function spawn(f, ...args) {
  if (typeof f !== "function") throw new TypeError("spawn needs a function")
  const prev = setCanWait(true)
  try {
    const result = f(...args)
    if (result && typeof result.then === "function") {
      result.then(undefined, (err) => reportTaskError(0, err))
    }
  } catch (err) {
    reportTaskError(0, err)
  } finally {
    setCanWait(prev)
  }
}

export function all(fns) {
  parkTry("all", false)
  const list = Array.from(fns)
  if (list.length === 0) return Promise.resolve([])
  const owner = rawOwner()
  parkTry("all")
  return new Promise((resolve, reject) => {
    const results = new Array(list.length)
    let left = list.length
    let failed = false
    let failure = null
    let settled = false
    const finish = () => {
      if (settled) return
      settled = true
      parkDone()
      rawSetOwner(owner)
      if (failed) reject(failure)
      else resolve(results)
    }
    for (let i = 0; i < list.length; i++) {
      const idx = i
      const onOk = (val) => {
        results[idx] = val
        if (--left === 0) finish()
      }
      const onErr = (err) => {
        if (!failed) {
          failed = true
          failure = err
        }
        if (--left === 0) finish()
      }
      try {
        const res = list[idx]()
        if (res && typeof res.then === "function") res.then(onOk, onErr)
        else onOk(res)
      } catch (err) {
        onErr(err)
      }
    }
  })
}

export function every(ms, f) {
  if (typeof f !== "function") throw new TypeError("every needs a function")
  spawn(async () => {
    for (;;) {
      await sleep(ms)
      if ((await f(activeHost)) === false) return
    }
  })
}

let started = false

// Runs the plugin's `setup`, then its calls for as long as the activation lives. The entry calls it once, with the
// entry module and its file.
export async function start(entry, file) {
  if (started) throw new TypeError("start runs once, from the entry")
  started = true
  const run = entry && typeof entry.setup === "function" ? entry.setup : entry
  const setupStack = entry && typeof entry.stack === "string" ? entry.stack : ""
  if (typeof run !== "function") throw new TypeError("plugin entry must export default define((setup) => { ... })")
  const result = run(tasked())
  if (result && typeof result.then === "function") {
    const loc = rawLocate(Function.prototype.toString.call(run))
    const name = run.name || "<anonymous>"
    const frame = loc ? "    at " + name + " (" + loc + ")" : ""
    const fallback = setupStack || "    at " + name + " (" + file + ":1:1)"
    fail(0, "TypeError", "plugin setup cannot wait", frame ? (setupStack ? frame + "\n" + setupStack : frame) : fallback)
    throw new TypeError("plugin setup cannot wait")
  }
  ready()
  for (;;) dispatch(await next())
}

export function define(setup) {
  if (typeof setup !== "function") throw new TypeError("define needs a setup function")
  return Object.freeze({ setup, stack: new Error().stack || "" })
}

function tasked() {
  setCanWait(false)
  const [setupId, setupOptions] = rawSetup()
  const cachedReads = {
    models: (loc) => cachedCatalog("models", 0, loc),
    providers: (loc) => cachedCatalog("providers", 1, loc),
    sessions: () => cachedList("sessions", 2),
    tabs: () => cachedList("tabs", 3),
  }
  const readObj = Object.freeze({ ...rawRead, ...cachedReads })
  const dialogs = new Map()
  const slots = new Array(SLOTS).fill(null)
  const closedCmd = setupId + ".task.closed"
  let shown = 0

  function askDialog(name, kind, spec) {
    parkTry(name)
    const owner = rawOwner()
    shown += 1
    const number = shown
    let slot = null
    try {
      const shape = { ...spec, type: kind }
      delete shape.key
      if (kind !== "alert") {
        slot = slots.indexOf(null)
        if (slot === -1) {
          parkDone()
          return Promise.resolve(undefined)
        }
        slots[slot] = number
        shape.action = { type: "command", name: setupId + ".task.answer." + slot }
      }
      rawHost.dialog({
        type: "dismissable",
        dialog: shape,
        dismissed: { type: "command", name: closedCmd, input: String(number) },
      })
    } catch (err) {
      if (slot !== null) slots[slot] = null
      parkDone()
      throw err
    }
    return new Promise((resolve) => {
      dialogs.set(number, { resolve, kind, slot, owner })
    })
  }

  const hostObj = Object.freeze({
    ...rawHost,
    ...cachedReads,
    fetch: (spec) => wait(rawFetch(spec)),
    foreground: (spec) => wait(rawForeground(spec)),
    select: (spec) => askDialog("host.select", "select", spec),
    prompt: (spec) => askDialog("host.prompt", "prompt", spec),
    confirm: (spec) => askDialog("host.confirm", "confirm", spec),
    alert: (spec) => askDialog("host.alert", "alert", spec),
  })
  activeHost = hostObj

  // Hidden answer and close commands for waiting dialogs (same 64 slots + closed name as the Rust SDK).
  for (let i = 0; i < SLOTS; i++) {
    const slot = i
    regCommand(
      { name: setupId + ".task.answer." + slot },
      registerHandler((input) => {
        const number = slots[slot]
        slots[slot] = null
        if (number === null) return
        const asked = dialogs.get(number)
        if (!asked) return
        dialogs.delete(number)
        parkDone()
        rawSetOwner(asked.owner)
        const text = input === undefined || input === null ? "" : String(input)
        asked.resolve(asked.kind === "confirm" ? text === "true" : text)
      }),
    )
  }

  regCommand(
    { name: closedCmd },
    registerHandler((input) => {
      const number = Number(input)
      const asked = dialogs.get(number)
      if (!asked) return
      if (asked.slot !== null && slots[asked.slot] === number) slots[asked.slot] = null
      dialogs.delete(number)
      parkDone()
      rawSetOwner(asked.owner)
      asked.resolve(undefined)
    }),
  )

  const reg = (name, fn, wrap, syncKind = null) => {
    if (typeof fn !== "function") throw new TypeError("setup." + name + " needs a function")
    return registerHandler(wrap, syncKind, fn)
  }

  return Object.freeze({
    id: setupId,
    options: setupOptions,
    host: hostObj,
    storageKey: regStorageKey,
    command: (spec, run) => regCommand(spec, reg("command", run, (input) => run(hostObj, input))),
    slot: (at, render) =>
      regSlot(at, reg("slot", render, (input, flags) => render(readObj, input, makeChanged(flags)), "render")),
    onMount: (at, run) => regOnMount(at, reg("onMount", run, (input, mounted) => run(hostObj, input, mounted))),
    route: (name, render) =>
      regRoute(name, reg("route", render, (flags) => render(readObj, makeChanged(flags)), "render")),
    onRouteMount: (name, run) =>
      regOnRouteMount(name, reg("onRouteMount", run, (mounted) => run(hostObj, mounted))),
    codeBlock: (language, render) =>
      regCodeBlock(language, reg("codeBlock", render, (fence) => render(readObj, fence), "codeBlock")),
    onEvent: (types, run) => regOnEvent(types, reg("onEvent", run, (event) => run(hostObj, event))),
    onDispose: (run) => regOnDispose(reg("onDispose", run, () => run(hostObj), "onDispose")),
    layer: (layer, handler) => regLayer(layer, reg("layer", handler, (event) => handler(hostObj, event))),
    surface(spec, viewFn, handlerFn) {
      const viewId = reg(
        "surface",
        viewFn,
        (input) => {
          const used = new Set()
          const buildSync = (build, view) => {
            const node = build(view)
            if (node && typeof node.then === "function") throw new TypeError("a memo build cannot wait")
            return node
          }
          const view = Object.freeze({
            read: readObj,
            input,
            memo(key, value, build) {
              if (typeof key !== "string") throw new TypeError("view.memo key must be a string")
              if (typeof build !== "function") throw new TypeError("view.memo build must be a function")
              if (used.has(key)) return buildSync(build, view)
              used.add(key)
              if (memoSame(key, value)) return { type: "memo", key, value }
              return { type: "memo", key, value, node: buildSync(build, view) }
            },
          })
          return viewFn(view)
        },
        "view",
      )
      const handlerId =
        handlerFn === undefined || handlerFn === null
          ? null
          : reg("surface", handlerFn, (event) => handlerFn(hostObj, event))
      regSurface(spec, viewId, handlerId)
    },
  })
}

export function span(text, style) {
  return style ? { text, ...style } : { text }
}

export function text(content, props) {
  const spans = typeof content === "string" ? [{ text: content }] : content
  return props ? { type: "text", spans, ...props } : { type: "text", spans }
}

export function column(children, props) {
  return props ? { type: "box", row: false, children, ...props } : { type: "box", row: false, children }
}

export function row(children, props) {
  return props ? { type: "box", row: true, children, ...props } : { type: "box", row: true, children }
}

export function show(node) {
  return { type: "show", node }
}

export function command(name, input) {
  return input === undefined ? { type: "command", name } : { type: "command", name, input }
}

export function click(name, input) {
  return { action: command(name, input), on: "up" }
}
