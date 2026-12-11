// Chromium compiles each Wasm function the first time it runs, on the thread that runs it.
// Workers given the same compiled module share its code with the page, so each calls a lane
// of startup functions in order (`scripts/web-warm.mjs`), trapping at once on a low stack pointer.
Error.stackTraceLimit = 0;
onmessage = ({ data: { module, lane, after } }) => {
  const imports = {};
  for (const i of WebAssembly.Module.imports(module)) {
    (imports[i.module] ??= {})[i.name] = i.kind === 'tag' ? new WebAssembly.Tag({ parameters: ['externref'] }) : () => { throw 0; };
  }
  const { exports } = new WebAssembly.Instance(module, imports);
  const [sizes, signatures] = new TextDecoder().decode(WebAssembly.Module.customSections(module, 'rune.warm')[0]).split(';');
  const size = sizes.split(' ').map(Number), types = signatures.split(',');
  const start = size.slice(0, lane).reduce((a, b) => a + b, 0);
  for (let i = Math.max(start, after + 1); i < start + size[lane]; i++) {
    if (i % 32 === 0) postMessage(i);
    exports.__warm_sp.value = 16;
    try { exports.__warm.get(i)(...[...types[i]].map((t) => t === 'I' ? 0n : t === 'r' ? null : 0)); } catch {}
  }
  postMessage(-1);
};
