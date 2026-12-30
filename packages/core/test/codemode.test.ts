import { describe, expect } from "bun:test"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Location } from "@opencode/core/location"
import { AbsolutePath } from "@opencode/core/schema"
import { Tool } from "@opencode/core/tool"
import { Flag } from "@opencode/core/flag"
import { Agent } from "@opencode/core/agent"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { Context, Effect, Layer, Schema } from "effect"
import type { Info } from "@opencode/schema/tool"
import { it } from "./lib/effect"

const toolNode = AppNodeBuilder.build(Tool.node, [
  Location.node.replace(Location.boundNode({ directory: AbsolutePath.make("/project") })),
])
const fullToolNode = toolNode.pipe(Layer.provide(Layer.succeed(Flag.Overrides, "full_codemode")))

describe("CodeMode", () => {
  it.effect("owns registrations, execute, and catalog materialization", () =>
    Effect.gen(function* () {
      const tools = yield* Tool.Service
      yield* tools.transform((editor) => {
        editor.namespace({ name: "empty", description: "No tools registered yet" })
        editor.add({
          name: "echo",
          description: "Echo text",
          input: Schema.Struct({ text: Schema.String }),
          output: Schema.String,
          options: { codemode: { pinned: true } },
          execute: ({ text }) => Effect.succeed({ output: text }),
        })
      })

      const snapshot = yield* tools.snapshot()
      expect(snapshot.definitions.some((tool) => tool.name === "execute")).toBe(true)
      expect(snapshot.codeModeCatalog).toStrictEqual({
        tools: [
          {
            type: "tool",
            name: "echo",
            description: "Echo text",
            signature: "tools.echo({\n  text: string,\n}): Promise<string>",
            pinned: true,
            order: 0,
          },
          {
            type: "namespace",
            name: "empty",
            description: "No tools registered yet",
            tools: [],
          },
        ],
      })
    }).pipe(Effect.scoped, Effect.provide(toolNode)),
  )

  it.effect("never hands a stop to a nested call, so its error cannot replace the execute call's result", () =>
    Effect.gen(function* () {
      const tools = yield* Tool.Service
      yield* tools.transform((editor) => {
        editor.add({
          name: "stoppable",
          description: "Stops on cancel",
          input: Schema.Struct({}),
          output: Schema.String,
          execute: (_input, context) =>
            context.cancel
              ? context.cancel.pipe(Effect.andThen(Effect.fail(new Tool.Error({ message: "nested stopped" }))))
              : Effect.succeed({ output: "ran" }),
        })
      })
      const snapshot = yield* tools.snapshot()
      const result = yield* snapshot.execute({
        sessionID: Session.ID.make("ses_codemode_cancel"),
        agent: Agent.ID.make("build"),
        messageID: SessionMessage.ID.create(),
        call: {
          type: "tool-call",
          id: "call-execute",
          name: "execute",
          input: { code: "return await tools.stoppable({})" },
        },
        // Already stopped: the execute call itself does not wait for it.
        cancel: Effect.void,
      })
      expect(JSON.stringify(result.content)).toContain("ran")
      expect(JSON.stringify(result.content)).not.toContain("nested stopped")
    }).pipe(Effect.scoped, Effect.provide(toolNode)),
  )

  it.effect("renders Effect numbers in built-in tool signatures as number", () =>
    Effect.gen(function* () {
      const tools = yield* Tool.Service
      const ref = Schema.String.annotate({ identifier: "Ref", description: "Element ref" })
      const sentinel = Schema.Literals(["NaN", "Infinity", "-Infinity"])
      const Measure = {
        name: "measure",
        description: "Measure",
        input: Schema.Struct({ ref, amount: Schema.Number, sentinel }),
        output: Schema.Struct({ exit: Schema.optionalKey(Schema.Number), sentinel }),
        execute: () => Effect.succeed({ output: { exit: 0, sentinel: "NaN" as const } }),
      } satisfies Info<any, any>
      yield* tools.transform((editor) => {
        editor.add(Measure)
        editor.add({ ...Measure, name: "direct", options: { codemode: false } })
      })

      const snapshot = yield* tools.snapshot()
      expect(snapshot.codeModeCatalog?.tools).toEqual([
        {
          type: "tool",
          name: "measure",
          description: "Measure",
          signature: [
            "tools.measure({",
            "  /** Element ref */",
            "  ref: string,",
            "  amount: number,",
            '  sentinel: "NaN" | "Infinity" | "-Infinity",',
            "}): Promise<{",
            "  exit?: number,",
            '  sentinel: "NaN" | "Infinity" | "-Infinity",',
            "}>",
          ].join("\n"),
          pinned: false,
          order: 0,
        },
      ])
      // Provider definitions keep Effect's plain JSON Schema encoding.
      const direct = JSON.stringify(snapshot.definitions.find((tool) => tool.name === "direct"))
      expect(direct).toContain('{"anyOf":[{"type":"number"},{"type":"string","enum":["Infinity","-Infinity","NaN"]}]}')
      expect(direct).not.toContain("$ref")
    }).pipe(Effect.scoped, Effect.provide(toolNode)),
  )

  it.effect("binds input blocks as raw strings and keeps the program's line numbers", () =>
    Effect.gen(function* () {
      const tools = yield* Tool.Service
      yield* tools.transform((editor) => {
        editor.add({
          name: "echo",
          description: "Echo text",
          input: Schema.Struct({ text: Schema.String }),
          output: Schema.String,
          execute: ({ text }) => Effect.succeed({ output: text }),
        })
      })
      // Input blocks are a full Code Mode feature, which needs the session's services; the program here uses none.
      const full = yield* tools.snapshot(undefined, {
        mode: { full: true, agents: false },
        services: Context.empty() as never,
      })
      const run = (code: string, snapshot = full) =>
        snapshot
          .execute({
            sessionID: Session.ID.make("ses_codemode_inputs"),
            agent: Agent.ID.make("build"),
            messageID: SessionMessage.ID.create(),
            call: { type: "tool-call", id: "call-execute", name: "execute", input: { code } },
          })
          .pipe(
            Effect.map((result) =>
              typeof result.content === "string"
                ? result.content
                : result.content?.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n"),
            ),
          )
      const body = ['`${name}` said "it\'s done" in C:\\temp \\${HOME}', "  cat <<EOF", "  x", "  EOF"].join("\n")
      // Blocks before the program, with blank lines between them, as the description asks.
      const program = [
        "",
        "// @input: note <<'END'",
        body,
        "END",
        "",
        "// @input: crlf <<'CR'\r",
        "a\r",
        "b\r",
        "CR\r",
        "// @input: empty <<'X'",
        "X",
        "return JSON.stringify({ note: await tools.echo({ text: inputs.note }), crlf: inputs.crlf, empty: inputs.empty })",
      ].join("\n")
      expect(yield* run(program)).toBe(JSON.stringify({ note: body, crlf: "a\r\nb", empty: "" }))
      // Blocks work without full Code Mode too; only the description is gated.
      expect(yield* run(program, yield* tools.snapshot())).toBe(
        JSON.stringify({ note: body, crlf: "a\r\nb", empty: "" }),
      )
      expect(yield* run(["// @input: note <<'EOF'", "a", "b", "EOF", "const x = ;"].join("\n"))).toContain(
        "\n    at <program>:5:",
      )
      // Spacing and the tag's quotes are lenient, as in shell heredocs.
      expect(
        yield* run(
          [
            '// @input: double <<"EOF"',
            "d",
            "EOF",
            "// @input: bare <<EOF",
            "b",
            "EOF",
            "  // @input: indented <<'EOF'",
            "i",
            "EOF",
            "//@input:tight<<'EOF'",
            "t",
            "EOF",
            "return [inputs.double, inputs.bare, inputs.indented, inputs.tight].join()",
          ].join("\n"),
        ),
      ).toBe("d,b,i,t")
      // A block after program code is still a block.
      expect(
        yield* run(
          ["const before = 1", "// @input: late <<'EOF'", "late `x` ${y}", "EOF", "return inputs.late"].join("\n"),
        ),
      ).toBe("late `x` ${y}")
      // A program that fails to parse keeps its error, with a hint when a line equals a block's tag.
      expect(
        yield* run(["// @input: script <<'EOF'", "cat <<EOF", "hi", "EOF", "echo done", "EOF", "return 1"].join("\n")),
      ).toBe(
        "SyntaxError: Unexpected identifier 'done'. Code must be plain JavaScript written as a program body. Line 6 equals the tag of the input block opened at line 1; if the block ended early before line 6, pick a tag the text doesn't contain.\n    at <program>:5:6\n\n  4 | \n> 5 | echo done\n    |      ^",
      )
      expect(
        yield* run(["// @input: x <<'EOF'", "1", "EOF", "const t = `", "EOF", "`", "const y = ;"].join("\n")),
      ).toContain("\n    at <program>:7:11\n\n  6 | `\n> 7 | const y = ;\n")
      // A program that parses never has a collision.
      expect(
        yield* run(["// @input: x <<'result'", "1", "result", "const result = inputs.x", "result"].join("\n")),
      ).toBe("1")
      expect(
        yield* run(
          ["// @input: x <<'EOF'", "1", "EOF", "const after = `", "EOF", "`", "return inputs.x + after"].join("\n"),
        ),
      ).toBe("1\nEOF\n")
      // After program code, an opener without a closing line is still rejected as unclosed.
      expect(yield* run(["const x = 1", "// @input: note <<'EOF'", "return x"].join("\n"))).toBe(
        'SyntaxError: input block "note" has no closing EOF line\n    at <program>:2:1',
      )
      expect(yield* run(["// @input: note <<'EOF'", "a"].join("\n"))).toBe(
        'SyntaxError: input block "note" has no closing EOF line\n    at <program>:1:1',
      )
      expect(
        yield* run(["// @input: a <<'X'", "1", "X", "// @input: a <<'Y'", "2", "Y", "return inputs.a"].join("\n")),
      ).toBe('SyntaxError: duplicate input block name "a"\n    at <program>:4:1')
      expect(yield* run("const inputs = 2\nreturn inputs")).toBe("2")
      expect(yield* run(["// @input: __proto__ <<'X'", "p", "X", "return inputs.__proto__"].join("\n"))).toBe("p")
      expect(
        yield* run(
          ["// @input: __proto__ <<'X'", "1", "X", "// @input: __proto__ <<'Y'", "2", "Y", "return 1"].join("\n"),
        ),
      ).toBe('SyntaxError: duplicate input block name "__proto__"\n    at <program>:4:1')
    }).pipe(Effect.scoped, Effect.provide(fullToolNode)),
  )
})
