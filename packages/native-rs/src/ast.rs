use std::cell::RefCell;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ignore::{WalkBuilder, WalkState};
use serde::{Deserialize, Serialize};
use tree_sitter::{Language, Node, Parser, Query, QueryCursor, StreamingIterator};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AstLang {
    TypeScript,
    Tsx,
    JavaScript,
    Rust,
    Python,
    Go,
    Bash,
    Json,
}

impl AstLang {
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "ts" | "typescript" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "js" | "jsx" | "javascript" | "mjs" | "cjs" => Some(Self::JavaScript),
            "rs" | "rust" => Some(Self::Rust),
            "py" | "python" => Some(Self::Python),
            "go" => Some(Self::Go),
            "sh" | "bash" | "zsh" => Some(Self::Bash),
            "json" => Some(Self::Json),
            _ => None,
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        Self::from_name(ext)
    }

    pub fn language(self) -> Language {
        match self {
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
            Self::Bash => tree_sitter_bash::LANGUAGE.into(),
            Self::Json => tree_sitter_json::LANGUAGE.into(),
        }
    }
}

thread_local! {
    static TL_PARSER: RefCell<Parser> = RefCell::new(Parser::new());
    static TL_SRC: RefCell<String> = RefCell::new(String::with_capacity(8192));
}

#[derive(Serialize)]
pub struct AstSymbol {
    pub kind: &'static str,
    pub name: String,
    pub start_line: usize,
    pub end_line: usize,
    pub start_col: usize,
    pub end_col: usize,
}

#[derive(Serialize)]
pub struct AstParseResult {
    pub language: AstLang,
    pub node_count: usize,
    pub error_count: usize,
    pub symbols: Vec<AstSymbol>,
    pub imports: Vec<String>,
}

#[derive(Serialize)]
pub struct AstFileSummary {
    pub path: String,
    pub language: AstLang,
    pub bytes: usize,
    pub lines: usize,
    pub node_count: usize,
    pub error_count: usize,
    pub symbols: Vec<AstSymbol>,
}

#[derive(Serialize)]
pub struct AstCodebaseScan {
    pub files_parsed: usize,
    pub total_bytes: usize,
    pub total_lines: usize,
    pub total_nodes: usize,
    pub total_symbols: usize,
    pub files: Vec<AstFileSummary>,
}

#[derive(Serialize)]
pub struct AstQueryMatch {
    pub path: String,
    pub capture: String,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

pub fn parse_source(lang: AstLang, source: &str) -> Result<AstParseResult, String> {
    let ts_lang = lang.language();
    TL_PARSER.with(|cell| {
        let mut parser = cell.borrow_mut();
        parser
            .set_language(&ts_lang)
            .map_err(|e| format!("failed to set language: {e}"))?;
        let tree = parser
            .parse(source, None)
            .ok_or_else(|| "tree-sitter parse returned None".to_owned())?;
        let root = tree.root_node();
        let (node_count, error_count, symbols, imports) = collect_ast_info(lang, root, source.as_bytes());
        Ok(AstParseResult {
            language: lang,
            node_count,
            error_count,
            symbols,
            imports,
        })
    })
}

pub fn query_source(lang: AstLang, source: &str, query_src: &str, path: &str, limit: usize) -> Result<Vec<AstQueryMatch>, String> {
    let ts_lang = lang.language();
    let query = Query::new(&ts_lang, query_src).map_err(|e| format!("invalid query: {e}"))?;
    let tree = TL_PARSER.with(|cell| {
        let mut parser = cell.borrow_mut();
        parser
            .set_language(&ts_lang)
            .map_err(|e| format!("failed to set language: {e}"))?;
        parser
            .parse(source, None)
            .ok_or_else(|| "tree-sitter parse returned None".to_owned())
    })?;

    let bytes = source.as_bytes();
    let names = query.capture_names();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&query, tree.root_node(), bytes);
    let mut out = Vec::new();

    while let Some(mat) = matches.next() {
        for cap in mat.captures {
            if out.len() >= limit {
                return Ok(out);
            }
            let node = cap.node;
            let text = node.utf8_text(bytes).unwrap_or("").to_owned();
            let start = node.start_position();
            let end = node.end_position();
            out.push(AstQueryMatch {
                path: path.to_owned(),
                capture: names[cap.index as usize].to_owned(),
                start_line: start.row + 1,
                end_line: end.row + 1,
                text,
            });
        }
    }
    Ok(out)
}

/// Walks a directory in parallel and builds an AST symbol index across all supported source files.
pub fn scan_codebase_ast(cwd: &str, max_files: usize, include_symbols: bool) -> Result<AstCodebaseScan, String> {
    let root = Path::new(cwd);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4);

    let files_out = Arc::new(Mutex::new(Vec::<AstFileSummary>::with_capacity(256)));
    let total_files = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    struct Flush(Vec<AstFileSummary>, Arc<Mutex<Vec<AstFileSummary>>>);
    impl Drop for Flush {
        fn drop(&mut self) {
            if !self.0.is_empty() {
                if let Ok(mut guard) = self.1.lock() {
                    guard.append(&mut self.0);
                }
            }
        }
    }

    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .threads(threads)
        .filter_entry(|e| e.file_name() != ".git" && e.file_name() != "node_modules" && e.file_name() != "target");

    builder.build_parallel().run(|| {
        let sink = Arc::clone(&files_out);
        let counter = Arc::clone(&total_files);
        let mut buf = Flush(Vec::with_capacity(32), sink);
        Box::new(move |entry_res| {
            if counter.load(std::sync::atomic::Ordering::Relaxed) >= max_files {
                return WalkState::Quit;
            }
            let Ok(entry) = entry_res else {
                return WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                return WalkState::Continue;
            }
            let Some(lang) = AstLang::from_path(entry.path()) else {
                return WalkState::Continue;
            };
            // Skip oversized generated files (> 1 MB) when indexing codebase AST.
            let Ok(meta) = entry.metadata() else {
                return WalkState::Continue;
            };
            if meta.len() > 1_048_576 {
                return WalkState::Continue;
            }
            let Ok(mut file) = std::fs::File::open(entry.path()) else {
                return WalkState::Continue;
            };
            let parse_res = TL_SRC.with(|cell| {
                use std::io::Read;
                let mut src = cell.borrow_mut();
                src.clear();
                let needed = meta.len() as usize;
                if src.capacity() < needed {
                    src.reserve(needed);
                }
                if file.read_to_string(&mut src).is_err() {
                    return None;
                }
                let lines = memchr::memchr_iter(b'\n', src.as_bytes()).count() + usize::from(!src.is_empty());
                let bytes = src.len();
                let parsed = parse_source(lang, &src).ok()?;
                if src.capacity() > 262_144 {
                    src.clear();
                    src.shrink_to(16_384);
                }
                Some((bytes, lines, parsed))
            });
            let Some((bytes, lines, parsed)) = parse_res else {
                return WalkState::Continue;
            };
            let prev = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if prev >= max_files {
                return WalkState::Quit;
            }
            let rel = entry
                .path()
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| entry.path().to_string_lossy().into_owned());
            buf.0.push(AstFileSummary {
                path: rel,
                language: lang,
                bytes,
                lines,
                node_count: parsed.node_count,
                error_count: parsed.error_count,
                symbols: if include_symbols { parsed.symbols } else { Vec::new() },
            });
            if buf.0.len() >= 32 {
                if let Ok(mut guard) = buf.1.lock() {
                    guard.append(&mut buf.0);
                }
            }
            WalkState::Continue
        })
    });

    let mut files = Arc::try_unwrap(files_out)
        .map(|m| m.into_inner().unwrap_or_default())
        .unwrap_or_else(|a| a.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default());
    files.truncate(max_files);
    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));

    let mut total_bytes = 0usize;
    let mut total_lines = 0usize;
    let mut total_nodes = 0usize;
    let mut total_symbols = 0usize;
    for f in &files {
        total_bytes += f.bytes;
        total_lines += f.lines;
        total_nodes += f.node_count;
        total_symbols += f.symbols.len();
    }

    crate::ffi::memory_trim();

    Ok(AstCodebaseScan {
        files_parsed: files.len(),
        total_bytes,
        total_lines,
        total_nodes,
        total_symbols,
        files,
    })
}

fn collect_ast_info(lang: AstLang, root: Node<'_>, src: &[u8]) -> (usize, usize, Vec<AstSymbol>, Vec<String>) {
    let mut node_count = 0usize;
    let mut error_count = 0usize;
    let mut symbols = Vec::new();
    let mut imports = Vec::new();

    let mut cursor = root.walk();
    let mut reached_root = false;
    while !reached_root {
        let node = cursor.node();
        node_count += 1;
        if node.is_error() || node.is_missing() {
            error_count += 1;
        }
        let kind = node.kind();

        if let Some((sym_kind, name)) = extract_symbol(lang, node, kind, src) {
            let start = node.start_position();
            let end = node.end_position();
            symbols.push(AstSymbol {
                kind: sym_kind,
                name,
                start_line: start.row + 1,
                end_line: end.row + 1,
                start_col: start.column,
                end_col: end.column,
            });
        } else if is_import_node(lang, kind) {
            if let Ok(text) = node.utf8_text(src) {
                let line = text.lines().next().unwrap_or(text).trim();
                if !line.is_empty() {
                    imports.push(line.to_owned());
                }
            }
        }

        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                reached_root = true;
                break;
            }
        }
    }

    (node_count, error_count, symbols, imports)
}

fn is_import_node(lang: AstLang, kind: &str) -> bool {
    match lang {
        AstLang::TypeScript | AstLang::Tsx | AstLang::JavaScript => kind == "import_statement",
        AstLang::Rust => kind == "use_declaration",
        AstLang::Python => matches!(kind, "import_statement" | "import_from_statement"),
        AstLang::Go => kind == "import_spec",
        _ => false,
    }
}

fn extract_symbol(lang: AstLang, node: Node<'_>, kind: &str, src: &[u8]) -> Option<(&'static str, String)> {
    let sym_kind = match lang {
        AstLang::TypeScript | AstLang::Tsx | AstLang::JavaScript => match kind {
            "function_declaration" | "generator_function_declaration" => "function",
            "method_definition" => "method",
            "class_declaration" => "class",
            "interface_declaration" => "interface",
            "type_alias_declaration" => "type",
            "enum_declaration" => "enum",
            _ => return None,
        },
        AstLang::Rust => match kind {
            "function_item" => "function",
            "struct_item" => "struct",
            "enum_item" => "enum",
            "trait_item" => "trait",
            "impl_item" => "impl",
            "type_item" => "type",
            "mod_item" => "module",
            _ => return None,
        },
        AstLang::Python => match kind {
            "function_definition" => "function",
            "class_definition" => "class",
            _ => return None,
        },
        AstLang::Go => match kind {
            "function_declaration" => "function",
            "method_declaration" => "method",
            "type_spec" => "type",
            _ => return None,
        },
        AstLang::Bash => match kind {
            "function_definition" => "function",
            _ => return None,
        },
        AstLang::Json => return None,
    };

    let name_node = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("type"))?;
    let name = name_node.utf8_text(src).ok()?.trim().to_owned();
    if name.is_empty() {
        return None;
    }
    Some((sym_kind, name))
}
