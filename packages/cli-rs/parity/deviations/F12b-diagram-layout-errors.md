# F12a, F12b: a diagram the layout cannot place shows as code

**TypeScript.** Since #71250 the layout dead ends throw `DiagramLayoutError` (canvas size included), which keeps
the fence as code: a flowchart subgraph with no collision-free responsive position (`flowchart/layout.ts`), a state
note with no exterior corridor, a transition label with no clear position, or state composites that do not separate
(`state/layout.ts`, `state/routing.ts`, `state/drawing.ts`). Two plain errors remain, which
`createMermaidCodeBlockRenderer` and `relayoutDiagram` rethrow, so they leave the Markdown renderer: a state
transition label of only line breaks (`A --> B: <br/>`) claims a zero-width rectangle and `spatialRectSpans` throws
`RangeError: Spatial bounds must have positive dimensions` (`core/spatial.ts`), and two claims with one ID throw
`Conflicting spatial claim id`.

**Rust.** The dead ends return an error, and the fence renders as its code block, as in TS. A label of only line
breaks takes no cells and the diagram draws (`limits::a_state_layout_that_fails_to_fold_keeps_the_horizontal_drawing`);
a second claim with one ID replaces the first (`core/spatial.rs` `overlay`).

**Reason.** Showing the source, or the diagram, is the renderer's own answer to every other failure; an exception out
of a transcript renderer has no useful TS behavior to copy.
