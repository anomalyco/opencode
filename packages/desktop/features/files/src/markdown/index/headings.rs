//! Heading slug disambiguation, CommonMark §4.7 link-reference extraction, and eager-mode
//! heading offset scanning for Files Markdown (`markdown::index`).

use std::collections::{HashMap, HashSet};

use rune_kit::markdown::{Block, Inline, parse_cached_with, parse_with};

use super::super::blocks::{
    LineMeta, fence_open, is_atx_heading, is_fence_close, scan_atx_or_setext_offsets, unpad_inline,
};
use super::HeadingEntry;
use crate::links::slug;

/// GitHub-compatible heading slug disambiguator (`usage`, `usage-1`, `usage-2`, ...).
#[derive(Default)]
pub(super) struct Slugger {
    used: HashSet<String>,
    counts: HashMap<String, usize>,
}

impl Slugger {
    pub(super) fn next(&mut self, raw: &str) -> String {
        let base = slug(raw);
        let count = self.counts.entry(base.clone()).or_insert(0);
        let mut cand = if *count == 0 { base.clone() } else { format!("{base}-{count}") };
        *count += 1;
        while !self.used.insert(cand.clone()) {
            cand = format!("{base}-{}", *count);
            *count += 1;
        }
        cand
    }
}

/// Extracts verified 0-block CommonMark §4.7 link reference definitions from `src`.
pub(super) fn extract_ref_defs(src: &str, lines: &[LineMeta]) -> Box<str> {
    if !src.contains("]:") {
        return Box::from("");
    }
    let mut defs = String::new();
    let mut i = 0usize;
    let mut fence: Option<(u8, usize)> = None;
    while i < lines.len() {
        let l = &lines[i];
        if l.is_blank() {
            i += 1;
            continue;
        }
        let r = &src[l.first_non_ws..l.trimmed_end];
        if let Some((ch, len)) = fence {
            if l.indent < 4 && is_fence_close(r, ch, len) {
                fence = None;
            }
            i += 1;
            continue;
        }
        if l.indent < 4 && let Some(spec) = fence_open(r) {
            fence = Some(spec);
            i += 1;
            continue;
        }
        let stripped = r.trim_start_matches(['>', ' ', '\t']);
        if stripped.starts_with('[') {
            let max_end = (i + 3).min(lines.len());
            let mut matched_span = None;
            for end_i in (i + 1..=max_end).rev() {
                if lines[i..end_i].iter().any(LineMeta::is_blank) {
                    continue;
                }
                let raw = &src[lines[i].first_non_ws..lines[end_i - 1].end];
                if !raw.contains("]:") {
                    continue;
                }
                let normalized: String = raw
                    .lines()
                    .map(|ln| ln.trim_start_matches(['>', ' ', '\t']))
                    .collect::<Vec<_>>()
                    .join("\n");
                if parse_with(&normalized, super::super::DIALECT).is_empty() {
                    matched_span = Some((end_i, normalized));
                    break;
                }
            }
            if let Some((next_i, def_text)) = matched_span {
                if !defs.is_empty() {
                    defs.push('\n');
                }
                defs.push_str(&def_text);
                i = next_i;
                continue;
            }
        }
        i += 1;
    }
    defs.into_boxed_str()
}

/// Resolves a GitHub-disambiguated heading slug directly against `raw_after_frontmatter`,
/// returning its byte offset so Source-mode jumps never shift on synthesized YAML fences.
pub(in crate::markdown) fn source_heading_offset(raw_after_frontmatter: &str, want: &str) -> Option<usize> {
    if raw_after_frontmatter.is_empty() {
        return None;
    }
    let blocks = parse_cached_with(raw_after_frontmatter, super::super::DIALECT);
    scan_eager_headings(raw_after_frontmatter, &blocks)
        .into_iter()
        .find(|h| h.slug.as_ref() == want)
        .map(|h| h.body_offset as usize)
}

pub(super) fn scan_eager_headings(src: &str, blocks: &[Block]) -> Vec<HeadingEntry> {
    let offsets = scan_atx_or_setext_offsets(src, 0);
    let ast_headings: Vec<&Inline> = blocks
        .iter()
        .filter_map(|b| match b {
            Block::Heading(_, inl) => Some(inl),
            _ => None,
        })
        .collect();
    let mut slugger = Slugger::default();
    if offsets.len() == ast_headings.len() {
        return offsets
            .into_iter()
            .zip(ast_headings)
            .map(|(at, inl)| HeadingEntry {
                body_offset: at as u32,
                row_idx: 0,
                slug: slugger.next(&unpad_inline(&inl.text)).into_boxed_str(),
            })
            .collect();
    }
    let mut out = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut at = 0usize;
    for line in src.split_inclusive('\n') {
        let t = line.trim_end_matches(['\n', '\r']);
        let lead = t.trim_start();
        if fence.is_none() && let Some((ch, run)) = fence_open(lead) {
            fence = Some((ch, run));
            at += line.len();
            continue;
        }
        if let Some((open, len)) = fence {
            if is_fence_close(lead, open, len) {
                fence = None;
            }
        } else if is_atx_heading(lead) {
            let n = lead.bytes().take_while(|&b| b == b'#').count();
            let raw = lead[n..].trim().trim_end_matches('#').trim();
            out.push(HeadingEntry {
                body_offset: at as u32,
                row_idx: 0,
                slug: slugger.next(raw).into_boxed_str(),
            });
        }
        at += line.len();
    }
    out
}
