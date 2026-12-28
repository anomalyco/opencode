# Proposal: component overrides for `ui.markdown`

Desktop plugins can [render Markdown](../packages/desktop/crates/opencode-plugin-spec/docs/api.md#uimarkdownprops) and intercept links. A plugin that wants a native checkbox beside each task currently has to identify the tasks itself. Splitting the source on lines that start with `- [ ]` also matches examples inside code fences and loses the context of nested lists.

## Let plugins replace one kind of block

Add an optional `components` map to `ui.markdown` for static documents. Start with `task`. A plugin could use the following callback to show a read-only checklist:

```ts
ui.markdown({
  source: "- [x] Read **the plan**\n- [ ] Review the changes",
  components: {
    task: ({ checked, content }) =>
      ui.row({ align: "start", gap: 8, role: "listitem", label: checked ? "Completed" : "Incomplete" }, [
        ui.checkbox({ text: "", checked, presentation: true }),
        ui.col({ grow: 1, minW: 0 }, [content]),
      ]),
  },
})
```

Desktop would parse the document once and call `task` for each task list item, including nested tasks. `checked` is a boolean. `content` is a `UiNode` containing the rendered item body, including nested lists, without the list marker or checkbox. The callback returns a `UiNode` for the whole item. The surrounding list owns indentation.

Build children before calling the parent component so a nested task keeps its own checked state. Keep inline formatting, link handling and selection on the native content. A task marker inside a code fence stays literal. Omitted components use the native renderer. For `streaming: true`, ignore `components` and keep the existing streaming behavior.

## Design questions

Can the host expose the item body as an opaque node during a plugin render and preserve selection across adjacent items? A plugin that reparses each body would lose document-level link references.

Would a marker-only callback cover enough use cases? It would leave layout and selection entirely with Desktop, but a plugin could no longer wrap the task body or change its spacing.
