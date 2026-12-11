// Only Bun hands plugins the host's modules through `@opencode/plugin/runtime`; Node's CLI prelude installs its own
// module hooks, and workerd loads no plugins from disk.
export const ensurePluginRuntime = () => {}
