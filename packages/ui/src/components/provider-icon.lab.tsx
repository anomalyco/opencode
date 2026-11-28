import { For } from "solid-js"
import { iconNames } from "./provider-icons/types"
import { ProviderIcon } from "./provider-icon"

const customIcon = `data:image/svg+xml,${encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="7" fill="#3b82f6"/><text x="8" y="11.5" text-anchor="middle" font-size="9" font-family="sans-serif" font-weight="700" fill="white">A</text></svg>')}`

const docs = `### Overview
Provider icon sprite renderer for model/provider badges.

Use in model pickers or provider lists.

### API
- Required: \`id\` (provider icon name).
- Optional: \`src\` (HTTPS URL or image data URI supplied by a provider).
- Accepts standard SVG props.

### Variants and states
- Single visual style; size via CSS.

### Behavior
- Renders \`src\` when it is a safe image source, otherwise the provider SVG sprite sheet.

### Accessibility
- Provide accessible text nearby when the icon conveys meaning.

### Theming/tokens
- Uses \`data-component="provider-icon"\`.

`

export default {
  title: "UI/ProviderIcon",
  id: "components-provider-icon",
  component: ProviderIcon,
  args: { id: "openai", src: undefined },
  tags: ["autodocs"],
  parameters: {
    docs: {
      description: {
        component: docs,
      },
    },
  },
  argTypes: {
    id: {
      control: "select",
      options: [...iconNames, "unknown-provider"],
    },
    src: {
      control: "text",
    },
  },
}

export const Basic = {}

export const AllIcons = {
  render: (args: { id: string }) => (
    <div
      style={{
        display: "grid",
        gap: "12px",
        "grid-template-columns": "repeat(auto-fill, minmax(80px, 1fr))",
      }}
    >
      <For each={[...iconNames, "unknown-provider"]}>
        {(id) => (
          <div
            classList={{ "font-bold": args.id === id }}
            style={{ display: "grid", gap: "6px", "justify-items": "center" }}
          >
            <ProviderIcon id={id} width="28" height="28" aria-label={id} />
            <div style={{ "font-size": "10px", color: "var(--text-weak)", "text-align": "center" }}>{id}</div>
          </div>
        )}
      </For>
    </div>
  ),
}

export const Fallback = { args: { id: "unknown-provider" } }

export const CustomSource = {
  args: {
    id: "unknown-provider",
    src: customIcon,
  },
}
