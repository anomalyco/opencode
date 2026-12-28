export * as ProposeMacro from "./propose-macro.js"

import { CodeMode, Extension } from "@opencode/codemode"
import { Hash } from "@opencode/util/hash"
import { Result } from "effect"

/** What the approval card shows and what the host grants from. The expanded program carries it as a literal. */
export interface Descriptor {
  readonly id: string
  /** Each tool path the block calls, once, in first-seen order. */
  readonly tools: ReadonlyArray<string>
  /** The raw literal parts of each `sh` template in the block, in source order. */
  readonly sh: ReadonlyArray<ReadonlyArray<string>>
  readonly source: string
  readonly line: number
}

export interface Expanded {
  readonly code: string
  /** One for each `propose` call; a call inside another's spec comes before it. */
  readonly blocks: ReadonlyArray<Descriptor>
}

type Program = CodeMode.Script["ast"]
type Statement = Program["body"][number]
type Expression = Extract<Statement, { type: "ExpressionStatement" }>["expression"]
type Declarator = Extract<Statement, { type: "VariableDeclaration" }>["declarations"][number]
type Pattern = Declarator["id"]
type ObjectMember =
  | Extract<Expression, { type: "ObjectExpression" }>["properties"][number]
  | Extract<Pattern, { type: "ObjectPattern" }>["properties"][number]
type Super = Extract<Extract<Expression, { type: "MemberExpression" }>["object"], { type: "Super" }>
type ClassBody = Extract<Expression, { type: "ClassExpression" }>["body"]
type Handler = NonNullable<Extract<Statement, { type: "TryStatement" }>["handler"]>
type Case = Extract<Statement, { type: "SwitchStatement" }>["cases"][number]
type Node =
  | Program
  | Statement
  | Expression
  | Declarator
  | Pattern
  | Super
  | ObjectMember
  | ClassBody
  | ClassBody["body"][number]
  | Handler
  | Case
type Identifier = Extract<Expression, { type: "Identifier" }>
type Call = Extract<Expression, { type: "CallExpression" }>
type Arrow = Extract<Expression, { type: "ArrowFunctionExpression" }>
type FunctionNode =
  | Arrow
  | Extract<Expression, { type: "FunctionExpression" }>
  | Extract<Statement, { type: "FunctionDeclaration" }>

// What a function other than an arrow, a class field or a static block binds without declaring it. None is an identifier.
const RECEIVER = ["this", "super", "new.target"]
const RESERVED = /^__(propose|scoped)/
const EXAMPLE = "propose({ title, data }, async (data) => { ... })"

/**
 * Rewrites every `propose(spec, block)` into a call that asks for approval, then runs the block with a tools namespace
 * bound to that approval. Edits are in place and keep every line break, so line numbers in later errors still match.
 *
 * The block must be closed: it sees its one parameter (the approved data), the language's built-ins, `tools` and `sh`.
 * No program may name the host globals the rewrite uses, by identifier or by module name.
 */
export function expand(
  code: string,
  options: { readonly enabled: boolean },
): Result.Result<Expanded, CodeMode.Diagnostic> {
  const compiled = CodeMode.compile(code)
  if (!compiled.ok) return Result.fail(compiled.error)

  const failures: Array<CodeMode.Diagnostic> = []
  const edits: Array<{ readonly start: number; readonly end: number; readonly text: string }> = []
  const blocks: Array<Descriptor> = []
  const scopes: Array<ReadonlySet<string>> = []
  const ancestors: Array<Node> = []
  // The block being walked: scopes from `base` up are its own.
  const current: Array<{
    readonly base: number
    readonly tools: Set<string>
    readonly sh: Array<ReadonlyArray<string>>
  }> = []

  const fail = (node: Node, message: string) => {
    const location = node.loc && { line: node.loc.start.line, column: node.loc.start.column + 1 }
    failures.push({
      kind: "UnsupportedSyntax",
      message: `${message}${location ? CodeMode.formatLocation(location) : ""}`,
      ...(location && { location }),
    })
  }

  const inScope = (bindings: ReadonlyArray<Identifier>, run: () => void, implicit: ReadonlyArray<string> = []) => {
    for (const binding of bindings) {
      if (options.enabled && binding.name === "propose")
        fail(binding, `'propose' is reserved for ${EXAMPLE}. Give this variable another name.`)
      if (current.length > 0 && ["tools", "sh", "require"].includes(binding.name))
        fail(binding, `A propose block cannot declare '${binding.name}'. Give this variable another name.`)
    }
    scopes.push(new Set([...bindings.map((binding) => binding.name), ...implicit]))
    run()
    scopes.pop()
  }

  const visitAll = (nodes: ReadonlyArray<Node | null | undefined>) => nodes.forEach(visit)

  // Failures stop the walk, so the first one in source order is the one reported.
  function visit(node: Node | null | undefined): void {
    if (!node || failures.length > 0) return
    if (options.enabled) checkModule(node)
    ancestors.push(node)
    visitNode(node)
    ancestors.pop()
  }

  function visitNode(node: Node): void {
    switch (node.type) {
      case "Identifier":
        return reference(node)
      case "CallExpression":
        if (node.callee.type !== "Identifier" || node.callee.name !== "propose") return visitAll(children(node))
        if (options.enabled) return propose(node, node.callee)
        if (scopes.some((scope) => scope.has("propose"))) return visitAll(children(node))
        return fail(node, "propose(spec, block) is not enabled here. Call the tools directly instead.")
      case "MemberExpression":
        visit(node.object as Node)
        return node.computed ? visit(node.property as Node) : undefined
      case "Property":
      case "MethodDefinition":
        if (node.computed) visit(node.key as Node)
        return visit(node.value)
      case "PropertyDefinition":
        // A computed key still sees the `this` around the class; the initial value sees the instance.
        if (node.computed) visit(node.key as Node)
        return inScope([], () => visit(node.value), RECEIVER)
      case "ThisExpression":
        return receiver(node, "this")
      case "Super":
        return receiver(node, "super")
      case "MetaProperty":
        return receiver(node, node.meta.name === "import" ? "import.meta" : "new.target")
      case "LabeledStatement":
        return visit(node.body)
      case "BreakStatement":
      case "ContinueStatement":
      case "ImportDeclaration":
        return
      case "ImportExpression":
        if (current.length > 0) return fail(node, "A propose block cannot import modules. Import outside it.")
        return visitAll(children(node))
      case "VariableDeclarator":
        visitPattern(node.id)
        return visit(node.init)
      case "ArrowFunctionExpression":
      case "FunctionExpression":
      case "FunctionDeclaration":
        return visitFunction(node)
      case "ClassDeclaration":
      case "ClassExpression":
        return inScope(node.id ? [node.id] : [], () => visitAll([node.superClass, node.body]))
      case "Program":
        return inScope(declarations(node.body, true), () => visitAll(node.body))
      case "StaticBlock":
        return inScope(declarations(node.body, true), () => visitAll(node.body), RECEIVER)
      case "BlockStatement":
        return inScope(declarations(node.body, false), () => visitAll(node.body))
      case "SwitchStatement":
        // The discriminant is evaluated outside the scope its cases share.
        visit(node.discriminant)
        return inScope(
          declarations(
            node.cases.flatMap((item) => item.consequent),
            false,
          ),
          () => visitAll(node.cases),
        )
      case "CatchClause":
        return inScope(node.param ? patternBindings(node.param) : [], () => {
          if (node.param) visitPattern(node.param)
          visit(node.body)
        })
      case "ForStatement":
        return inScope(lexical(node.init), () => visitAll(children(node)))
      case "ForInStatement":
      case "ForOfStatement":
        return inScope(lexical(node.left), () => visitAll(children(node)))
      default:
        return visitAll(children(node))
    }
  }

  // Parameters and body get separate scopes: a parameter's default or computed key does not see the body's variables,
  // so in `(d, x = secret) => { let secret }` the default reads the outer `secret`.
  function visitFunction(node: FunctionNode) {
    const parameters = () =>
      inScope(
        node.params.flatMap(patternBindings),
        () => {
          node.params.forEach(visitPattern)
          const body = node.body
          if (body.type !== "BlockStatement") return visit(body)
          ancestors.push(body)
          inScope(declarations(body.body, true), () => visitAll(body.body))
          ancestors.pop()
        },
        node.type === "ArrowFunctionExpression" ? [] : ["arguments", ...RECEIVER],
      )
    if (node.type !== "FunctionExpression" || !node.id) return parameters()
    inScope([node.id], parameters)
  }

  // A declared pattern binds its names; only its defaults and computed keys are expressions.
  function visitPattern(pattern: Pattern): void {
    switch (pattern.type) {
      case "AssignmentPattern":
        visitPattern(pattern.left)
        return visit(pattern.right)
      case "RestElement":
        return visitPattern(pattern.argument)
      case "ArrayPattern":
        return pattern.elements.forEach((element) => element && visitPattern(element))
      case "ObjectPattern":
        return pattern.properties.forEach((property) => {
          if (property.type === "RestElement") return visitPattern(property.argument)
          if (property.computed) visit(property.key as Node)
          visitPattern(property.value)
        })
    }
  }

  // A host global is importable by its own name, so a computed specifier could load the reserved ones.
  function checkModule(node: Node) {
    const load =
      node.type === "ImportDeclaration" || node.type === "ImportExpression"
        ? { specifier: node.source }
        : node.type === "CallExpression" && node.callee.type === "Identifier" && node.callee.name === "require"
          ? { specifier: node.arguments.at(0) }
          : undefined
    if (!load) return
    if (load.specifier?.type !== "Literal" || typeof load.specifier.value !== "string")
      return fail(node, 'Modules must be loaded by a plain string literal, such as require("path").')
    // `node:x` loads the same global as `x`.
    const name = load.specifier.value.replace(/^node:/, "")
    if (RESERVED.test(name)) fail(node, `Module '${name}' is reserved.`)
  }

  function reference(node: Identifier) {
    const parent = ancestors.at(-2)
    const scope = scopes.findLastIndex((names) => names.has(node.name))
    const block = current.at(-1)
    if (options.enabled && node.name === "propose")
      return fail(node, `'propose' can only be called directly, as ${EXAMPLE}.`)
    if (block) return blockReference(node, block, scope)
    if (options.enabled && node.name === "require" && !(parent?.type === "CallExpression" && parent.callee === node))
      fail(node, "'require' can only be called directly with a string literal, such as require(\"path\").")
  }

  function blockReference(node: Identifier, block: (typeof current)[number], scope: number) {
    if (scope >= block.base) return
    if (scope === -1 && node.name === "tools") {
      const path = toolPath(node, ancestors.slice(0, -1))
      if (path === undefined)
        return fail(node, "A propose block must call tools directly by a fixed path, as tools.<name>(...).")
      if (path === "search")
        return fail(node, "A propose block cannot call tools.search. Search outside it and pass the result in `data`.")
      block.tools.add(path)
      edits.push({ start: node.start, end: node.end, text: "__scoped[__propose_t]" })
      return
    }
    if (scope === -1 && node.name === "sh") {
      const parent = ancestors.at(-2)
      if (parent?.type !== "TaggedTemplateExpression" || parent.tag !== node)
        return fail(node, "A propose block can only use 'sh' as a template tag, as sh`command ${value}`.")
      block.sh.push(parent.quasi.quasis.map((quasi) => quasi.value.raw))
      return
    }
    // A built-in's name may still be an outer variable (`const URL = ...`).
    if (scope === -1 && isBuiltin(node.name)) return
    fail(
      node,
      `A propose block cannot use '${node.name}' from outside it. It sees only its parameter, built-ins, tools and sh: pass the value in the spec's data and read it from the parameter.`,
    )
  }

  // An arrow takes these from the code around it, so in a block they would reach an outer object. Nothing binds
  // `import.meta`, so it is always refused.
  function receiver(node: Node, name: string) {
    const block = current.at(-1)
    if (!block || scopes.findLastIndex((names) => names.has(name)) >= block.base) return
    fail(
      node,
      `A propose block cannot use '${name}' from outside it. Pass the value in the spec's data and read it from the parameter.`,
    )
  }

  function propose(node: Call, callee: Identifier) {
    if (current.length > 0) return fail(node, "A propose block cannot call propose. Make the second proposal after it.")
    const [spec, block] = node.arguments
    if (node.optional || node.arguments.length !== 2 || spec.type === "SpreadElement" || block.type === "SpreadElement")
      return fail(node, `propose takes exactly a spec and a block, as ${EXAMPLE}.`)
    if (block.type !== "ArrowFunctionExpression")
      return fail(block, `The block of propose must be an arrow function written in the call, as ${EXAMPLE}.`)
    if (block.params.length !== 1)
      return fail(block, `The block of propose takes exactly one parameter, the approved data, as ${EXAMPLE}.`)
    const restricted = defaultOrRest(block.params[0])
    if (restricted)
      return fail(restricted, "The parameter of a propose block cannot have default values or a rest element.")

    visit(spec)
    const collected = { base: scopes.length, tools: new Set<string>(), sh: new Array<ReadonlyArray<string>>() }
    current.push(collected)
    visit(block)
    current.pop()

    const descriptor = {
      id: Hash.fast(`${block.start}:${code}`).slice(0, 16),
      tools: Array.from(collected.tools),
      sh: collected.sh,
      source: code.slice(block.start, block.end),
      line: block.loc!.start.line,
    }
    blocks.push(descriptor)
    edits.push(
      // Only the callee: the text up to `spec` may hold line breaks, and a parenthesis that belongs to the spec.
      {
        start: callee.start,
        end: callee.end,
        text: `${startsStatement(callee) ? ";" : ""}(async (__propose_s, __propose_b) => { const __propose_p = await __propose.approve(${JSON.stringify(descriptor)}, __propose_s); try { return await __propose_b(__propose_p.token)(__propose_p.data) } finally { await __propose.end(__propose_p.token) } })`,
      },
      { start: block.start, end: block.start, text: "(__propose_t) => (" },
      { start: block.end, end: block.end, text: ")" },
    )
  }

  // The expansion starts with a parenthesis, which would call an unterminated statement on the line before.
  function startsStatement(callee: Identifier) {
    const index = ancestors.findLastIndex((node) => node.type === "ExpressionStatement")
    if (index === -1 || ancestors[index].start !== callee.start) return false
    return ["Program", "BlockStatement", "StaticBlock", "SwitchCase"].includes(ancestors[index - 1].type)
  }

  if (options.enabled) {
    const reserved = findReserved(compiled.value.ast)
    if (reserved) fail(reserved, `Names starting with __propose or __scoped are reserved: '${reserved.name}'.`)
  }
  visit(compiled.value.ast)
  const failure = failures.at(0)
  if (failure) return Result.fail(failure)
  return Result.succeed({
    code: edits
      .toSorted((left, right) => right.start - left.start)
      .reduce((text, edit) => text.slice(0, edit.start) + edit.text + text.slice(edit.end), code),
    blocks,
  })
}

/**
 * Whether the language defines `name` in every program. Code Mode exports no list of these names, but making a runtime
 * refuses an extension that defines one again. `search` is Code Mode's own; the other two load or compile other code.
 */
function isBuiltin(name: string) {
  if (["tools", "search", "require", "Function"].includes(name)) return false
  const known = builtins.get(name)
  if (known !== undefined) return known
  const made = Result.try({
    try: () => CodeMode.make({ extensions: [Extension.make({ name: "builtin", globals: { [name]: true } })] }),
    catch: (error) => error,
  })
  const builtin =
    Result.isFailure(made) &&
    made.failure instanceof TypeError &&
    made.failure.message === `Extension "builtin" global "${name}" is already defined.`
  builtins.set(name, builtin)
  return builtin
}

const builtins = new Map<string, boolean>()

/** The static path of the call that `root` heads (`tools.a["b-c"](...)` is `a.b-c`), if it is one. */
function toolPath(root: Node, ancestors: ReadonlyArray<Node>, path: ReadonlyArray<string> = []): string | undefined {
  const parent = ancestors.at(-1)
  const outer = ancestors.slice(0, -1)
  if (parent?.type === "ChainExpression") return toolPath(parent, outer, path)
  if (parent?.type === "CallExpression" && parent.callee === root && path.length > 0) return path.join(".")
  if (parent?.type !== "MemberExpression" || parent.object !== root) return undefined
  if (!parent.computed && parent.property.type === "Identifier")
    return toolPath(parent, outer, [...path, parent.property.name])
  if (parent.computed && parent.property.type === "Literal" && typeof parent.property.value === "string")
    return toolPath(parent, outer, [...path, parent.property.value])
}

function findReserved(node: Node): Identifier | undefined {
  if (node.type === "Identifier") return RESERVED.test(node.name) ? node : undefined
  for (const child of children(node)) {
    const found = findReserved(child)
    if (found) return found
  }
}

function defaultOrRest(pattern: Pattern): Node | undefined {
  if (pattern.type === "AssignmentPattern" || pattern.type === "RestElement") return pattern
  if (pattern.type === "ArrayPattern")
    return pattern.elements.flatMap((element) => (element && defaultOrRest(element)) ?? []).at(0)
  if (pattern.type !== "ObjectPattern") return
  return pattern.properties
    .flatMap((property) => (property.type === "RestElement" ? property : defaultOrRest(property.value)) ?? [])
    .at(0)
}

function patternBindings(pattern: Pattern): ReadonlyArray<Identifier> {
  switch (pattern.type) {
    case "Identifier":
      return [pattern]
    case "AssignmentPattern":
      return patternBindings(pattern.left)
    case "RestElement":
      return patternBindings(pattern.argument)
    case "ArrayPattern":
      return pattern.elements.flatMap((element) => (element ? patternBindings(element) : []))
    case "ObjectPattern":
      return pattern.properties.flatMap((property) =>
        patternBindings(property.type === "RestElement" ? property.argument : property.value),
      )
    default:
      return []
  }
}

/** The names a loop head declares for the loop alone; its `var`s belong to the function. */
function lexical(head: Node | null | undefined) {
  if (head?.type !== "VariableDeclaration" || head.kind === "var") return []
  return head.declarations.flatMap((item) => patternBindings(item.id))
}

/** The names a statement list declares, with every `var` nested in it when it is a whole function or program body. */
function declarations(body: ReadonlyArray<Statement>, functionBody: boolean): ReadonlyArray<Identifier> {
  return [
    ...body.flatMap((statement): ReadonlyArray<Identifier> => {
      if (statement.type === "ImportDeclaration") return statement.specifiers.map((specifier) => specifier.local)
      if (statement.type === "FunctionDeclaration" || statement.type === "ClassDeclaration") return [statement.id]
      if (statement.type === "LabeledStatement") return declarations([statement.body], false)
      return lexical(statement)
    }),
    ...(functionBody ? body.flatMap(nestedVars) : []),
  ]
}

function nestedVars(node: Node): ReadonlyArray<Identifier> {
  if (
    node.type === "FunctionDeclaration" ||
    node.type === "FunctionExpression" ||
    node.type === "ArrowFunctionExpression" ||
    node.type === "StaticBlock"
  )
    return []
  return [
    ...(node.type === "VariableDeclaration" && node.kind === "var"
      ? node.declarations.flatMap((item) => patternBindings(item.id))
      : []),
    ...children(node).flatMap(nestedVars),
  ]
}

function children(node: Node): ReadonlyArray<Node> {
  return Object.values(node).flat().filter(isNode)
}

function isNode(value: unknown): value is Node {
  return typeof value === "object" && value !== null && "type" in value && typeof value.type === "string"
}
