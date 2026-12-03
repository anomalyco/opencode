// Internal bridge prelude running once per PsychoScript Session.
// Keeps the per-VM secret token, pin storage, and helpers private inside this closure
// (unreachable from plugin code) while wiring host-global `task` and `console` objects.
void task;
void console;

let secret = null;
let initialized = false;
const pins = new Map();
let nextPin = 1;
const frozenIds = new WeakMap();
let nextFrozenId = 1;
const globals = new Map();

function pin(v) {
  const id = nextPin++;
  pins.set(id, v);
  return id;
}

function get(id) {
  return pins.get(id);
}

function unpin(id) {
  pins.delete(id);
}

function wrap(fnId) {
  return function (...args) {
    return __rune_host(secret, fnId, this, helpers, ...args);
  };
}

function bytes(len) {
  return new Uint8Array(len);
}

function format(v) {
  if (v instanceof Error) {
    return v.stack || (v.name ? v.name + ": " + v.message : v.message) || "Error";
  }
  if (typeof v === "string") return v;
  if (v === undefined) return "undefined";
  if (v === null) return "null";
  if (typeof v === "object") {
    try {
      const s = JSON.stringify(v);
      if (s !== undefined) return s;
    } catch (_) {}
  }
  return String(v);
}

function frozenId(v) {
  if (v === null || typeof v !== "object" || !Object.isFrozen(v)) return 0;
  let id = frozenIds.get(v);
  if (id === undefined) {
    id = nextFrozenId++;
    frozenIds.set(v, id);
  }
  return id;
}

function isFrozen(v) {
  return v !== null && typeof v === "object" && Object.isFrozen(v);
}

function setGlobal(name, value) {
  if (name === "task" && value !== null && typeof value === "object") {
    Object.assign(task, value);
    globals.set("task", task);
    return;
  }
  if (name === "console" && value !== null && typeof value === "object") {
    Object.assign(console, value);
    globals.set("console", console);
    return;
  }
  if (typeof globalThis !== "undefined") {
    try {
      globalThis[name] = value;
    } catch (_) {}
  }
  globals.set(name, value);
}

function getGlobal(name) {
  if (globals.has(name)) return globals.get(name);
  if (typeof globalThis !== "undefined" && name in globalThis) {
    return globalThis[name];
  }
  switch (name) {
    case "JSON": return JSON;
    case "Object": return Object;
    case "Array": return Array;
    case "Math": return Math;
    case "Number": return Number;
    case "String": return String;
    case "Boolean": return Boolean;
    case "Symbol": return Symbol;
    case "BigInt": return BigInt;
    case "Date": return Date;
    case "RegExp": return RegExp;
    case "Error": return Error;
    case "TypeError": return TypeError;
    case "RangeError": return RangeError;
    case "SyntaxError": return SyntaxError;
    case "ReferenceError": return ReferenceError;
    case "URIError": return URIError;
    case "Promise": return Promise;
    case "Uint8Array": return Uint8Array;
    case "ArrayBuffer": return ArrayBuffer;
    case "DataView": return DataView;
    case "Map": return Map;
    case "Set": return Set;
    case "WeakMap": return WeakMap;
    case "WeakSet": return WeakSet;
    case "URL": return URL;
    case "URLSearchParams": return URLSearchParams;
    case "Headers": return Headers;
    case "TextEncoder": return TextEncoder;
    case "TextDecoder": return TextDecoder;
    case "console": return console;
    case "task": return task;
    default: return undefined;
  }
}

const helpers = {
  pin,
  get,
  unpin,
  wrap,
  bytes,
  format,
  frozenId,
  isFrozen,
  setGlobal,
  getGlobal,
};

return {
  __init(tok) {
    if (initialized) return;
    initialized = true;
    secret = tok;
  },
  __enter() {
    return __rune_enter(secret, helpers);
  },
  __unpin(...ids) {
    for (let i = 0; i < ids.length; i++) {
      pins.delete(ids[i]);
    }
  },
};