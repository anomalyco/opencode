// Chromium compiles each Wasm function the first time it runs, on the thread that runs it.
// Workers given the same compiled module share its code with the page, so each calls a lane
// of startup functions in order (`scripts/web-warm.mjs`), trapping at once on a low stack pointer.
Error.stackTraceLimit = 0;
onmessage = ({ data: { module, lane, count, after } }) => {
  const imports = {};
  for (const i of WebAssembly.Module.imports(module)) {
    (imports[i.module] ??= {})[i.name] = i.kind === 'tag' ? new WebAssembly.Tag({ parameters: ['externref'] }) : () => { throw 0; };
  }
  const { exports } = new WebAssembly.Instance(module, imports);
  const [sizes, signatures] = new TextDecoder().decode(WebAssembly.Module.customSections(module, 'rune.warm')[0]).split(';');
  const size = sizes.split(' ').map(Number), types = signatures.split(',');
  const offsets = [];
  let total = 0;
  for (const n of size) { offsets.push(total); total += n; }
  const workers = Math.max(1, count ?? size.length);
  const myLanes = [];
  for (let l = lane; l < size.length; l += workers) myLanes.push(l);
  const maxLen = myLanes.reduce((m, l) => Math.max(m, size[l]), 0);
  const argCache = new Map();
  const argsFor = (sig) => {
    let args = argCache.get(sig);
    if (!args) {
      args = [...sig].map((t) => t === 'I' ? 0n : t === 'r' ? null : 0);
      argCache.set(sig, args);
    }
    return args;
  };
  let step = 0;
  // Interleave assigned lanes by position so fewer workers (< 3 on low-core devices) still warm
  // the earliest Frame-0 functions across all lanes before `app.start()` terminates them.
  for (let pos = 0; pos < maxLen; pos++) {
    for (const l of myLanes) {
      if (pos >= size[l]) continue;
      if (step > after) {
        if (step % 32 === 0) postMessage(step);
        const idx = offsets[l] + pos;
        exports.__warm_sp.value = 16;
        try { exports.__warm.get(idx)(...argsFor(types[idx])); } catch {}
      }
      step++;
    }
  }
  postMessage(-1);
};
