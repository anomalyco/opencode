use super::{AcpMeta, ExecuteFilesMeta, MetaDetail, MetaFields, ToolDiagnosticSummary, ToolFileSummary, ToolSummary};
use crate::model::tool::ColdStr;
use crate::model::tool::codemode::{CollapsedCallSummary, ExecuteSummary, is_shared_raw_json};
use crate::model::tool::input::opt_str_bytes as os;

impl ToolSummary {
    /// Heap bytes of cold sub-structs boxed by this summary (plus any nested `InputScanResult`
    /// overflow boxes inside `ExecuteSummary::collapsed`).
    pub(crate) fn boxed_bytes(&self) -> usize {
        let meta_box = match &self.meta {
            MetaDetail::Title(_) => std::mem::size_of::<AcpMeta>(),
            MetaDetail::ExecuteFiles(_) => std::mem::size_of::<ExecuteFilesMeta>(),
            MetaDetail::Overflow(o) => std::mem::size_of::<MetaFields>()
                .saturating_add(o.acp.as_ref().map_or(0, |_| std::mem::size_of::<AcpMeta>())),
            _ => 0,
        };
        let exec_inner = self.execute().map_or(0, |e| {
            e.collapsed.as_deref().map_or(0, |list| {
                list.iter().fold(0usize, |acc, c| {
                    acc.saturating_add(c.input_summary.boxed_bytes()).saturating_add(
                        c.metadata.as_deref().map_or(0, |m| {
                            std::mem::size_of::<ColdStr>().saturating_add(m.resident_bytes())
                        }),
                    )
                })
            })
        });
        self.input.boxed_bytes().saturating_add(meta_box).saturating_add(exec_inner)
    }

    /// Full disjoint heap bytes owned by this summary (cold boxes, `ExecuteSummary`, collapsed
    /// inner call slices, boxed strings, and `Vec` capacities), excluding inline `size_of::<Self>()`.
    pub(crate) fn heap_bytes(&self) -> usize { self.heap_bytes_dedup(None) }

    pub(crate) fn heap_bytes_dedup(&self, mut seen: Option<&mut std::collections::HashSet<usize>>) -> usize {
        use std::mem::size_of;
        use std::sync::Arc;
        let slice_str = |s: &[Box<str>]| s.iter().fold(s.len().saturating_mul(size_of::<Box<str>>()), |a, x| a.saturating_add(x.len()));
        let files_b = |s: &[ToolFileSummary]| s.iter().fold(s.len().saturating_mul(size_of::<ToolFileSummary>()), |a, f| a.saturating_add(f.file.len()));
        let diags_b = |s: &[ToolDiagnosticSummary]| s.iter().fold(s.len().saturating_mul(size_of::<ToolDiagnosticSummary>()), |a, d| a.saturating_add(d.file.len()).saturating_add(d.message.len()));
        let exec_b = |opt: &Option<Box<ExecuteSummary>>, seen: &mut Option<&mut std::collections::HashSet<usize>>| opt.as_deref().map_or(0, |e| {
            let collapsed = e.collapsed.as_deref().map_or(0, |list| {
                list.iter().fold(list.len().saturating_mul(size_of::<CollapsedCallSummary>()), |a, c| {
                    let norm = if c.norm_input.is_empty() || is_shared_raw_json(&c.norm_input) {
                        0
                    } else if seen.as_deref_mut().is_none_or(|s| s.insert(Arc::as_ptr(&c.norm_input).cast::<()>() as usize)) {
                        c.norm_input.len()
                    } else { 0 };
                    let meta_b = c.metadata.as_deref().map_or(0, |m| {
                        let inner = match seen.as_deref_mut() {
                            Some(s) => m.resident_bytes_dedup(s),
                            None => m.resident_bytes(),
                        };
                        size_of::<ColdStr>().saturating_add(inner)
                    });
                    a.saturating_add(c.tool.len()).saturating_add(norm)
                        .saturating_add(c.input_summary.heap_bytes()).saturating_add(meta_b)
                })
            });
            size_of::<ExecuteSummary>()
                .saturating_add(slice_str(&e.running_shell_commands))
                .saturating_add(slice_str(&e.script.namespaces))
                .saturating_add(slice_str(&e.group.reads))
                .saturating_add(slice_str(&e.group.tools))
                .saturating_add(collapsed)
        });
        let meta = match &self.meta {
            MetaDetail::None | MetaDetail::OutputFacts { .. } | MetaDetail::Count { .. } => 0,
            MetaDetail::Loaded { items, .. } => slice_str(items),
            MetaDetail::Files { items, .. } => files_b(items),
            MetaDetail::Shell { shell_id, .. } => os(shell_id),
            MetaDetail::Synthetic { source_call_id, .. } => os(source_call_id),
            MetaDetail::Subagent { session_id, .. } => session_id.len(),
            MetaDetail::Skill(s) | MetaDetail::Error(s) => s.len(),
            MetaDetail::Title(a) => size_of::<AcpMeta>()
                .saturating_add(os(&a.title))
                .saturating_add(os(&a.model))
                .saturating_add(os(&a.workspace)),
            MetaDetail::Execute { exec, job_id, .. } => exec_b(exec, &mut seen).saturating_add(os(job_id)),
            MetaDetail::ExecuteFiles(ef) => size_of::<ExecuteFilesMeta>()
                .saturating_add(exec_b(&ef.exec, &mut seen)).saturating_add(files_b(&ef.files))
                .saturating_add(os(&ef.job_id)),
            MetaDetail::Overflow(o) => [&o.error, &o.meta_session_id, &o.shell_id, &o.meta_status, &o.meta_name, &o.meta_command, &o.source_call_id]
                .into_iter().fold(size_of::<MetaFields>(), |a, s| a.saturating_add(os(s)))
                .saturating_add(o.job_id.as_str().map_or(0, str::len))
                .saturating_add(diags_b(&o.diagnostics)).saturating_add(slice_str(&o.loaded))
                .saturating_add(files_b(&o.files)).saturating_add(exec_b(&o.execute, &mut seen))
                .saturating_add(o.acp.as_deref().map_or(0, |a| {
                    size_of::<AcpMeta>()
                        .saturating_add(os(&a.title))
                        .saturating_add(os(&a.model))
                        .saturating_add(os(&a.workspace))
                })),
        };
        self.input.heap_bytes().saturating_add(meta)
    }
}
