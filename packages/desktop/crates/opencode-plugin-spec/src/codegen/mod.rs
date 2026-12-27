//! Turns contract.json into every artifact a plugin author, an editor or the host reads.

mod check;
mod docs;
mod icons;
pub mod model;
mod rust;
mod schema;
mod sig;
mod ts;

pub const GENERATED: &str = "Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.";

/// Every generated file: its path from the repository root, and its content.
pub fn render(c: &model::Contract) -> Result<Vec<(String, String)>, Vec<String>> {
    check::validate(c)?;
    let one = |r: Result<String, String>| r.map_err(|e| vec![e]);
    let mut files = vec![
        ("plugins/opencode.d.ts".to_owned(), one(ts::definitions(c))?),
        ("plugins/types/ui.d.ts".to_owned(), ts::ui_stub(c)),
        ("plugins/types/plugin.d.ts".to_owned(), ts::plugin_stub()),
        ("plugins/tsconfig.json".to_owned(), ts::tsconfig()),
        ("plugins/plugin.schema.json".to_owned(), one(schema::manifest(c))?),
        ("crates/opencode-plugin-spec/docs/api.md".to_owned(), docs::api(c)),
    ];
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
