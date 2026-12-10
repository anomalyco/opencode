export * as Extension from "./extension.js"

import type { Effect } from "effect"
import type { Host } from "psychoscript/effect"

/**
 * Host values a program reaches directly as globals: functions, or objects of functions such as `fs`. Values crossing
 * in either direction are converted, never shared: arguments come in as copies, results go out as copies, and a
 * function inside a result is callable the same way. When the program passes such a function back, it arrives as
 * itself, so `Bun.write(dest, Bun.file(src))` can tell what it was given; a global never crosses back, and is left out
 * like the program's own functions. Extension calls are not tool calls.
 *
 * A global is a host function from `Host`: a `Host.fn`, a `Host.DurableFn`, or a `Host.Namespace`. A plain function
 * is shorthand for a synchronous `Host.fn` with no options. A `Host.fn` may return a value, a Promise, or an Effect,
 * and an Effect's requirements join the runtime's environment. Plain functions are synchronous unless declared
 * `async`: a synchronous one that returns an Effect blocks the program until it completes, as `fs.readFileSync` does;
 * an asynchronous one hands the program a promise.
 *
 * A global may also be plain data, such as `path.sep`, and an object may nest any of these at any depth. Every host
 * function reachable from a global is an entry point like the global itself, so calls fire the `extension` hooks with
 * their path as the name (`fs.readFile`).
 *
 * The `extension.before` hook runs before the call, so a denied call never reaches the host; it fails the way the
 * global would, by rejecting the promise of an asynchronous global and by throwing from a synchronous one.
 *
 * Programs can also `import` or `require` a global by its Node module name; see `runtime/modules.ts`.
 */
export type Extension<Globals extends Readonly<Record<string, unknown>> = Readonly<Record<string, unknown>>> = {
  readonly name: string
  readonly globals: Globals
  /** Module names that load one of these globals, as `{ bun: "Bun" }` makes `import { file } from "bun"` work. */
  readonly modules?: Readonly<Record<string, keyof Globals & string>> | undefined
}

/** The Effect environment required by an extension's host functions, at any depth (`fs.promises.readFile`). */
export type Services<E> = E extends { readonly globals: infer Globals } ? GlobalServices<Globals[keyof Globals]> : never

type GlobalServices<Global> =
  Global extends Host.Fn<infer R>
    ? R
    : Global extends Host.DurableFn<infer R>
      ? R
      : Global extends Host.Namespace<infer R>
        ? R
        : Global extends (...args: never) => infer Result
          ? Effect.Services<Result>
          : Global extends object
            ? GlobalServices<Global[keyof Global]>
            : never

export const make = <const Globals extends Readonly<Record<string, unknown>>>(
  options: Extension<Globals>,
): Extension<Globals> => ({
  name: options.name,
  globals: { ...options.globals },
  ...(options.modules === undefined ? {} : { modules: { ...options.modules } }),
})

export { StreamingResponse } from "psychoscript/effect"
