// Emits Rust types from Effect schema representations.
import type { SchemaRepresentation } from "effect"

type R = SchemaRepresentation.Representation
type Objects = SchemaRepresentation.Objects
/** A generated common-field method: the JSON path it reads, the field's Rust type, and what it returns. */
type Accessor = { keys: Array<string>; field: string; ret: string; parent?: string }

const keywords = new Set(
  "as async await break const continue crate dyn else enum extern false fn for gen if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while abstract become box do final macro override priv try typeof unsized virtual yield".split(
    " ",
  ),
)

export function pascal(value: string) {
  const name = value
    .split(/[^A-Za-z0-9]+/)
    .filter(Boolean)
    .map((part) => `${part[0].toUpperCase()}${part.slice(1)}`)
    .join("")
  return /^[A-Za-z]/.test(name) ? name : `V${name}`
}

export function snake(value: string) {
  const name = value
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1_$2")
    .split(/[^A-Za-z0-9]+/)
    .filter(Boolean)
    .join("_")
    .toLowerCase()
  const safe = /^[a-z_]/.test(name) ? name : `v${name}`
  if (safe === "self" || safe === "super" || safe === "crate" || safe === "_") return `${safe}_`
  return keywords.has(safe) ? `r#${safe}` : safe
}

// Other names a field also reads. `Prompt.MediaFileAttachment`, which a message read with the
// `experimental-media-uri` capability may return, names its bytes by a `media:<hash>` ref in `uri`; ClientApi has only
// `Prompt.FileAttachment`, so its `data` holds either the base64 or the ref.
const ALIASES: Record<string, Record<string, string>> = { PromptFileAttachment: { data: "uri" } }

/** Turns representations into Rust items. `type(r, hint)` returns a Rust type expression and emits what it names. */
export class Types {
  readonly items: Array<string> = []
  private readonly names = new Set<string>()
  private readonly referenced = new Map<string, string>()
  private readonly defaultable = new Set<string>()
  // `f64` and its aliases (`MoneyUSD`), whose fields serialize whole values as integers.
  private readonly floats = new Set<string>(["f64"])
  private readonly visiting = new Set<string>()
  // Anonymous objects and unions by shape, so equal shapes (such as every `location` query) share one type.
  private readonly shapes = new Map<string, string>()
  // The tag key of every generated tagged enum, so an outer union can delegate `tag()` to an inner one.
  private readonly taggedKeys = new Map<string, string>()
  // The fields of every generated struct, the target of every `pub type` alias, the string newtypes, and
  // `Copy` scalars with their aliases (`EventSeq`), so a tagged enum can read the fields its members share.
  private readonly structs = new Map<string, Array<{ key: string; ident: string; type: string; attrs: Array<string> }>>()
  private readonly aliases = new Map<string, string>()
  private readonly strings = new Set<string>()
  private readonly scalars = new Map<string, string>([
    ["f64", "f64"],
    ["i64", "i64"],
    ["bool", "bool"],
  ])
  // The common-field accessors of every generated tagged enum, so an outer enum can delegate to an inner one.
  private readonly accessors = new Map<string, Map<string, Accessor>>()
  // Where each struct's item is, each tagged enum's member types and the literals of the tag types, so a union can
  // retype its members' tags.
  private readonly structItems = new Map<string, number>()
  private readonly members = new Map<string, Array<string>>()
  private readonly tags = new Set<string>()

  constructor(private readonly references: SchemaRepresentation.References) {}

  /** Reserves a unique type name based on `seed`. */
  name(seed: string) {
    const base = pascal(seed)
    let name = base
    for (let index = 2; this.names.has(name); index++) name = `${base}${index}`
    this.names.add(name)
    return name
  }

  deref(r: R): R {
    if (r._tag === "Reference") return this.deref(this.references[r.$ref])
    if (r._tag === "Suspend") return this.deref(r.thunk)
    return r
  }

  isDefault(type: string) {
    return (
      /^(Option|Vec|IndexMap)</.test(type) ||
      ["String", "bool", "i64", "f64", "serde_json::Value", "()"].includes(type) ||
      this.defaultable.has(type)
    )
  }

  type(r: R, hint: string): string {
    switch (r._tag) {
      case "Reference":
        return this.reference(r.$ref)
      case "Suspend":
        return this.type(r.thunk, hint)
      case "String":
      case "TemplateLiteral":
      case "Enum":
        return "String"
      case "Number":
        return integer(r) ? "i64" : "f64"
      case "Boolean":
        return "bool"
      case "Literal":
        return literalType(r.literal)
      case "Null":
      case "Undefined":
      case "Void":
      case "Never":
        return "()"
      case "Objects":
        // An empty struct schema accepts any value but `null` and keeps it as it is, extra keys included.
        // It says nothing about its role, so it keeps its own name instead of sharing one.
        if (r.propertySignatures.length === 0 && r.indexSignatures.length === 0) {
          const name = this.name(hint)
          this.defaultable.add(name)
          this.items.push(`/// Any value but \`null\`.\npub type ${name} = crate::de::NotNull;`)
          return name
        }
        return this.shaped(r, () => this.objects(r, this.name(hint), hint))
      case "Arrays":
        return this.arrays(r, hint)
      case "Union":
        return this.shaped(r, () => this.union(r, hint, undefined))
      default:
        return "serde_json::Value"
    }
  }

  private shaped(r: R, make: () => string) {
    const key = JSON.stringify(r, (_, value) => (typeof value === "bigint" ? `${value}n` : value))
    const existing = this.shapes.get(key)
    if (existing !== undefined) return existing
    const type = make()
    this.shapes.set(key, type)
    return type
  }

  private reference(ref: string): string {
    const existing = this.referenced.get(ref)
    if (existing !== undefined) return existing
    // The same schema reached through SSE and REST can come out as `Ref` and `Ref_1`, differing only in
    // what Rust does not see (JSON vs unknown, finiteness checks). Such twins share one type, as
    // httpapi-codegen collapses them (`packages/httpapi-codegen/src/index.ts:1436-1449`).
    const base = ref.replace(/_\d+$/, "")
    if (
      base !== ref &&
      this.references[base] !== undefined &&
      this.sameRust(this.references[ref], this.references[base])
    ) {
      const type = this.reference(base)
      this.referenced.set(ref, type)
      return type
    }
    if (this.visiting.has(ref)) throw new Error(`Recursive schema reference is not supported: ${ref}`)
    this.visiting.add(ref)
    const target = this.references[ref]
    const resolved = this.deref(target)
    const result = (() => {
      if (resolved._tag === "Objects" && resolved.propertySignatures.length > 0) {
        const name = this.name(ref)
        this.referenced.set(ref, name)
        return this.objects(resolved, name, name)
      }
      if (resolved._tag === "Union") {
        const shape = this.union(resolved, ref, ref)
        return shape
      }
      if (resolved._tag === "String" || resolved._tag === "TemplateLiteral") {
        const name = this.name(ref)
        this.defaultable.add(name)
        this.strings.add(name)
        this.items.push(newtype(name, ref))
        return name
      }
      const type = this.type(target, ref)
      if (/^[A-Z][A-Za-z0-9]*$/.test(type) && !["String"].includes(type)) return type
      const name = this.name(ref)
      if (this.isDefault(type)) this.defaultable.add(name)
      if (this.floats.has(type)) this.floats.add(name)
      this.aliases.set(name, type)
      const scalar = this.scalars.get(type)
      if (scalar !== undefined) this.scalars.set(name, scalar)
      this.items.push(`/// \`${ref}\`\npub type ${name} = ${type};`)
      return name
    })()
    this.visiting.delete(ref)
    this.referenced.set(ref, result)
    return result
  }

  private arrays(r: SchemaRepresentation.Arrays, hint: string): string {
    if (r.elements.length === 0 && r.rest.length === 1) return `Vec<${this.type(r.rest[0], `${hint}Item`)}>`
    // `Schema.NonEmptyArray(T)` is `[T, ...T[]]`: leading elements of the rest type are still a list of T.
    if (
      r.rest.length === 1 &&
      r.elements.every((element) => !element.isOptional && this.sameRust(element.type, r.rest[0]))
    ) {
      return `Vec<${this.type(r.rest[0], `${hint}Item`)}>`
    }
    if (r.rest.length === 0 && r.elements.every((element) => !element.isOptional)) {
      return `(${r.elements.map((element, index) => `${this.type(element.type, `${hint}${index}`)},`).join(" ")})`
    }
    return "Vec<serde_json::Value>"
  }

  /** A struct, or a map for an object with only index signatures. */
  objects(r: Objects, name: string, hint: string): string {
    const index = r.indexSignatures[0]
    const value = index === undefined ? undefined : this.type(index.type, `${hint}Value`)
    if (r.propertySignatures.length === 0 && value !== undefined) {
      this.names.delete(name)
      return `IndexMap<String, ${value}>`
    }
    const used = new Set<string>()
    const record: Array<{ key: string; ident: string; type: string; attrs: Array<string> }> = []
    const fields = r.propertySignatures.flatMap((property) => {
      const key = String(property.name)
      const field = this.field(property.type, property.isOptional, `${hint}${pascal(key)}`)
      if (field === undefined) return []
      let ident = snake(key)
      for (let i = 2; used.has(ident); i++) ident = `${snake(key)}_${i}`
      used.add(ident)
      const plain = ident.replace(/^r#/, "")
      const alias = ALIASES[name]?.[key]
      const attrs = [
        plain === key ? undefined : `rename = ${JSON.stringify(key)}`,
        alias === undefined ? undefined : `alias = ${JSON.stringify(alias)}`,
        ...field.attrs,
      ].filter((attr) => attr !== undefined)
      record.push({ key, ident, type: field.type, attrs })
      const doc = docOf(property.annotations)
      return [
        `${doc}${attrs.length ? `    #[serde(${attrs.join(", ")})]\n` : ""}    pub ${ident}: ${field.type},`,
        field.type,
      ]
    })
    const lines = fields.filter((_, i) => i % 2 === 0)
    const types = fields.filter((_, i) => i % 2 === 1)
    if (value !== undefined) {
      lines.push(`    #[serde(flatten)]\n    pub extra: IndexMap<String, ${value}>,`)
      types.push("IndexMap")
    }
    const defaults = types.every((type) => this.isDefault(type) || type === "IndexMap")
    if (defaults) this.defaultable.add(name)
    this.structs.set(name, record)
    this.structItems.set(name, this.items.length)
    this.items.push(
      `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize${defaults ? ", Default" : ""})]\npub struct ${name} {\n${lines.join("\n")}\n}`,
    )
    return name
  }

  /** A field type with its serde attributes, or undefined for a field that can only be absent. */
  field(r: R, optional: boolean, hint: string) {
    const members = r._tag === "Union" ? flatten(r.types) : [r]
    const present = members.filter((member) => !["Undefined", "Never", "Void"].includes(this.deref(member)._tag))
    if (present.length === 0) return undefined
    const nullable = present.some((member) => this.deref(member)._tag === "Null")
    const rest = present.filter((member) => this.deref(member)._tag !== "Null")
    const inner =
      rest.length === 0
        ? "()"
        : rest.length === 1
          ? this.type(rest[0], hint)
          : this.type({ ...(r as SchemaRepresentation.Union), types: rest }, hint)
    // JSON.stringify writes a whole number as `3`; serde writes an `f64` as `3.0`.
    const float = this.floats.has(inner)
    if (float && optional && nullable) throw new Error(`An optional and nullable number is not supported: ${hint}`)
    if (float && (optional || nullable))
      return {
        type: `Option<${inner}>`,
        attrs: [
          "default",
          'serialize_with = "crate::ser::option_number"',
          ...(optional ? ['skip_serializing_if = "Option::is_none"'] : []),
        ],
      }
    if (float) return { type: inner, attrs: ['serialize_with = "crate::ser::number"'] }
    if (optional && nullable) {
      return {
        type: `Option<Option<${inner}>>`,
        attrs: ["default", 'deserialize_with = "crate::de::double_option"', 'skip_serializing_if = "Option::is_none"'],
      }
    }
    if (optional) return { type: `Option<${inner}>`, attrs: ["default", 'skip_serializing_if = "Option::is_none"'] }
    if (nullable) return { type: `Option<${inner}>`, attrs: ["default"] }
    return { type: inner, attrs: [] as Array<string> }
  }

  /**
   * Whether two representations produce the same Rust type: it ignores annotations and checks other
   * than `isInt`, treats unknown, any, and declarations alike, and follows references with equal base names.
   * It also ignores what the JSON transport adds on the REST side (see `wire`).
   */
  sameRust(left: R, right: R, seen = new Set<string>()): boolean {
    const a = wire(left)
    const b = wire(right)
    if (a._tag === "Suspend") return this.sameRust(a.thunk, b, seen)
    if (b._tag === "Suspend") return this.sameRust(a, b.thunk, seen)
    if (a._tag === "Reference" || b._tag === "Reference") {
      if (a._tag !== "Reference" || b._tag !== "Reference") return false
      if (a.$ref.replace(/_\d+$/, "") !== b.$ref.replace(/_\d+$/, "")) return false
      const pair = `${a.$ref}\0${b.$ref}`
      if (a.$ref === b.$ref || seen.has(pair)) return true
      seen.add(pair)
      return this.sameRust(this.references[a.$ref], this.references[b.$ref], seen)
    }
    // `type()` maps all three to `serde_json::Value`.
    const value = (r: R) => ["Unknown", "Any", "Declaration"].includes(r._tag)
    if (value(a) || value(b)) return value(a) && value(b)
    if (a._tag !== b._tag) return false
    switch (a._tag) {
      case "Number":
        return integer(a) === integer(b as SchemaRepresentation.Number)
      case "Literal":
        return a.literal === (b as SchemaRepresentation.Literal).literal
      case "Arrays": {
        const other = b as SchemaRepresentation.Arrays
        return (
          a.elements.length === other.elements.length &&
          a.rest.length === other.rest.length &&
          a.elements.every(
            (element, index) =>
              element.isOptional === other.elements[index].isOptional &&
              this.sameRust(element.type, other.elements[index].type, seen),
          ) &&
          a.rest.every((item, index) => this.sameRust(item, other.rest[index], seen))
        )
      }
      case "Objects": {
        const other = b as Objects
        return (
          a.propertySignatures.length === other.propertySignatures.length &&
          a.indexSignatures.length === other.indexSignatures.length &&
          a.propertySignatures.every((property, index) => {
            const peer = other.propertySignatures[index]
            return (
              property.name === peer.name &&
              property.isOptional === peer.isOptional &&
              this.sameRust(property.type, peer.type, seen)
            )
          }) &&
          a.indexSignatures.every((index, i) => this.sameRust(index.type, other.indexSignatures[i].type, seen))
        )
      }
      case "Union": {
        const other = b as SchemaRepresentation.Union
        return (
          a.types.length === other.types.length &&
          a.types.every((type, index) => this.sameRust(type, other.types[index], seen))
        )
      }
      case "TemplateLiteral": {
        const other = b as SchemaRepresentation.TemplateLiteral
        return (
          a.parts.length === other.parts.length &&
          a.parts.every((part, index) => this.sameRust(part, other.parts[index], seen))
        )
      }
      default:
        return true
    }
  }

  /** A union. `ref` names the reference it defines, if any. */
  union(r: SchemaRepresentation.Union, hint: string, ref: string | undefined): string {
    const members = flatten(r.types).filter(
      (member) => !["Undefined", "Never", "Void"].includes(this.deref(member)._tag),
    )
    const nullable = members.some((member) => this.deref(member)._tag === "Null")
    const rest = members.filter((member) => this.deref(member)._tag !== "Null")
    const wrap = (type: string) => (nullable ? `Option<${type}>` : type)
    if (rest.length === 0) return "()"
    if (rest.length === 1) return wrap(this.type(rest[0], hint))
    const resolved = rest.map((member) => this.deref(member))
    if (resolved.every((member) => member._tag === "Literal")) {
      const values = resolved.map((member) => (member as SchemaRepresentation.Literal).literal)
      if (values.every((value) => typeof value === "string")) {
        return wrap(this.literals(values as Array<string>, ref ?? hint, ref))
      }
      if (values.every((value) => typeof value === "boolean")) return wrap("bool")
      if (values.every((value) => typeof value === "number"))
        return wrap(values.every(Number.isInteger) ? "i64" : "f64")
      return wrap("serde_json::Value")
    }
    // A string that may also be `false` (`"10 minutes" | false`) isn't a Rust String.
    if (
      resolved.every(
        (member) =>
          member._tag === "String" ||
          member._tag === "TemplateLiteral" ||
          (member._tag === "Literal" && typeof member.literal === "string"),
      )
    )
      return wrap("String")
    // A member may itself be a union of objects (`Session.Message.Compaction`, tagged by `status`),
    // as long as all of its objects carry the outer tag.
    const shapes = resolved.map((member) => this.objectsOf(member))
    if (shapes.every((shape) => shape !== undefined)) {
      const tagged = this.discriminator(shapes as Array<Array<Objects>>)
      if (tagged !== undefined) return wrap(this.tagged(rest, tagged, ref ?? hint, ref))
    }
    return wrap(this.untagged(rest, ref ?? hint, ref))
  }

  private literals(values: Array<string>, seed: string, ref: string | undefined) {
    const name = this.name(seed)
    const variants = uniqueVariants(values.map((value) => pascal(value)))
    const doc = ref === undefined ? "" : `/// \`${ref}\`\n`
    const pairs = variants.map((variant, i) => `    ${variant} => ${JSON.stringify(values[i])},`)
    this.items.push(`literal_enum! {\n${doc}${name} {\n${pairs.join("\n")}\n}\n}`)
    return name
  }

  /** The objects a union member stands for: itself, or every object of a nested union. */
  private objectsOf(member: R): Array<Objects> | undefined {
    if (member._tag === "Objects") return [member]
    if (member._tag !== "Union") return undefined
    const parts = flatten(member.types).map((part) => this.deref(part))
    if (!parts.every((part) => part._tag === "Objects")) return undefined
    return parts as Array<Objects>
  }

  /** The discriminator of an object union: a required field whose literal values tell every member apart. */
  private discriminator(members: Array<Array<Objects>>) {
    const one = (member: Objects, key: string) => {
      const property = member.propertySignatures.find((p) => p.name === key)
      if (property === undefined || property.isOptional) return undefined
      return this.tagValues(property.type)
    }
    const tags = (member: Array<Objects>, key: string) => {
      const parts = member.map((objects) => one(objects, key))
      if (parts.some((part) => part === undefined)) return undefined
      if (member.length === 1) return parts[0]
      // A nested union contributes every tag of its objects. With one shared tag (`Session.Message.Compaction`)
      // `tag()` returns it; with several (`Session.Event.Durable` in `SessionLogItem`) the inner enum must be
      // tagged by the same key, and `tag()` delegates to it.
      return {
        exact: [...new Set(parts.flatMap((part) => part!.exact))],
        prefixes: [...new Set(parts.flatMap((part) => part!.prefixes))],
      }
    }
    const keys = members[0][0].propertySignatures.map((p) => String(p.name))
    const ordered = [
      ...keys.filter((key) => key === "type" || key === "_tag"),
      ...keys.filter((key) => key !== "type" && key !== "_tag"),
    ]
    for (const key of ordered) {
      const values = members.map((member) => tags(member, key))
      if (values.some((value) => value === undefined)) continue
      const exact = values.flatMap((value) => value!.exact.map((item) => JSON.stringify(item)))
      if (new Set(exact).size !== exact.length) continue
      const kinds = new Set(values.flatMap((value) => value!.exact.map((item) => typeof item)))
      if (kinds.size > 1 || (kinds.size === 1 && !kinds.has("string") && !kinds.has("boolean"))) continue
      if (kinds.has("boolean") && values.some((value) => value!.prefixes.length > 0)) continue
      return { key, values: values as Array<{ exact: Array<string | boolean>; prefixes: Array<string> }> }
    }
    return undefined
  }

  private tagValues(r: R): { exact: Array<string | boolean>; prefixes: Array<string> } | undefined {
    const resolved = this.deref(r)
    if (resolved._tag === "Literal") {
      if (typeof resolved.literal !== "string" && typeof resolved.literal !== "boolean") return undefined
      return { exact: [resolved.literal], prefixes: [] }
    }
    if (resolved._tag === "TemplateLiteral") {
      const [head, ...tail] = resolved.parts
      if (head?._tag !== "Literal" || typeof head.literal !== "string") return undefined
      if (tail.length !== 1 || this.deref(tail[0])._tag !== "String") return undefined
      return { exact: [], prefixes: [head.literal] }
    }
    if (resolved._tag === "Union") {
      const parts = flatten(resolved.types).map((member) => this.tagValues(member))
      if (parts.some((part) => part === undefined)) return undefined
      return { exact: parts.flatMap((part) => part!.exact), prefixes: parts.flatMap((part) => part!.prefixes) }
    }
    return undefined
  }

  private tagged(
    members: Array<R>,
    tag: { key: string; values: Array<{ exact: Array<string | boolean>; prefixes: Array<string> }> },
    seed: string,
    ref: string | undefined,
  ) {
    const name = this.name(seed)
    const variants = uniqueVariants(
      tag.values.map((value, index) => {
        if (value.exact.length === 1) return pascal(String(value.exact[0]))
        if (value.prefixes.length > 0 && value.exact.length === 0) return pascal(value.prefixes[0])
        const member = members[index]
        return member._tag === "Reference" ? pascal(member.$ref.split(".").at(-1)!) : `Variant${index + 1}`
      }),
    )
    const types = members.map((member, index) => {
      const resolved = this.deref(member)
      if (member._tag === "Reference") return this.type(member, `${name}${variants[index]}`)
      return this.objects(resolved as Objects, this.name(`${name}${variants[index]}`), `${name}${variants[index]}`)
    })
    tag.values.forEach((value, index) => {
      const literal = value.exact[0]
      if (value.exact.length === 1 && value.prefixes.length === 0 && typeof literal === "string")
        this.staticTag(types[index], tag.key, literal)
    })
    this.members.set(name, types)
    const kind = typeof tag.values.find((value) => value.exact.length > 0)?.exact[0]
    const access = kind === "boolean" ? "as_bool" : "as_str"
    const arms = tag.values.flatMap((value, index) => [
      ...(value.exact.length === 0
        ? []
        : [
            `            ${value.exact.map((item) => `Some(${JSON.stringify(item)})`).join(" | ")} => raw.variant().map(Self::${variants[index]}),`,
          ]),
      ...value.prefixes.map(
        (prefix) =>
          `            Some(tag) if tag.starts_with(${JSON.stringify(prefix)}) => raw.variant().map(Self::${variants[index]}),`,
      ),
    ])
    const ordered = [
      ...arms.filter((arm) => !arm.includes("starts_with")),
      ...arms.filter((arm) => arm.includes("starts_with")),
    ]
    const arm = (variant: string, index: number) => {
      if (this.deref(members[index])._tag !== "Union")
        return `            Self::${variant}(value) => value.${snake(tag.key)}.as_str(),`
      const value = tag.values[index]
      if (value.exact.length === 1 && value.prefixes.length === 0) {
        return `            Self::${variant}(_) => ${JSON.stringify(value.exact[0])},`
      }
      if (this.taggedKeys.get(types[index]) !== tag.key) {
        throw new Error(`${name}::${variant} has several \`${tag.key}\` tags, but ${types[index]} is not tagged by it`)
      }
      return `            Self::${variant}(value) => value.tag(),`
    }
    this.taggedKeys.set(name, tag.key)
    const methods = [
      ...(kind === "boolean"
        ? []
        : [
            `    /// The \`${tag.key}\` tag, also of an unknown member.\n    pub fn tag(&self) -> &str {\n        match self {\n${variants.map(arm).join("\n")}\n            Self::Unknown(value) => value.get(${JSON.stringify(tag.key)}).and_then(serde_json::Value::as_str).unwrap_or_default(),\n        }\n    }`,
          ]),
      ...this.shared(name, variants, types, tag.key),
    ]
    const tagMethod = methods.length === 0 ? "" : `\n\nimpl ${name} {\n${methods.join("\n\n")}\n}`
    const doc = ref === undefined ? "" : `/// \`${ref}\`, tagged by \`${tag.key}\`.\n`
    this.items.push(
      `${doc}#[derive(Debug, Clone, PartialEq, Serialize)]\n#[serde(untagged)]\npub enum ${name} {\n${variants.map((variant, index) => `    ${variant}(${types[index]}),`).join("\n")}\n    /// A member this client does not know, kept as it arrived.\n    Unknown(serde_json::Value),\n}\n\nimpl<'de> Deserialize<'de> for ${name} {\n    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {\n        crate::de::union(deserializer, Self::from_raw)\n    }\n}\n\nimpl ${name} {\n    pub fn from_raw(raw: &crate::de::Raw) -> Result<Self, serde_json::Error> {\n        match raw.field(${JSON.stringify(tag.key)}).${access}() {\n${ordered.join("\n")}\n            _ => raw.unknown().map(Self::Unknown),\n        }\n    }\n}${tagMethod}`,
    )
    if (name === "V2Event") this.items.push(eventKind(variants, tag.values))
    return name
  }

  /**
   * Retypes the `key` field of a member struct, or of every struct of a nested union, from `String` to the zero-sized
   * type of its one literal. The union has read the tag already, so the member keeps it without an allocation.
   */
  private staticTag(type: string, key: string, literal: string) {
    const nested = this.members.get(type)
    if (nested !== undefined) return nested.forEach((member) => this.staticTag(member, key, literal))
    const field = this.structs.get(type)?.find((field) => field.key === key)
    if (field === undefined || field.type !== "String") return
    // Two literals with one name would define the type twice, which the Rust build rejects.
    this.tags.add(literal)
    field.type = `tag::${pascal(literal)}`
    this.strings.add(field.type)
    const at = this.structItems.get(type)!
    this.items[at] = this.items[at].replace(`    pub ${field.ident}: String,`, `    pub ${field.ident}: ${field.type},`)
  }

  /** The tag types' module: each serializes as its literal and decodes from any string. */
  tagModule() {
    const lines = [...this.tags]
      .map((literal) => `${pascal(literal)} = ${JSON.stringify(literal)},`)
      .sort()
      .reduce<Array<string>>((lines, pair) => {
        if (lines.length > 0 && lines[lines.length - 1].length + pair.length < 112) lines[lines.length - 1] += ` ${pair}`
        else lines.push(pair)
        return lines
      }, [])
    return `/// Union members' tags. Each serializes as its literal and decodes from any string, since the union has picked the member.\npub mod tag {\n    tags! {\n${lines.map((line) => `        ${line}`).join("\n")}\n    }\n}`
  }

  /**
   * Emits a view of each struct in `names` that decodes what the struct decodes, field for field, but borrows its
   * strings from the JSON (`de::Str`), and of each struct with strings it reaches through a field. For events that
   * are applied and dropped, whose strings nothing keeps.
   */
  views(names: Array<string>) {
    const made = new Map<string, string | undefined>()
    const fieldView = (type: string): string => {
      const option = /^Option<(.*)>$/.exec(type)
      if (option !== null) return `Option<${fieldView(option[1])}>`
      if (type === "String" || (this.strings.has(type) && !type.startsWith("tag::"))) return "crate::de::Str<'a>"
      const struct = this.aliases.get(type) ?? type
      if (!this.structs.has(struct)) return type
      const view = structView(struct)
      return view === undefined ? type : `${view}<'a>`
    }
    const structView = (struct: string): string | undefined => {
      if (made.has(struct)) return made.get(struct)
      made.set(struct, undefined)
      const fields = this.structs.get(struct)!.map((field) => ({ ...field, view: fieldView(field.type) }))
      if (fields.every((field) => !field.view.includes("'a"))) return undefined
      const name = this.name(`${struct}View`)
      made.set(struct, name)
      const lines = fields.map((field) => {
        const attrs = [
          ...(field.view.includes("'a") ? ["borrow"] : []),
          ...field.attrs.filter((attr) => !/^(serialize_with|skip_serializing_if)\b/.test(attr)),
        ]
        return `${attrs.length ? `    #[serde(${attrs.join(", ")})]\n` : ""}    pub ${field.ident}: ${field.view},`
      })
      const borrowed = fields
        .filter((field) => field.view.includes("'a"))
        .map((field) => {
          const inner = /^Option<(.*)>$/.exec(field.view)?.[1]
          const check = (view: string) => `${view.replace("<'a>", "")}::borrowed`
          if (inner !== undefined) return `self.${field.ident}.as_ref().is_none_or(${check(inner)})`
          return `${check(field.view)}(&self.${field.ident})`
        })
      this.items.push(
        `/// [\`${struct}\`], with its strings borrowed from the JSON.\n#[derive(Debug, Deserialize)]\npub struct ${name}<'a> {\n${lines.join("\n")}\n}\n\nimpl ${name}<'_> {\n    /// Whether every string borrows from the JSON, none having had an escape to decode.\n    pub fn borrowed(&self) -> bool {\n        ${borrowed.join("\n            && ")}\n    }\n}`,
      )
      return name
    }
    for (const name of names) if (structView(name) === undefined) throw new Error(`${name} has no strings to borrow`)
  }

  /**
   * A method for every field that at least two members share with one Rust type, and for every field one level
   * down that all members with its parent share (`time_created` for `time.created`). It returns the value itself when
   * every member has it and an unknown member can supply it from JSON (a string or a scalar), else an `Option`
   * that is `None` for the members without it.
   */
  private shared(name: string, variants: Array<string>, types: Array<string>, tagKey: string) {
    const resolve = (type: string): string => {
      const target = this.aliases.get(type)
      return target === undefined ? type : resolve(target)
    }
    const bare = (ident: string) => ident.replace(/^r#/, "")
    type Entry = { name: string; keys: Array<string>; field: string; parent?: string } & (
      | { access: string }
      | Pick<Accessor, "ret">
    )
    const entries = types.map((type): Array<Entry> => {
      const inner = this.accessors.get(resolve(type))
      if (inner !== undefined) return [...inner].map(([method, accessor]) => ({ name: method, ...accessor }))
      return (this.structs.get(resolve(type)) ?? []).flatMap(
        (field): Array<Entry> => [
          { name: field.ident, keys: [field.key], field: field.type, access: field.ident },
          ...(this.structs.get(resolve(field.type)) ?? []).map((leaf) => ({
            name: `${bare(field.ident)}_${bare(leaf.ident)}`,
            keys: [field.key, leaf.key],
            field: leaf.type,
            parent: field.ident,
            access: `${field.ident}.${leaf.ident}`,
          })),
        ],
      )
    })
    const names = [...new Set(entries.flat().map((entry) => entry.name))].filter(
      (method) => method !== "tag" && method !== snake(tagKey),
    )
    const candidates = names.flatMap((method) => {
      const slots = entries.map((member) => member.find((entry) => entry.name === method))
      const present = slots.filter((slot) => slot !== undefined)
      const first = present[0]
      if (present.length < 2) return []
      if (present.some((slot) => slot.field !== first.field || slot.keys.join("/") !== first.keys.join("/"))) return []
      // A nested field must be in every member that has its parent: `durable.seq`, not `data.inboxID`.
      const parent = present.find((slot) => slot.parent !== undefined)?.parent
      const parents = entries.filter((member) =>
        member.some((entry) => entry.name === parent || entry.parent === parent),
      )
      if (parent !== undefined && parents.length !== present.length) return []
      return [{ method, slots, first, parent }]
    })
    const table = new Map<string, Accessor>()
    const methods = candidates.flatMap((item) => {
      const optional = /^Option<(.*)>$/.exec(item.first.field)
      if (optional !== null && optional[1].startsWith("Option<")) return []
      const base = optional === null ? item.first.field : optional[1]
      const scalar = this.scalars.get(base)
      const element = /^Vec<(.*)>$/.exec(base)?.[1]
      const kind =
        base === "String" || this.strings.has(base)
          ? "str"
          : scalar !== undefined
            ? "scalar"
            : element !== undefined
              ? "slice"
              : "ref"
      const every = item.slots.every((slot) => slot !== undefined && !("ret" in slot && slot.ret.startsWith("Option<")))
      const plain = every && optional === null && (kind === "str" || kind === "scalar")
      const value = { str: "&str", scalar: base, slice: `&[${element}]`, ref: `&${base}` }[kind]
      const ret = plain ? value : `Option<${value}>`
      const read = (slot: Entry) => {
        if ("ret" in slot) return slot.ret === ret ? `value.${item.method}()` : `Some(value.${item.method}())`
        const field = `value.${slot.access}`
        if (plain) return kind === "str" ? `${field}.as_str()` : field
        if (optional === null)
          return `Some(${{ str: `${field}.as_str()`, scalar: field, slice: `${field}.as_slice()`, ref: `&${field}` }[kind]})`
        if (kind === "str") return base === "String" ? `${field}.as_deref()` : `${field}.as_ref().map(${base}::as_str)`
        return { scalar: field, slice: `${field}.as_deref()`, ref: `${field}.as_ref()` }[kind]
      }
      const arms = item.slots.flatMap((slot, index) =>
        slot === undefined ? [] : [`            Self::${variants[index]}(value) => ${read(slot)},`],
      )
      const absent = [
        ...item.slots.flatMap((slot, index) => (slot === undefined ? [`Self::${variants[index]}(_)`] : [])),
        "Self::Unknown(_)",
      ]
      const json =
        item.first.keys.length === 1
          ? `.get(${JSON.stringify(item.first.keys[0])})`
          : `.pointer(${JSON.stringify(`/${item.first.keys.join("/")}`)})`
      const unknown = plain
        ? `            Self::Unknown(value) => value${json}.and_then(serde_json::Value::as_${kind === "str" ? "str" : scalar}).unwrap_or_default(),`
        : `            ${absent.join(" | ")} => None,`
      table.set(item.method, { keys: item.first.keys, field: item.first.field, ret, parent: item.parent })
      const doc = plain ? "also of an unknown member" : "of the members that have it"
      return [
        `    /// The \`${item.first.keys.join(".")}\` field, ${doc}.\n    pub fn ${item.method}(&self) -> ${ret} {\n        match self {\n${arms.join("\n")}\n${unknown}\n        }\n    }`,
      ]
    })
    this.accessors.set(name, table)
    return methods
  }

  private untagged(members: Array<R>, seed: string, ref: string | undefined) {
    const name = this.name(seed)
    const seen = new Map<string, string>()
    const guards = new Map<string, Array<[string, string | boolean]>>()
    for (const member of members) {
      const resolved = this.deref(member)
      const variant =
        member._tag === "Reference" && resolved._tag !== "String"
          ? pascal(member.$ref.split(".").at(-1)!)
          : resolved._tag === "Literal"
            ? typeof resolved.literal === "string"
              ? "String"
              : typeof resolved.literal === "boolean"
                ? "Bool"
                : "Number"
            : ((
                {
                  String: "String",
                  TemplateLiteral: "String",
                  Boolean: "Bool",
                  Number: "Number",
                  Arrays: "Array",
                  Objects: "Object",
                } as Record<string, string>
              )[resolved._tag] ?? "Value")
      const type =
        resolved._tag === "Literal"
          ? typeof resolved.literal === "string"
            ? "String"
            : typeof resolved.literal === "boolean"
              ? "bool"
              : "f64"
          : this.type(member, `${name}${variant}`)
      if ([...seen.values()].includes(type)) continue
      let unique = variant
      for (let index = 2; seen.has(unique); index++) unique = `${variant}${index}`
      seen.set(unique, type)
      guards.set(unique, resolved._tag === "Objects" ? this.literalFields(resolved) : [])
    }
    // Members are tried in schema order, as serde's untagged enums and Effect's unions do. A member whose
    // required literal field (`disabled: true`) holds another value is skipped, since the Rust field is a
    // plain `bool` or `String`; otherwise `{ command, disabled: false }` would decode as `{ disabled }`.
    const attempts = [...seen.keys()].map((variant) => {
      const checks = guards
        .get(variant)!
        .map(
          ([key, literal]) =>
            `raw.field(${JSON.stringify(key)}).${typeof literal === "boolean" ? "as_bool" : "as_str"}() == Some(${JSON.stringify(literal)})`,
        )
      const attempt = `if let Ok(member) = raw.decode() {\n            return Ok(Self::${variant}(member));\n        }`
      return checks.length === 0
        ? `        ${attempt}`
        : `        if ${checks.join(" && ")} {\n            ${attempt.replaceAll("\n", "\n    ")}\n        }`
    })
    const doc = ref === undefined ? "" : `/// \`${ref}\`\n`
    this.items.push(
      `${doc}#[derive(Debug, Clone, PartialEq, Serialize)]\n#[serde(untagged)]\npub enum ${name} {\n${[...seen].map(([variant, type]) => `    ${variant}(${this.floats.has(type) ? '#[serde(serialize_with = "crate::ser::number")] ' : ""}${type}),`).join("\n")}\n    /// A shape this client does not know, kept as it arrived.\n    Unknown(serde_json::Value),\n}\n\nimpl<'de> Deserialize<'de> for ${name} {\n    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {\n        crate::de::union(deserializer, Self::from_raw)\n    }\n}\n\nimpl ${name} {\n    fn from_raw(raw: &crate::de::Raw) -> Result<Self, serde_json::Error> {\n${attempts.join("\n")}\n        raw.unknown().map(Self::Unknown)\n    }\n}`,
    )
    return name
  }

  /** The required fields of an object whose schema is one string or boolean literal. */
  private literalFields(r: Objects): Array<[string, string | boolean]> {
    return r.propertySignatures.flatMap((property): Array<[string, string | boolean]> => {
      if (property.isOptional) return []
      const type = this.deref(property.type)
      if (type._tag !== "Literal" || (typeof type.literal !== "string" && typeof type.literal !== "boolean")) return []
      return [[String(property.name), type.literal]]
    })
  }
}

/**
 * A union as Rust decodes it. `null` and `undefined` members are alike (`Option` accepts both), and the
 * JSON transport's non-finite number literals beside a number are dropped, so `Number` on the SSE side
 * equals `Number | "Infinity" | "-Infinity" | "NaN"` on the REST side.
 */
function wire(r: R): R {
  if (r._tag !== "Union") return r
  const members = flatten(r.types)
  const number = members.some((member) => member._tag === "Number")
  const kept = members.flatMap((member): Array<R> => {
    if (member._tag === "Null") return [{ ...member, _tag: "Undefined" } as R]
    if (number && member._tag === "Literal" && ["Infinity", "-Infinity", "NaN"].includes(String(member.literal)))
      return []
    return [member]
  })
  return kept.length === 1 ? kept[0] : { ...r, types: kept }
}

function flatten(types: ReadonlyArray<R>): Array<R> {
  return types.flatMap((type) => (type._tag === "Union" ? flatten(type.types) : [type]))
}

function integer(r: SchemaRepresentation.Number) {
  const visit = (checks: ReadonlyArray<SchemaRepresentation.Check>): boolean =>
    checks.some((check) =>
      check._tag === "Filter" ? check.representation?.id === "effect/schema/isInt" : visit(check.checks),
    )
  return visit(r.checks)
}

function literalType(literal: unknown) {
  if (typeof literal === "string") return "String"
  if (typeof literal === "boolean") return "bool"
  if (typeof literal === "number") return Number.isInteger(literal) ? "i64" : "f64"
  return "serde_json::Value"
}

/** `EventKind`: which member of `V2Event` an event is, as a `u8`, so that listeners are counted in an array. */
function eventKind(variants: Array<string>, values: Array<{ exact: Array<string | boolean>; prefixes: Array<string> }>) {
  const arms = values.flatMap((value, index) => [
    ...(value.exact.length === 0 ? [] : [`${value.exact.map((item) => JSON.stringify(item)).join(" | ")}`]),
    ...value.prefixes.map((prefix) => `tag if tag.starts_with(${JSON.stringify(prefix)})`),
  ].map((pattern) => `            ${pattern} => Self::${variants[index]},`))
  const named = variants.filter((_, index) => values[index].prefixes.length > 0 || values[index].exact.length > 1)
  return `/// Which member of [\`V2Event\`] an event is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum EventKind {
${variants.map((variant) => `    ${variant},`).join("\n")}
    Unknown,
}

impl EventKind {
    /// How many kinds there are, \`Unknown\` included.
    pub const COUNT: usize = ${variants.length + 1};

    /// The kind an event whose \`type\` is \`tag\` decodes to.
    pub fn from_tag(tag: &str) -> Self {
        match tag {
${[...arms.filter((arm) => !arm.includes("starts_with")), ...arms.filter((arm) => arm.includes("starts_with"))].join("\n")}
            _ => Self::Unknown,
        }
    }

    /// Whether the events of this kind differ in their \`type\`, so that a listener names the ones it wants.
    pub fn named(self) -> bool {
        matches!(self, ${[...named, "Unknown"].map((variant) => `Self::${variant}`).join(" | ")})
    }
}

impl V2Event {
    /// Which member this is.
    pub fn kind(&self) -> EventKind {
        match self {
${variants.map((variant) => `            Self::${variant}(_) => EventKind::${variant},`).join("\n")}
            Self::Unknown(_) => EventKind::Unknown,
        }
    }
}`
}

function newtype(name: string, ref: string) {
  return `string_type!(${name}, ${JSON.stringify("`" + ref + "`")});`
}

function uniqueVariants(names: Array<string>) {
  const seen = new Set<string>(["Unknown"])
  return names.map((name) => {
    let unique = name
    for (let index = 2; seen.has(unique); index++) unique = `${name}${index}`
    seen.add(unique)
    return unique
  })
}

function docOf(annotations: { readonly [key: string]: unknown } | undefined) {
  const description = annotations?.description
  if (typeof description !== "string" || description === "") return ""
  return description
    .split("\n")
    .map((line) => `    /// ${line}`.trimEnd() + "\n")
    .join("")
}
