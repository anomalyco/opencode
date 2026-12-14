# Notebook

Cell-level editing for Jupyter notebooks.

Reading a `.ipynb` returns its raw JSON, and the `edit` and `write` tools then operate on the whole document. Changing one line of one cell means re-emitting every base64 image in every cell's `outputs`, and one mistyped character corrupts the file. This plugin adds a `notebook_edit` tool that edits cells by index and leaves every other byte of the document alone.

## Install

Install directly from Git:

```sh
opencode plugin add 'git+https://github.com/anomalyco/opencode.git#path:packages/plugins/notebook'
```

For local development, add the directory to `plugins` in the project's `opencode.jsonc`:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "plugins": ["./packages/plugins/notebook"]
}
```

The plugin is not activated merely by being present in the repository. Installing it adds it to the user's configuration.

## The tool

`notebook_edit` takes a notebook path and one of four modes:

- **List** — omit every argument but `path`. The cells come back as `index: type — first line`, so the model can pick one without reading the whole file.
- **Replace** — `cellIndex` and `source`. The cell's `outputs` and `execution_count` are dropped, since they no longer describe its source.
- **Insert** — `mode: "insert"` with `cellIndex` (after that cell) or without it (at the end), plus `source` and optionally `cellType`.
- **Delete** — `mode: "delete"` with `cellIndex`.

Every other cell, its `outputs` and `execution_count`, and the notebook's `metadata` / `nbformat` are left byte for byte.

A path outside the workspace is refused, and the call takes the same `edit` permission the `edit` and `write` tools take.

## Why a plugin

Only projects that work with notebooks pay for it, and the JSON handling never enters the core tool surface.
