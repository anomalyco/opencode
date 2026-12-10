import { ConfigProvider, Effect } from "effect"

/**
 * Run an effect with `process.env` overrides, restoring the previous values
 * afterwards. Code that reads `process.env` directly, such as AWS SDK credential
 * providers, and Effect `Config` both see them. `undefined` removes a variable
 * for the duration of the effect.
 */
export const withProcessEnv =
  (env: Record<string, string | undefined>) =>
  <A, E, R>(effect: Effect.Effect<A, E, R>) =>
    Effect.acquireUseRelease(
      Effect.sync(() => {
        const previous = Object.fromEntries(Object.keys(env).map((name) => [name, process.env[name]]))
        apply(env)
        return previous
      }),
      () => Effect.suspend(() => effect.pipe(Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv())))),
      (previous) => Effect.sync(() => apply(previous)),
    )

/** Run `make` with `process.env` overrides, restoring the previous values afterwards. */
export const inProcessEnv = <A>(env: Record<string, string | undefined>, make: () => A): A => {
  const previous = Object.fromEntries(Object.keys(env).map((name) => [name, process.env[name]]))
  apply(env)
  try {
    return make()
  } finally {
    apply(previous)
  }
}

const apply = (env: Record<string, string | undefined>) => {
  for (const [name, value] of Object.entries(env)) {
    if (value === undefined) {
      delete process.env[name]
      continue
    }
    process.env[name] = value
  }
}
