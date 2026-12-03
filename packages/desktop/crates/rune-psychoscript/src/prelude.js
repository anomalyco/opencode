// Runs once in every VM before user code executes.
// Installs global `task`, `console`, and returns helpers for signals and async Promises.
return (function(host) {
  function reportTaskError(err) {
    let msg;
    if (err && typeof err === "object" && typeof err.message === "string") {
      msg = err.name ? (err.name + ": " + err.message) : err.message;
    } else {
      msg = String(err);
    }
    host.reportError(msg);
  }

  function runCatching(fn, args) {
    try {
      const res = fn(...args);
      if (res && typeof res === "object" && typeof res.then === "function") {
        res.then(undefined, reportTaskError);
      }
      return res;
    } catch (err) {
      reportTaskError(err);
      return undefined;
    }
  }

  let activeSpawn = null;

  function removeId(list, id) {
    const idx = list.indexOf(id);
    if (idx >= 0) list.splice(idx, 1);
  }

  function makeTaskHandle(id, state) {
    return {
      __id: id,
      cancel() {
        if (state.cancelled) return;
        state.cancelled = true;
        if (id > 0) host.cancel(id);
        for (let i = 0; i < state.pending.length; i++) {
          host.cancel(state.pending[i]);
        }
        state.pending.length = 0;
      },
      get cancelled() {
        return state.cancelled;
      },
    };
  }

  const task = {
    spawn(fn, ...args) {
      if (typeof fn !== "function") {
        throw new TypeError("task.spawn needs a function");
      }
      const state = { cancelled: false, pending: [] };
      const prev = activeSpawn;
      activeSpawn = state;
      let res;
      try {
        res = runCatching(fn, args);
      } finally {
        activeSpawn = prev;
      }
      if (res && typeof res === "object" && typeof res.then === "function") {
        const finish = function() { state.pending.length = 0; };
        res.then(finish, finish);
      }
      return makeTaskHandle(0, state);
    },
    defer(fn, ...args) {
      if (typeof fn !== "function") {
        throw new TypeError("task.defer needs a function");
      }
      const state = { cancelled: false, pending: [] };
      const parent = activeSpawn;
      let id = 0;
      id = host.defer(function() {
        if (parent) removeId(parent.pending, id);
        if (state.cancelled || (parent && parent.cancelled)) return;
        const prev = activeSpawn;
        activeSpawn = state;
        try {
          runCatching(fn, args);
        } finally {
          activeSpawn = prev;
        }
      });
      if (parent) {
        if (parent.cancelled) {
          host.cancel(id);
        } else {
          parent.pending.push(id);
        }
      }
      return makeTaskHandle(id, state);
    },
    delay(seconds, fn, ...args) {
      if (typeof fn !== "function") {
        throw new TypeError("task.delay needs a function");
      }
      const s = typeof seconds === "number" && seconds > 0 ? seconds : 0;
      const state = { cancelled: false, pending: [] };
      const parent = activeSpawn;
      let id = 0;
      id = host.delay(s, function() {
        if (parent) removeId(parent.pending, id);
        if (state.cancelled || (parent && parent.cancelled)) return;
        const prev = activeSpawn;
        activeSpawn = state;
        try {
          runCatching(fn, args);
        } finally {
          activeSpawn = prev;
        }
      });
      if (parent) {
        if (parent.cancelled) {
          host.cancel(id);
        } else {
          parent.pending.push(id);
        }
      }
      return makeTaskHandle(id, state);
    },
    wait(seconds) {
      const s = typeof seconds === "number" && seconds > 0 ? seconds : 0;
      const owner = activeSpawn;
      return new Promise(function(resolve) {
        let id = 0;
        id = host.wait(s, function(elapsed) {
          if (owner) {
            removeId(owner.pending, id);
            if (owner.cancelled) return;
          }
          resolve(elapsed);
        });
        if (owner) {
          if (owner.cancelled) {
            host.cancel(id);
          } else {
            owner.pending.push(id);
          }
        }
      });
    },
    cancel(handle) {
      if (handle && typeof handle === "object") {
        if (typeof handle.cancel === "function") {
          handle.cancel();
        } else if (typeof handle.__id === "number" && handle.__id > 0) {
          host.cancel(handle.__id);
        }
      } else if (typeof handle === "number" && handle > 0) {
        host.cancel(handle);
      }
    },
  };

  function makeSignal(withFire) {
    let list = [];
    let waiting = [];
    let version = 0;

    function addConn(fn, once) {
      if (typeof fn !== "function") {
        throw new TypeError("Connect and Once need a function");
      }
      let connected = true;
      const entry = { fn, once, isConnected: () => connected, disconnect: null };
      const conn = {
        get Connected() { return connected; },
        Disconnect() {
          if (!connected) return;
          connected = false;
          const i = list.indexOf(entry);
          if (i >= 0) list.splice(i, 1);
        },
      };
      entry.disconnect = conn.Disconnect;
      list.push(entry);
      return conn;
    }

    function fire(...args) {
      version += 1;
      if (list.length > 0) {
        const snap = list.slice();
        for (let i = 0; i < snap.length; i++) {
          const e = snap[i];
          if (e.isConnected()) {
            if (e.once) e.disconnect();
            task.spawn(e.fn, ...args);
          }
        }
      }
      if (waiting.length > 0) {
        const w = waiting;
        waiting = [];
        for (let i = 0; i < w.length; i++) {
          w[i](args.length <= 1 ? args[0] : args);
        }
      }
    }

    const sig = {
      Connect(fn) { return addConn(fn, false); },
      Once(fn) { return addConn(fn, true); },
      Wait() {
        return new Promise(function(resolve) {
          waiting.push(resolve);
        });
      },
    };
    if (withFire) {
      sig.Fire = fire;
      sig.Version = function() { return version; };
    }
    return { signal: sig, fire };
  }

  function makeAsync(submit, name) {
    return function(...args) {
      return new Promise(function(resolve, reject) {
        try {
          submit(resolve, reject, args);
        } catch (err) {
          reject(err);
        }
      });
    };
  }

  const consoleObj = {
    debug(...args) { host.log(0, args); },
    log(...args) { host.log(0, args); },
    info(...args) { host.log(0, args); },
    warn(...args) { host.log(1, args); },
    error(...args) { host.log(2, args); },
  };

  return {
    task,
    console: consoleObj,
    signal() { return makeSignal(false); },
    scriptSignal() { return makeSignal(true).signal; },
    asyncFn: makeAsync,
    runTask(fn, args) { return runCatching(fn, args || []); },
  };
});
