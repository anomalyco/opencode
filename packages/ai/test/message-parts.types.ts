import { ReasoningPart, SystemPart, TextPart } from "../src/schema/index.js"

TextPart.make("hi", { native: {} })
TextPart.make({ text: "hi", cache: { type: "ephemeral" } })
SystemPart.make({ text: "rules", metadata: {} })
ReasoningPart.make({ text: "think", encrypted: "abc" })

// @ts-expect-error a part needs its text
TextPart.make({ cache: { type: "ephemeral" } })
// @ts-expect-error not a part
TextPart.make(42)
// @ts-expect-error system parts take no provider options
SystemPart.make({ text: "rules", native: {} })
// @ts-expect-error the type is fixed by the constructor
ReasoningPart.make({ type: "text", text: "think" })
