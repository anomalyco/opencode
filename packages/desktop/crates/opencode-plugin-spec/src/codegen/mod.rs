//! Turns contract.json into every artifact a plugin author, an editor or the host reads.

mod check;
mod docs;
pub mod model;
mod rust;
mod schema;
mod sig;
mod ts;

pub const GENERATED: &str = "Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.";

/// Every generated file: its path from the desktop root, and its content.
///
/// When `include_plugin_pkg` is true (monorepo checkout with `../plugin/package.json`),
/// also emits the Psychoscript authoring artifacts packed in `@opencode/plugin/gui-experimental/*`.
pub fn render(c: &model::Contract, include_plugin_pkg: bool) -> Result<Vec<(String, String)>, Vec<String>> {
    check::validate(c)?;
    let one = |r: Result<String, String>| r.map_err(|e| vec![e]);
    let definitions = one(ts::definitions(c))?;
    let ui_stub = ts::ui_stub(c);
    let plugin_stub = ts::plugin_stub();
    let manifest_schema = one(schema::manifest(c))?;
    let mut files = vec![
        ("plugins/opencode.d.ts".to_owned(), definitions.clone()),
        ("plugins/types/ui.d.ts".to_owned(), ui_stub.clone()),
        ("plugins/types/plugin.d.ts".to_owned(), plugin_stub.clone()),
        ("plugins/tsconfig.json".to_owned(), ts::tsconfig()),
        ("plugins/plugin.schema.json".to_owned(), manifest_schema.clone()),
        ("crates/opencode-plugin-spec/docs/api.md".to_owned(), docs::api(c)),
    ];
    if include_plugin_pkg {
        files.extend([
            ("../plugin/gui-experimental/opencode.d.ts".to_owned(), definitions),
            ("../plugin/gui-experimental/types/ui.d.ts".to_owned(), ui_stub),
            ("../plugin/gui-experimental/types/plugin.d.ts".to_owned(), plugin_stub),
            ("../plugin/gui-experimental/tsconfig.json".to_owned(), ts::package_tsconfig()),
            ("../plugin/gui-experimental/plugin.schema.json".to_owned(), manifest_schema),
        ]);
    }
    for (name, content) in rust::files(c).map_err(|e| vec![e])? {
        files.push((format!("crates/opencode-plugin-spec/src/generated/{name}"), content));
    }
    for (name, content) in rust::runtime_files(c).map_err(|e| vec![e])? {
        files.push((format!("crates/opencode-plugin-runtime/src/generated/{name}"), content));
    }
    Ok(files)
}

/// A text buffer with `\n` line endings.
#[derive(Default)]
pub struct Out(String);

impl Out {
    pub fn line(&mut self, s: &str) {
        self.0.push_str(s);
        self.0.push('\n');
    }

    pub fn blank(&mut self) {
        self.0.push('\n');
    }

    /// A banner comment between groups of TypeScript declarations.
    pub fn section(&mut self, title: &str) {
        self.line(&format!("// {title} {}", "-".repeat(96 - title.len().min(90))));
        self.blank();
    }

    pub fn finish(self) -> String {
        let mut s = self.0;
        while s.ends_with("\n\n") {
            s.pop();
        }
        s
    }
}
