import type { AnyNode, ModuleDeclaration, Pattern, Program, Statement } from "acorn"
import { Result } from "effect"
import type { Diagnostic, DiagnosticKind } from "./codemode.js"
import { diagnostic } from "./diagnostic.js"
import { formatLocation, moduleName, parseProgram } from "psychoscript/effect"

/** Whether a binding can be reassigned, or redeclared at a REPL session's top level. */
export type BindingKind = "const" | "session-const" | "mutable"

type Scope = Map<string, BindingKind>

/**
 * Extracts every `tools.<path>` referenced by a Code Mode program, in first-seen order. Fails on syntax errors,
 * dynamic bracket access (`tools[name]`), or aliasing/passing `tools` rather than calling `tools.<path>(...)` directly.
 */
export function scanTools(code: string): Result.Result<ReadonlyArray<string>, Diagnostic> {
  if (code.trim().length === 0) return Result.fail({ kind: "ParseError", message: "Code cannot be empty." })
  const parsed = parseProgram(code, { typescript: true })
  if (!parsed.ok) return Result.fail(diagnostic(parsed.error))
  return scanProgram(parsed.program, []).pipe(Result.map((scanned) => scanned.tools))
}

interface ProgramScan {
  readonly tools: ReadonlyArray<string>
  readonly globals: ReadonlyMap<string, ReadonlyArray<GlobalUse>>
  readonly modules: ReadonlySet<string>
}

interface GlobalUse {
  readonly member?: string
  // First non-forwarding member used on a call's result. Undefined means the value escaped or was used dynamically.
  readonly resultMembers: Iterable<string | undefined>
}

/** Scans a parsed program's static tool calls, references to the given globals, and literal module loads. */
export function scanProgram(
  program: Program,
  globals: ReadonlyArray<string>,
  forwardingMembers: ReadonlyArray<string> = [],
): Result.Result<ProgramScan, Diagnostic> {
  const tools = new Set<string>()
  const referenced = new Map<string, GlobalUse[]>()
  const localUses = new Map<Scope, Map<string, Set<string | undefined>>>()
  const modules = new Set<string>()
  const scopes: Array<Scope> = [collectScope(program.body, true)]
  const ancestors: Array<AnyNode> = []

  // A binding may be referenced in a closure before its initializer appears in the walk.
  const bindingUses = (scope: Scope, name: string) => {
    const locals = localUses.get(scope) ?? new Map<string, Set<string | undefined>>()
    localUses.set(scope, locals)
    const uses = locals.get(name) ?? new Set<string | undefined>()
    locals.set(name, uses)
    return uses
  }

  const visit = (node: AnyNode | null | undefined): Diagnostic | undefined => {
    if (!node) return undefined

    if (node.type === "Identifier" && (globals.length > 0 || node.name === "tools") && isReference(node, ancestors)) {
      const scope = scopes.findLast((scope) => scope.has(node.name))
      if (scope && globals.length > 0)
        bindingUses(scope, node.name).add(resultMember(node, ancestors, ancestors.length - 1, forwardingMembers))

      if (!scope && node.name === "tools") {
        const chain = readStaticToolCall(node, ancestors)
        if (!chain.ok) return atNode("UnsupportedSyntax", chain.node, chain.reason)
        tools.add(chain.path)
        return undefined
      }

      if (!scope && globals.includes(node.name)) {
        const uses = referenced.get(node.name) ?? []
        referenced.set(node.name, uses)
        const property = ancestors.at(-1)
        const member =
          property?.type === "MemberExpression" && property.object === node ? memberName(property) : undefined
        const call = ancestors.at(-2)
        if (member === undefined || call?.type !== "CallExpression" || call.callee !== property) {
          uses.push({ member, resultMembers: [undefined] })
          return undefined
        }
        const result = valueUse(call, ancestors, ancestors.length - 3)
        if (result.parent?.type === "ExpressionStatement") {
          uses.push({ member, resultMembers: [] })
          return undefined
        }
        if (
          result.parent?.type === "VariableDeclarator" &&
          result.parent.init === result.value &&
          result.parent.id.type === "Identifier"
        ) {
          const name = result.parent.id.name
          const binding = scopes.findLast((scope) => scope.has(name))
          if (binding) {
            uses.push({ member, resultMembers: bindingUses(binding, name) })
            return undefined
          }
        }
        uses.push({ member, resultMembers: [resultMember(result.value, ancestors, result.index, forwardingMembers)] })
      }
    }

    // `import`/`require` of "tools" would reach tools the scan never sees.
    const loaded = loadedModule(node)
    if (loaded !== undefined) {
      const name = loaded === null ? undefined : moduleName(loaded)
      if (name === undefined || name === "tools")
        return atNode(
          "UnsupportedSyntax",
          node,
          "Automation code must call tools directly as tools.<name>(...), not import or require them.",
        )
      modules.add(name)
    }

    const pushedScope = enterNodeScope(node, ancestors.at(-1))
    ancestors.push(node)
    // A switch's discriminant is evaluated outside the scope its cases share.
    const outer = node.type === "SwitchStatement" ? visit(node.discriminant) : undefined
    if (pushedScope) scopes.push(pushedScope)

    const error =
      node.type === "SwitchStatement"
        ? (outer ?? node.cases.reduce<Diagnostic | undefined>((found, item) => found ?? visit(item), undefined))
        : visitChildren(node, visit)

    ancestors.pop()
    if (pushedScope) scopes.pop()
    return error
  }

  const failure = visit(program)
  if (failure) return Result.fail(failure)
  return Result.succeed({ tools: [...tools], globals: referenced, modules })
}

export interface PreflightProgramOptions {
  /** Outer names already bound (built-ins, host globals, per-call bindings, and persistent session bindings). */
  readonly globals: ReadonlyMap<string, BindingKind>
  /** Name of a live global object whose own properties bare identifiers read and write (e.g. `globalThis`). */
  readonly globalObject?: string | undefined
  /** Skip unknown-identifier checks when outer bindings may exist outside `globals`. */
  readonly allowUnknownIdentifiers?: boolean | undefined
  /** Whether a static `import` specifier is provided by the runtime; missing imports fail before execution starts. */
  readonly hasModule?: ((specifier: string) => boolean) | undefined
  /** Returns the `UnknownTool` message and hints when a static `tools.<path>` call cannot resolve. */
  readonly checkTool?:
    | ((path: string) => { readonly message: string; readonly suggestions?: ReadonlyArray<string> } | undefined)
    | undefined
}

/**
 * Checks a parsed program for static errors that fail when reached — undeclared identifiers, assignments to constants,
 * and directly awaited or returned top-level calls to unknown static `tools.<path>` targets — before any code or tool
 * call executes.
 *
 * Skips `typeof`-probed names, `try` blocks with a `catch`, nested function bodies when the program contains an error
 * handler (`try/catch`, `.catch`, 2-arg `.then`, `Promise.allSettled`, or `Promise.any`), and unknown identifiers in a
 * session cell that touches its `globalObject`. Does not analyze branch reachability, so an error in an untaken branch
 * (such as `if (false)`) is still reported.
 */
export function preflightProgram(program: Program, options: PreflightProgramOptions): Diagnostic | undefined {
  // Static imports are hoisted and run before any statement or tool call; let the runtime report a missing module first.
  if (
    options.hasModule !== undefined &&
    program.body.some(
      (statement) =>
        statement.type === "ImportDeclaration" &&
        typeof statement.source.value === "string" &&
        !options.hasModule!(statement.source.value),
    )
  ) {
    return undefined
  }
  const scopes: Array<Scope> = [collectScope(program.body, true)]
  const ancestors: Array<AnyNode> = []
  const probed = new Set<string>()
  const issues: Array<{ readonly unknown?: string; readonly inFunction: boolean; readonly diagnostic: Diagnostic }> = []
  const lastStatement = program.body.at(-1)
  let touchesGlobalObject = false
  let hasErrorHandler = false
  let tryDepth = 0
  let fnDepth = 0

  const visit = (node: AnyNode | null | undefined): undefined => {
    if (!node) return undefined

    if (isErrorHandlerCall(node)) hasErrorHandler = true

    if (node.type === "Identifier") {
      const role = identifierRole(node, ancestors)
      if (role === "read" || role === "write") {
        const parent = ancestors.at(-1)
        const isTypeof = parent?.type === "UnaryExpression" && parent.operator === "typeof" && parent.argument === node
        const isDelete = parent?.type === "UnaryExpression" && parent.operator === "delete" && parent.argument === node
        const local = scopes.findLast((scope) => scope.has(node.name))?.get(node.name)
        const kind = local ?? options.globals.get(node.name)

        if (local === undefined && isTypeof) probed.add(node.name)
        // A cell that touches `globalThis` (even inside `try`) can define properties that bare names resolve to.
        if (local === undefined && !isTypeof && options.globalObject === node.name) touchesGlobalObject = true

        if (tryDepth === 0 && !isTypeof && !isDelete) {
          const inFunction = fnDepth > 0
          if (kind === undefined) {
            if (!options.allowUnknownIdentifiers) {
              issues.push({
                unknown: node.name,
                inFunction,
                diagnostic: atNode(
                  "ExecutionFailure",
                  node,
                  `ReferenceError: Unknown identifier '${node.name}'.`,
                  role === "write"
                    ? [`Declare '${node.name}' with const or let first (e.g. const ${node.name} = ...).`]
                    : undefined,
                ),
              })
            }
          } else if (role === "write" && kind !== "mutable") {
            issues.push({
              inFunction,
              diagnostic: atNode(
                "ExecutionFailure",
                node,
                `TypeError: Cannot assign to constant '${node.name}'.`,
                kind === "session-const"
                  ? [
                      `Redeclare '${node.name}' at the top level (e.g. const ${node.name} = ...) or declare it with let.`,
                    ]
                  : undefined,
              ),
            })
          } else if (fnDepth === 0 && local === undefined && node.name === "tools" && options.checkTool !== undefined) {
            const chain = readStaticToolCall(node, ancestors)
            if (chain.ok && isUnhandledToolCall(chain.call, ancestors, chain.callIndex, lastStatement, scopes)) {
              const miss = options.checkTool(chain.path)
              if (miss !== undefined) {
                issues.push({
                  inFunction: false,
                  diagnostic: atNode("UnknownTool", chain.call, `Error: ${miss.message}`, miss.suggestions),
                })
              }
            }
          }
        }
      }
    }

    const pushedScope = enterNodeScope(node, ancestors.at(-1))
    const entersFunction = isFunctionNode(node)
    ancestors.push(node)
    if (entersFunction) fnDepth += 1
    if (node.type === "SwitchStatement") {
      visit(node.discriminant)
      if (pushedScope) scopes.push(pushedScope)
      for (const item of node.cases) visit(item)
    } else if (node.type === "TryStatement") {
      if (node.handler) {
        hasErrorHandler = true
        tryDepth += 1
      }
      visit(node.block)
      if (node.handler) tryDepth -= 1
      visit(node.handler)
      visit(node.finalizer)
    } else {
      if (pushedScope) scopes.push(pushedScope)
      visitChildren(node, visit)
    }
    if (entersFunction) fnDepth -= 1
    ancestors.pop()
    if (pushedScope) scopes.pop()
    return undefined
  }

  visit(program)
  return issues.find(
    (item) =>
      (!item.inFunction || !hasErrorHandler) &&
      (item.unknown === undefined || (!touchesGlobalObject && !probed.has(item.unknown))),
  )?.diagnostic
}

function atNode(kind: DiagnosticKind, node: AnyNode, message: string, suggestions?: ReadonlyArray<string>): Diagnostic {
  const loc = node.loc?.start ? { line: node.loc.start.line, column: node.loc.start.column + 1 } : undefined
  return {
    kind,
    message: `${message}${loc ? formatLocation(loc) : ""}`,
    ...(loc ? { location: loc } : {}),
    ...(suggestions && suggestions.length > 0 ? { suggestions } : {}),
  }
}

function isErrorHandlerCall(node: AnyNode): boolean {
  if (node.type !== "CallExpression" || node.callee.type !== "MemberExpression") return false
  const method = memberName(node.callee)
  if (method === "catch") return true
  if (method === "then" && node.arguments.length >= 2) return true
  return (
    node.callee.object.type === "Identifier" &&
    node.callee.object.name === "Promise" &&
    (method === "allSettled" || method === "any")
  )
}

// Missing `tools.*` calls return rejected promises (unawaited ones only warn), so only flag top-level calls whose
// rejection flows straight into `await`, `return`, or the program's final expression without being caught or stored.
function isUnhandledToolCall(
  call: AnyNode,
  ancestors: ReadonlyArray<AnyNode>,
  callIndex: number,
  lastStatement: Statement | ModuleDeclaration | undefined,
  scopes: ReadonlyArray<Scope>,
): boolean {
  let current = call
  let index = callIndex - 1
  while (index >= 0) {
    const parent = ancestors[index]!
    if (parent.type === "ChainExpression" && parent.expression === current) {
      current = parent
      index -= 1
      continue
    }
    if ((parent.type === "AwaitExpression" || parent.type === "ReturnStatement") && parent.argument === current) {
      return true
    }
    if (parent.type === "ExpressionStatement" && parent === lastStatement && parent.expression === current) {
      return true
    }
    const outer = index >= 1 ? ancestors[index - 1] : undefined
    if (
      parent.type === "MemberExpression" &&
      parent.object === current &&
      outer?.type === "CallExpression" &&
      outer.callee === parent
    ) {
      const method = memberName(parent)
      if ((method === "then" && outer.arguments.length < 2) || method === "finally") {
        current = outer
        index -= 2
        continue
      }
      return false
    }
    if (
      parent.type === "ArrayExpression" &&
      outer?.type === "CallExpression" &&
      outer.arguments[0] === parent &&
      outer.callee.type === "MemberExpression" &&
      outer.callee.object.type === "Identifier" &&
      outer.callee.object.name === "Promise" &&
      memberName(outer.callee) === "all" &&
      !scopes.some((scope) => scope.has("Promise"))
    ) {
      current = outer
      index -= 2
      continue
    }
    return false
  }
  return false
}

function memberName(node: Extract<AnyNode, { type: "MemberExpression" }>) {
  if (!node.computed && node.property.type === "Identifier") return node.property.name
  if (node.computed && node.property.type === "Literal" && typeof node.property.value === "string")
    return node.property.value
}

/** Skip wrappers that leave the wrapped value available for another access. */
function valueUse(value: AnyNode, ancestors: ReadonlyArray<AnyNode>, index: number) {
  for (; index >= 0; index--) {
    const parent = ancestors[index]
    if (
      (parent.type === "AwaitExpression" && parent.argument === value) ||
      (parent.type === "ChainExpression" && parent.expression === value)
    ) {
      value = parent
      continue
    }
    return { value, parent, index }
  }
  return { value, parent: undefined, index }
}

function resultMember(
  value: AnyNode,
  ancestors: ReadonlyArray<AnyNode>,
  index: number,
  forwardingMembers: ReadonlyArray<string>,
): string | undefined {
  const use = valueUse(value, ancestors, index)
  if (use.parent?.type !== "MemberExpression" || use.parent.object !== use.value) return
  const name = memberName(use.parent)
  if (name === undefined || !forwardingMembers.includes(name)) return name
  const call = ancestors[use.index - 1]
  if (call?.type === "CallExpression" && call.callee === use.parent)
    return resultMember(call, ancestors, use.index - 2, forwardingMembers)
}

/** The module an `import` or `require(...)` loads, `null` when it is computed, or `undefined` for other nodes. */
function loadedModule(node: AnyNode): string | null | undefined {
  const specifier =
    node.type === "ImportDeclaration" || node.type === "ImportExpression"
      ? node.source
      : node.type === "CallExpression" && node.callee.type === "Identifier" && node.callee.name === "require"
        ? node.arguments[0]
        : undefined
  if (specifier === undefined) return undefined
  return specifier.type === "Literal" && typeof specifier.value === "string" ? specifier.value : null
}

function isFunctionNode(
  node: AnyNode,
): node is Extract<AnyNode, { type: "FunctionDeclaration" | "FunctionExpression" | "ArrowFunctionExpression" }> {
  return (
    node.type === "FunctionDeclaration" || node.type === "FunctionExpression" || node.type === "ArrowFunctionExpression"
  )
}

function isReference(node: AnyNode, ancestors: ReadonlyArray<AnyNode>): boolean {
  const role = identifierRole(node, ancestors)
  return role === "read" || role === "write"
}

function identifierRole(node: AnyNode, ancestors: ReadonlyArray<AnyNode>): "none" | "binding" | "read" | "write" {
  const parent = ancestors.at(-1)
  if (!parent) return "read"
  if (
    parent.type === "ImportSpecifier" ||
    parent.type === "ImportDefaultSpecifier" ||
    parent.type === "ImportNamespaceSpecifier" ||
    parent.type === "MetaProperty"
  ) {
    return "none"
  }
  if (parent.type === "ExportSpecifier" && parent.exported === node) return "none"
  if (parent.type === "MemberExpression" && parent.property === node && !parent.computed) return "none"
  // Acorn emits separate Identifier nodes for a shorthand Property's key and value, so skip the key and visit value once.
  if (parent.type === "Property" && parent.key === node && !parent.computed) return "none"
  if (
    (parent.type === "MethodDefinition" || parent.type === "PropertyDefinition") &&
    parent.key === node &&
    !parent.computed
  ) {
    return "none"
  }
  if (
    (parent.type === "LabeledStatement" || parent.type === "BreakStatement" || parent.type === "ContinueStatement") &&
    parent.label === node
  ) {
    return "none"
  }
  if (
    (parent.type === "FunctionDeclaration" ||
      parent.type === "FunctionExpression" ||
      parent.type === "ClassDeclaration" ||
      parent.type === "ClassExpression") &&
    parent.id === node
  ) {
    return "none"
  }
  if (parent.type === "UpdateExpression" && parent.argument === node) return "write"

  // Walk up destructuring targets to tell declarations (`const { a } = x`) from assignments (`({ a } = x)`).
  let current = node
  for (let index = ancestors.length - 1; index >= 0; index--) {
    const holder = ancestors[index]!
    if (holder.type === "AssignmentPattern" && holder.left === current) {
      current = holder
      continue
    }
    if (holder.type === "RestElement" && holder.argument === current) {
      current = holder
      continue
    }
    if (holder.type === "ArrayPattern" || holder.type === "ObjectPattern") {
      current = holder
      continue
    }
    if (holder.type === "Property" && holder.value === current && ancestors[index - 1]?.type === "ObjectPattern") {
      current = ancestors[index - 1]!
      index -= 1
      continue
    }
    if (holder.type === "VariableDeclarator" && holder.id === current) return "binding"
    if (holder.type === "CatchClause" && holder.param === current) return "binding"
    if (isFunctionNode(holder) && holder.params.includes(current as Pattern)) return "binding"
    if (holder.type === "AssignmentExpression" && holder.left === current) {
      // Logical assignment short-circuits without writing when the LHS already satisfies the operator.
      return holder.operator === "&&=" || holder.operator === "||=" || holder.operator === "??=" ? "read" : "write"
    }
    if ((holder.type === "ForInStatement" || holder.type === "ForOfStatement") && holder.left === current) {
      return "write"
    }
    break
  }
  return "read"
}

function readStaticToolCall(
  root: AnyNode,
  ancestors: ReadonlyArray<AnyNode>,
):
  | { readonly ok: true; readonly path: string; readonly call: AnyNode; readonly callIndex: number }
  | { readonly ok: false; readonly node: AnyNode; readonly reason: string } {
  const segments: Array<string> = []
  let current = root
  let index = ancestors.length - 1

  while (index >= 0) {
    const parent = ancestors[index]!
    if (parent.type === "ChainExpression" && parent.expression === current) {
      current = parent
      index -= 1
      continue
    }
    if (parent.type !== "MemberExpression" || parent.object !== current) break
    const member = memberName(parent)
    if (member === undefined) {
      return {
        ok: false,
        node: parent.property,
        reason:
          "Automation code must reference tools statically (e.g. tools.slack.read_thread), not with dynamic bracket expressions.",
      }
    }
    segments.push(member)
    current = parent
    index -= 1
  }

  const callParent = index >= 0 ? ancestors[index] : undefined
  if (segments.length === 0 || callParent?.type !== "CallExpression" || callParent.callee !== current) {
    return {
      ok: false,
      node: current,
      reason: "Automation code must call tools directly as tools.<name>(...), not alias or pass the tools object.",
    }
  }
  return { ok: true, path: segments.join("."), call: callParent, callIndex: index }
}

function enterNodeScope(node: AnyNode, parent: AnyNode | undefined): Scope | undefined {
  if (isFunctionNode(node)) {
    const names: Scope = new Map()
    // A named function expression's own name is immutable unless shadowed by a parameter or body declaration.
    if (node.type === "FunctionExpression" && node.id) names.set(node.id.name, "const")
    if (node.type !== "ArrowFunctionExpression") names.set("arguments", "mutable")
    for (const param of node.params) collectPattern(param, names, "mutable")
    return names
  }
  // A class's own name is immutable inside its heritage and body, even though a ClassDeclaration is mutable outside.
  if ((node.type === "ClassDeclaration" || node.type === "ClassExpression") && node.id) {
    return new Map([[node.id.name, "const"]])
  }
  if (node.type === "BlockStatement") {
    const isFunctionBody = parent !== undefined && isFunctionNode(parent) && parent.body === node
    return collectScope(node.body, isFunctionBody)
  }
  // All cases of a switch share one lexical scope; a static block is function-like, so its `var`s stay inside it.
  if (node.type === "SwitchStatement")
    return collectScope(
      node.cases.flatMap((c) => c.consequent),
      false,
    )
  if (node.type === "StaticBlock") return collectScope(node.body, true)
  if (node.type === "CatchClause") {
    const names: Scope = new Map()
    if (node.param) collectPattern(node.param, names, "mutable")
    return names
  }
  const loopHead =
    node.type === "ForStatement"
      ? node.init
      : node.type === "ForInStatement" || node.type === "ForOfStatement"
        ? node.left
        : undefined
  if (loopHead?.type === "VariableDeclaration" && loopHead.kind !== "var") {
    const names: Scope = new Map()
    const kind: BindingKind = loopHead.kind === "const" ? "const" : "mutable"
    for (const decl of loopHead.declarations) collectPattern(decl.id, names, kind)
    return names
  }
  return undefined
}

function collectScope(body: ReadonlyArray<Statement | ModuleDeclaration>, includeVar: boolean): Scope {
  const names: Scope = new Map()
  for (const statement of body) {
    if (statement.type === "ImportDeclaration") {
      for (const specifier of statement.specifiers) names.set(specifier.local.name, "const")
    }
    if (statement.type === "FunctionDeclaration" && statement.id) names.set(statement.id.name, "mutable")
    if (statement.type === "ClassDeclaration" && statement.id) names.set(statement.id.name, "mutable")
    if (statement.type === "VariableDeclaration" && (includeVar || statement.kind !== "var")) {
      const kind: BindingKind = statement.kind === "const" ? "const" : "mutable"
      for (const decl of statement.declarations) collectPattern(decl.id, names, kind)
    }
  }
  if (includeVar) collectNestedVars(body, names)
  return names
}

function collectNestedVars(statements: ReadonlyArray<Statement | ModuleDeclaration>, names: Scope) {
  const walkStmt = (node: AnyNode | null | undefined) => {
    if (!node) return
    if (isFunctionNode(node) || node.type === "StaticBlock") return
    if (node.type === "VariableDeclaration" && node.kind === "var") {
      for (const decl of node.declarations) collectPattern(decl.id, names, "mutable")
    }
    visitChildren(node, (child) => {
      walkStmt(child)
      return undefined
    })
  }
  for (const stmt of statements) walkStmt(stmt)
}

function collectPattern(pattern: Pattern, names: Scope, kind: BindingKind) {
  switch (pattern.type) {
    case "Identifier":
      names.set(pattern.name, kind)
      return
    case "AssignmentPattern":
      collectPattern(pattern.left, names, kind)
      return
    case "RestElement":
      collectPattern(pattern.argument, names, kind)
      return
    case "ArrayPattern":
      for (const element of pattern.elements) if (element) collectPattern(element, names, kind)
      return
    case "ObjectPattern":
      for (const prop of pattern.properties) {
        if (prop.type === "RestElement") collectPattern(prop.argument, names, kind)
        if (prop.type === "Property") collectPattern(prop.value, names, kind)
      }
      return
    case "MemberExpression":
      return
  }
}

function visitChildren(
  node: AnyNode,
  visit: (child: AnyNode | null | undefined) => Diagnostic | undefined,
): Diagnostic | undefined {
  for (const [key, value] of Object.entries(node as unknown as Record<string, unknown>)) {
    if (key === "type" || key === "start" || key === "end" || key === "loc" || key === "range") continue
    if (Array.isArray(value)) {
      for (const item of value) {
        if (isAstNode(item)) {
          const error = visit(item)
          if (error) return error
        }
      }
      continue
    }
    if (isAstNode(value)) {
      const error = visit(value)
      if (error) return error
    }
  }
  return undefined
}

function isAstNode(value: unknown): value is AnyNode {
  return typeof value === "object" && value !== null && "type" in value && typeof value.type === "string"
}
