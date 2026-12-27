import { expect } from "bun:test"
import { Bus } from "@opencode/core/bus"
import { Form } from "@opencode/core/form"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginPromise } from "@opencode/core/plugin/promise"
import { Session } from "@opencode/core/session"
import { AbsolutePath } from "@opencode/core/schema"
import { Event } from "@opencode/schema/event"
import { Effect, Fiber } from "effect"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)

const fields = [{ key: "name", type: "string", required: true }] satisfies Form.Fields

it.live("Effect plugins can create, list, get, reply to, and cancel session forms", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const forms = yield* Form.Service
    const context = yield* PluginHost.make(plugins, "test")
    const session = yield* context.session.create({ title: "Plugin forms" })
    const other = yield* context.session.create({ title: "Other session" })

    const asked = Form.ID.create()
    const asker = yield* forms
      .ask({ id: asked, sessionID: session.id, title: "Who?", fields })
      .pipe(Effect.forkChild({ startImmediately: true }))
    const created = yield* context.session.form.create({
      sessionID: session.id,
      title: "Deploy",
      metadata: { source: "plugin" },
      fields,
    })
    expect(created).toMatchObject({ sessionID: session.id, title: "Deploy", metadata: { source: "plugin" } })
    expect((yield* context.session.form.list({ sessionID: session.id })).map((form) => form.id).toSorted()).toEqual(
      [asked, created.id].toSorted(),
    )
    expect(yield* context.session.form.list({ sessionID: other.id })).toEqual([])
    expect(yield* context.session.form.get({ sessionID: session.id, formID: created.id })).toEqual({
      ...created,
      state: { status: "pending" },
    })

    expect(
      yield* context.session.form
        .reply({ sessionID: session.id, formID: asked, answer: { unknown: "x" } })
        .pipe(Effect.flip),
    ).toBeInstanceOf(Form.InvalidAnswerError)
    yield* context.session.form.reply({ sessionID: session.id, formID: asked, answer: { name: "Ava" } })
    expect(yield* Fiber.join(asker)).toEqual({ status: "answered", answer: { name: "Ava" } })
    expect(
      yield* context.session.form
        .reply({ sessionID: session.id, formID: asked, answer: { name: "Bo" } })
        .pipe(Effect.flip),
    ).toBeInstanceOf(Form.AlreadySettledError)

    for (const operation of [
      context.session.form.get({ sessionID: other.id, formID: created.id }),
      context.session.form.reply({ sessionID: other.id, formID: created.id, answer: { name: "Mallory" } }),
      context.session.form.cancel({ sessionID: other.id, formID: created.id }),
    ]) {
      expect(yield* operation.pipe(Effect.flip)).toMatchObject({ _tag: "Form.NotFoundError", id: created.id })
    }
    expect(yield* forms.state(created.id)).toEqual({ status: "pending" })

    yield* context.session.form.cancel({ sessionID: session.id, formID: created.id, message: "Not needed" })
    expect(yield* context.session.form.get({ sessionID: session.id, formID: created.id })).toMatchObject({
      state: { status: "cancelled", message: "Not needed" },
    })
    expect(
      yield* context.session.form.cancel({ sessionID: session.id, formID: created.id }).pipe(Effect.flip),
    ).toBeInstanceOf(Form.AlreadySettledError)
    expect(yield* context.session.form.list({ sessionID: session.id })).toEqual([])

    const missing = Session.ID.create()
    expect(
      yield* context.session.form.create({ sessionID: missing, title: "Orphan", fields }).pipe(Effect.flip),
    ).toMatchObject({ _tag: "Session.NotFoundError", sessionID: missing })
  }),
)

it.live("Promise plugins can create, list, get, reply to, and cancel session forms", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const forms = yield* Form.Service
    const context = yield* PluginHost.make(plugins, "test")
    const session = yield* context.session.create({ title: "Promise plugin forms" })
    const other = yield* context.session.create({ title: "Other session" })

    const ids: Array<Form.ID> = []
    yield* PluginPromise.fromPromise({
      id: "test.session-form",
      async setup(ctx) {
        const created = await ctx.session.form.create({ sessionID: session.id, title: "Deploy", fields })
        expect((await ctx.session.form.list({ sessionID: session.id })).map((form) => form.id)).toEqual([created.id])
        expect(await ctx.session.form.get({ sessionID: session.id, formID: created.id })).toEqual({
          ...created,
          state: { status: "pending" },
        })
        await expect(
          ctx.session.form.create({ sessionID: session.id, title: "Duplicate", fields: [...fields, ...fields] }),
        ).rejects.toBeInstanceOf(Form.InvalidFormError)
        await expect(
          ctx.session.form.reply({ sessionID: session.id, formID: created.id, answer: {} }),
        ).rejects.toBeInstanceOf(Form.InvalidAnswerError)
        await expect(
          ctx.session.form.reply({ sessionID: other.id, formID: created.id, answer: { name: "Mallory" } }),
        ).rejects.toMatchObject({ _tag: "Form.NotFoundError", id: created.id })
        await expect(ctx.session.form.get({ sessionID: other.id, formID: created.id })).rejects.toMatchObject({
          _tag: "Form.NotFoundError",
        })
        await expect(ctx.session.form.cancel({ sessionID: other.id, formID: created.id })).rejects.toMatchObject({
          _tag: "Form.NotFoundError",
        })
        expect(
          await ctx.session.form.reply({ sessionID: session.id, formID: created.id, answer: { name: "Ava" } }),
        ).toBeUndefined()
        await expect(ctx.session.form.cancel({ sessionID: session.id, formID: created.id })).rejects.toBeInstanceOf(
          Form.AlreadySettledError,
        )

        const cancelled = await ctx.session.form.create({ sessionID: session.id, title: "Later", fields })
        expect(
          await ctx.session.form.cancel({ sessionID: session.id, formID: cancelled.id, message: "Not needed" }),
        ).toBeUndefined()
        expect(await ctx.session.form.list({ sessionID: session.id })).toEqual([])
        ids.push(Form.ID.make(created.id), Form.ID.make(cancelled.id))
      },
    }).effect(context)

    expect(yield* forms.state(ids[0])).toEqual({ status: "answered", answer: { name: "Ava" } })
    expect(yield* forms.state(ids[1])).toEqual({ status: "cancelled", message: "Not needed" })
  }),
)

it.live("plugin session forms created outside the Location still publish it", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const bus = yield* Bus.Service
    const location = yield* Location.Service
    const context = yield* PluginHost.make(plugins, "test")
    const session = yield* context.session.create({ title: "Plugin form location" })
    const created: Array<Event.Payload> = []
    yield* bus.listen((event) =>
      Effect.sync(() => {
        if (event.type === Form.Event.Created.type) created.push(event)
      }),
    )

    // A plugin callback (e.g. a timer) runs the effect without the plugin's Location in context.
    const form = yield* Effect.promise(() =>
      Effect.runPromise(context.session.form.create({ sessionID: session.id, title: "Later", fields })),
    )

    expect(created).toHaveLength(1)
    expect(created[0]?.location).toEqual({ directory: location.directory, workspaceID: location.workspaceID })
    expect(created[0]?.data).toMatchObject({ form: { id: form.id } })
  }),
)

it.live("listing forms does not boot a cold session location", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const locations = yield* LocationServiceMap.Service
    const context = yield* PluginHost.make(plugins, "test")
    const ref = Location.Ref.make({ directory: AbsolutePath.make((yield* tmpdirScoped()).path) })
    const session = yield* context.session.create({ location: ref })

    expect(yield* locations.has(ref)).toBe(false)
    expect(yield* context.session.form.list({ sessionID: session.id })).toEqual([])
    expect(yield* locations.has(ref)).toBe(false)

    yield* PluginPromise.fromPromise({
      id: "test.cold-session-form",
      async setup(ctx) {
        expect(await ctx.session.form.list({ sessionID: session.id })).toEqual([])
      },
    }).effect(context)
    expect(yield* locations.has(ref)).toBe(false)
  }),
)

it.live("listing forms still reads a live session location and rejects missing sessions", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const locations = yield* LocationServiceMap.Service
    const context = yield* PluginHost.make(plugins, "test")
    const ref = Location.Ref.make({ directory: AbsolutePath.make((yield* tmpdirScoped()).path) })
    const session = yield* context.session.create({ location: ref })
    const created = yield* context.session.form.create({ sessionID: session.id, title: "Remote", fields })
    expect(yield* locations.has(ref)).toBe(true)
    expect((yield* context.session.form.list({ sessionID: session.id })).map((form) => form.id)).toEqual([created.id])
    yield* context.session.form.cancel({ sessionID: session.id, formID: created.id })
    expect(yield* context.session.form.list({ sessionID: session.id })).toEqual([])
    const missing = Session.ID.create()
    expect(yield* context.session.form.list({ sessionID: missing }).pipe(Effect.flip)).toMatchObject({
      _tag: "Session.NotFoundError",
      sessionID: missing,
    })
  }),
)
