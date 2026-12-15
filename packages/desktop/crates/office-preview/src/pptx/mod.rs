//! PowerPoint (`presentation.worker.ts`): the deck opens with no faces of its own, every family it
//! names is registered with the face PowerPoint would draw it with (`presentationFace`), and each
//! slide is laid out and becomes a scene on request. Embedded media stays compact in the opened
//! package and decodes lazily on slide render into a bounded `16 MiB` decoded-RGBA LRU. After
//! BetterOffice's native viewer (`pptx_editing.rs`, Apache-2.0).

mod paint;
mod scene;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use betteroffice_fonts::{FontSource, LastResortOffice};
use betteroffice_pptx::{
    Bullet, GraphicFrameData, OpenOptions, ParagraphProperties, Placeholder, PptxPackage,
    Presentation, RunProperties, ShapeNode, SlideLayout, SlideMaster, TextBody,
};
use ooxml_drawingml::chart::{
    ChartAxis, ChartDataLabels, ChartLabelRun, ChartSeries, ChartSpace, ChartTextProperties,
};
use serde_json::Value;
use vello::peniko::{Blob, FontData, ImageData};

use crate::PageInfo;
use crate::fonts::FontPacks;
use crate::media::{DECODED_IMAGE_CACHE_BYTES, DecodedImageCache, decode_image};
use crate::shared::PageScene;

/// Px per English Metric Unit: a slide's size from its EMU.
const EMU_PER_PX: f64 = 9525.0;

pub struct Pptx {
    deck: Presentation,
    fonts: HashMap<u32, FontData>,
    /// Index from asset `part_path` into `self.deck.package().media` (zero encoded-byte copy).
    media_index: HashMap<String, usize>,
    /// Bounded lazy decoded-RGBA8 LRU (`16 MiB`) populated only as slides render.
    decoded_images: RefCell<DecodedImageCache>,
    label: Option<FontData>,
    pages: Vec<PageInfo>,
    /// The deck holds Chinese, Japanese or Korean text.
    pub wants_cjk: bool,
}

impl Pptx {
    pub fn open(bytes: &[u8], packs: &FontPacks) -> Result<Pptx> {
        let mut deck = Presentation::open_with_options(bytes, &OpenOptions { font_source: FontSource::Backstop, ..OpenOptions::default() })?;
        let (families, cjk_scripts) = scan_package(deck.package());
        let mut fonts = HashMap::new();
        for family in families.iter().map(String::as_str).chain(["Calibri", "Arial"]) {
            for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
                if let Some((_, blob)) = packs.face_blob(family, bold, italic, LastResortOffice::PowerPoint)
                    && let Ok(id) = deck.register_font(family, bold, italic, blob.data())
                {
                    fonts.insert(id, FontData::new(blob, 0));
                }
            }
        }
        let wants_cjk = !cjk_scripts.is_empty();
        let mut scripts: Vec<&str> = vec!["arabic", "hebrew"];
        scripts.extend_from_slice(&cjk_scripts);
        if packs.has_cjk() {
            for script in ["cjk-sc", "cjk-tc", "cjk-jp", "cjk-kr"] {
                if !scripts.contains(&script) {
                    scripts.push(script);
                }
            }
        }
        let mut seen_fallbacks: HashSet<(String, bool, bool)> = HashSet::new();
        for handle in scripts.into_iter().flat_map(|s| [false, true].map(|bold| packs.script_face(s, bold))).flatten() {
            if !seen_fallbacks.insert((handle.family.clone(), handle.bold, handle.italic)) {
                continue;
            }
            if let Some(blob) = packs.load_blob(&handle)
                && let Ok(id) = deck.register_fallback_font(&handle.family, handle.bold, handle.italic, blob.data())
            {
                fonts.insert(id, FontData::new(blob, 0));
            }
        }
        let label = packs.face_blob("Arial", false, false, LastResortOffice::PowerPoint).map(|(_, blob)| FontData::new(blob, 0));
        let snapshot = deck.snapshot().context("snapshot opened PPTX")?;
        let (width, height) = (snapshot.width_emu as f64 / EMU_PER_PX, snapshot.height_emu as f64 / EMU_PER_PX);
        let pages = deck.slides().iter().map(|s| PageInfo { width, height, hidden: s.hidden == Some(true), notes: s.notes.trim().to_owned() }).collect();
        let media_index = deck.package().media.iter().enumerate().map(|(i, part)| (part.part_path.clone(), i)).collect();
        let decoded_images = RefCell::new(DecodedImageCache::new(DECODED_IMAGE_CACHE_BYTES));
        Ok(Pptx { deck, fonts, media_index, decoded_images, label, pages, wants_cjk })
    }

    pub fn pages(&self) -> Vec<PageInfo> {
        self.pages.clone()
    }

    pub fn scene(&self, slide: usize) -> Result<PageScene> {
        let rendered = self.deck.render_slide(slide).with_context(|| format!("layout slide {}", slide + 1))?;
        let media = &self.deck.package().media;
        let images = |asset: &str, effects: &[pptx_render::ImageEffect]| -> Result<ImageData, String> {
            let Some(&idx) = self.media_index.get(asset) else {
                return Err(format!("image asset {asset} is missing"));
            };
            let part = &media[idx];
            let mut image = self.decoded_images.borrow_mut().get_or_decode(asset, || decode_image(&part.bytes, &part.part_path))?;
            if !effects.is_empty() {
                let mut pixels = image.data.data().to_vec();
                pptx_render::apply_image_effects(&mut pixels, effects);
                image.data = Blob::from(pixels);
            }
            Ok(image)
        };
        let resources = scene::Resources { fonts: &self.fonts, images: &images, label: self.label.as_ref() };
        scene::translate_slide(&rendered.display_list, &resources).map_err(anyhow::Error::msg)
    }
}

struct PackageScan {
    families: Vec<String>,
    hits: CjkHits,
}

#[derive(Default)]
struct CjkHits {
    sc: bool,
    tc: bool,
    jp: bool,
    kr: bool,
}

#[derive(Default)]
struct ParaCjkState {
    kana: bool,
    hangul: bool,
    bopomofo: bool,
    undecided_han: bool,
}

impl ParaCjkState {
    fn finish(self, hits: &mut CjkHits) {
        if self.undecided_han && !self.kana && !self.hangul && !self.bopomofo {
            hits.sc = true;
        }
    }
}

struct TextCascade<'a> {
    layout_body: Option<&'a TextBody>,
    master_body: Option<&'a TextBody>,
    master_style: &'a [ParagraphProperties],
    default_style: &'a [ParagraphProperties],
    default_para: Option<&'a ParagraphProperties>,
}

/// Directly scans the typed `PptxPackage` (presentation defaults, themes, slides, notes, tables,
/// layouts, masters, SmartArt drawings, and charts) to collect referenced font families and detect
/// which CJK scripts appear in actual deck text (including bullet characters and inherited
/// language tags) without allocating `serde_json::Value` package trees.
fn scan_package(pkg: &PptxPackage) -> (Vec<String>, Vec<&'static str>) {
    let mut scan = PackageScan { families: Vec::new(), hits: CjkHits::default() };
    for props in &pkg.presentation.default_text_style {
        scan_para_props_families(props, &mut scan.families);
    }
    if let Some(props) = pkg.presentation.default_text_paragraph.as_deref() {
        scan_para_props_families(props, &mut scan.families);
    }
    for theme_part in &pkg.themes {
        let scheme = &theme_part.theme.font_scheme;
        for font in [&scheme.major_font, &scheme.minor_font] {
            push_family(&mut scan.families, &font.latin);
            push_family(&mut scan.families, &font.ea);
            push_family(&mut scan.families, &font.cs);
        }
    }
    let deck_cjk_lang = default_cjk_lang(pkg);
    for slide in &pkg.slides {
        let layout = slide
            .layout_part_path
            .as_deref()
            .and_then(|path| pkg.layouts.iter().find(|l| l.part_path == path));
        let master = layout
            .and_then(|l| l.master_part_path.as_deref())
            .and_then(|path| pkg.masters.iter().find(|m| m.part_path == path))
            .or_else(|| pkg.masters.first());
        scan_shapes(&slide.shapes, layout, master, pkg, &mut scan);
        scan_text(&slide.notes, deck_cjk_lang, &mut scan.hits);
    }
    for layout in &pkg.layouts {
        let master = layout
            .master_part_path
            .as_deref()
            .and_then(|path| pkg.masters.iter().find(|m| m.part_path == path))
            .or_else(|| pkg.masters.first());
        scan_shapes(&layout.shapes, None, master, pkg, &mut scan);
    }
    for master in &pkg.masters {
        for style in [&master.text_styles.title, &master.text_styles.body, &master.text_styles.other] {
            for props in style {
                scan_para_props_families(props, &mut scan.families);
            }
        }
        scan_shapes(&master.shapes, None, Some(master), pkg, &mut scan);
    }
    for diagram in &pkg.diagram_drawings {
        scan_shapes(&diagram.shapes, None, pkg.masters.first(), pkg, &mut scan);
    }
    for chart_part in &pkg.charts {
        scan_chart(&chart_part.chart, deck_cjk_lang, &mut scan);
    }
    let mut scripts = Vec::new();
    if scan.hits.sc {
        scripts.push("cjk-sc");
    }
    if scan.hits.tc {
        scripts.push("cjk-tc");
    }
    if scan.hits.jp {
        scripts.push("cjk-jp");
    }
    if scan.hits.kr {
        scripts.push("cjk-kr");
    }
    (scan.families, scripts)
}

fn push_family(out: &mut Vec<String>, name: &str) {
    let name = name.trim();
    if !name.is_empty()
        && !name.starts_with('+')
        && out.len() < 64
        && !out.iter().any(|f| f.eq_ignore_ascii_case(name))
    {
        out.push(name.to_owned());
    }
}

fn scan_run_props_families(props: &RunProperties, families: &mut Vec<String>) {
    if let Some(family) = &props.font_family {
        push_family(families, family);
    }
}

fn scan_para_props_families(props: &ParagraphProperties, families: &mut Vec<String>) {
    if let Some(run) = &props.default_run {
        scan_run_props_families(run, families);
    }
    if families.len() >= 64 {
        return;
    }
    if let Some(bullet_font) = &props.bullet_font
        && let Ok(Value::Object(map)) = serde_json::to_value(bullet_font)
        && map.get("type").and_then(Value::as_str) == Some("typeface")
        && let Some(name) = map.get("value").and_then(Value::as_str)
    {
        push_family(families, name);
    }
}

fn props_cjk_lang(props: &ParagraphProperties) -> Option<&str> {
    props
        .default_run
        .as_ref()
        .and_then(|r| r.language.as_deref())
        .filter(|tag| ooxml_text::han_script_for_language(tag).is_some())
}

fn default_cjk_lang(pkg: &PptxPackage) -> Option<&str> {
    pkg.presentation
        .default_text_style
        .iter()
        .find_map(props_cjk_lang)
        .or_else(|| pkg.presentation.default_text_paragraph.as_deref().and_then(props_cjk_lang))
        .or_else(|| {
            pkg.masters.first().and_then(|m| {
                m.text_styles
                    .body
                    .iter()
                    .chain(&m.text_styles.other)
                    .chain(&m.text_styles.title)
                    .find_map(props_cjk_lang)
            })
        })
}

fn master_text_style<'a>(master: &'a SlideMaster, placeholder: Option<&Placeholder>) -> &'a [ParagraphProperties] {
    match placeholder.and_then(|p| p.placeholder_type.as_deref()) {
        Some("title" | "ctrTitle") => master.text_styles.title.as_slice(),
        Some("body" | "subTitle" | "obj") => master.text_styles.body.as_slice(),
        Some(_) | None => master.text_styles.other.as_slice(),
    }
}

fn find_placeholder_text<'a>(shapes: &'a [ShapeNode], target: &Placeholder) -> Option<&'a TextBody> {
    for node in shapes {
        match node {
            ShapeNode::Shape(shape) => {
                if shape.base.placeholder.as_ref().is_some_and(|ph| ph.matches(target)) {
                    return shape.text.as_ref();
                }
            }
            ShapeNode::Group(group) => {
                if let Some(found) = find_placeholder_text(&group.children, target) {
                    return Some(found);
                }
            }
            ShapeNode::GraphicFrame(_) | ShapeNode::Picture(_) => {}
        }
    }
    None
}

fn scan_shapes(
    shapes: &[ShapeNode],
    layout: Option<&SlideLayout>,
    master: Option<&SlideMaster>,
    pkg: &PptxPackage,
    scan: &mut PackageScan,
) {
    for node in shapes {
        match node {
            ShapeNode::Shape(shape) => {
                if let Some(body) = &shape.text {
                    let placeholder = shape.base.placeholder.as_ref();
                    let cascade = TextCascade {
                        layout_body: placeholder.and_then(|ph| layout.and_then(|l| find_placeholder_text(&l.shapes, ph))),
                        master_body: placeholder.and_then(|ph| master.and_then(|m| find_placeholder_text(&m.shapes, ph))),
                        master_style: master.map_or(&[], |m| master_text_style(m, placeholder)),
                        default_style: &pkg.presentation.default_text_style,
                        default_para: pkg.presentation.default_text_paragraph.as_deref(),
                    };
                    scan_text_body(body, &cascade, scan);
                }
            }
            ShapeNode::GraphicFrame(frame) => {
                if let GraphicFrameData::Table(table) = &frame.data {
                    let cascade = TextCascade {
                        layout_body: None,
                        master_body: None,
                        master_style: master.map_or(&[], |m| m.text_styles.other.as_slice()),
                        default_style: &pkg.presentation.default_text_style,
                        default_para: pkg.presentation.default_text_paragraph.as_deref(),
                    };
                    for row in &table.rows {
                        for cell in &row.cells {
                            scan_text_body(&cell.text, &cascade, scan);
                        }
                    }
                }
            }
            ShapeNode::Group(group) => scan_shapes(&group.children, layout, master, pkg, scan),
            ShapeNode::Picture(_) => {}
        }
    }
}

fn scan_text_body(body: &TextBody, cascade: &TextCascade<'_>, scan: &mut PackageScan) {
    for props in &body.list_style {
        scan_para_props_families(props, &mut scan.families);
    }
    if let Some(props) = body.default_list_style.as_deref() {
        scan_para_props_families(props, &mut scan.families);
    }
    for paragraph in &body.paragraphs {
        scan_para_props_families(&paragraph.properties, &mut scan.families);
        if let Some(end) = &paragraph.end_properties {
            scan_run_props_families(end, &mut scan.families);
        }
        let level = paragraph.properties.level as usize;
        let props_chain: [Option<&ParagraphProperties>; 10] = [
            Some(&paragraph.properties),
            body.list_style.get(level),
            body.default_list_style.as_deref(),
            cascade.layout_body.and_then(|b| b.list_style.get(level)),
            cascade.layout_body.and_then(|b| b.default_list_style.as_deref()),
            cascade.master_body.and_then(|b| b.list_style.get(level)),
            cascade.master_body.and_then(|b| b.default_list_style.as_deref()),
            cascade.master_style.get(level),
            cascade.default_style.get(level),
            cascade.default_para,
        ];
        let inherited_lang = paragraph
            .end_properties
            .as_ref()
            .and_then(|p| p.language.as_deref())
            .filter(|tag| ooxml_text::han_script_for_language(tag).is_some())
            .or_else(|| props_chain.into_iter().flatten().find_map(props_cjk_lang));

        let mut para_state = ParaCjkState::default();
        let bullet = if paragraph.runs.is_empty() {
            paragraph.properties.bullet.as_ref()
        } else {
            props_chain.into_iter().flatten().find_map(|p| p.bullet.as_ref())
        };
        if let Some(Bullet::Character { value }) = bullet {
            scan_fragment(value, inherited_lang, &mut scan.hits, &mut para_state);
        }
        for run in &paragraph.runs {
            scan_run_props_families(&run.properties, &mut scan.families);
            let run_lang = run
                .properties
                .language
                .as_deref()
                .filter(|tag| ooxml_text::han_script_for_language(tag).is_some())
                .or(inherited_lang);
            scan_fragment(&run.text, run_lang, &mut scan.hits, &mut para_state);
        }
        para_state.finish(&mut scan.hits);
    }
}

fn push_chart_font(tp: &ChartTextProperties, families: &mut Vec<String>) {
    if let Some(font) = &tp.font {
        push_family(families, font);
    }
}

fn scan_chart(chart: &ChartSpace, lang: Option<&str>, scan: &mut PackageScan) {
    if let Some(title) = &chart.title {
        scan_text(title, lang, &mut scan.hits);
    }
    if let Some(tp) = &chart.text {
        push_chart_font(tp, &mut scan.families);
    }
    if let Some(tp) = &chart.title_text {
        push_chart_font(tp, &mut scan.families);
    }
    if let Some(legend) = &chart.legend
        && let Some(tp) = &legend.text
    {
        push_chart_font(tp, &mut scan.families);
    }
    for series in &chart.series {
        scan_chart_series(series, lang, scan);
    }
    for group in &chart.plot_groups {
        for series in &group.series {
            scan_chart_series(series, lang, scan);
        }
        if let Some(labels) = &group.data_labels {
            scan_chart_labels(labels, lang, scan, true);
        }
    }
    if let Some(axes) = &chart.axes {
        if let Some(axis) = &axes.category {
            scan_chart_axis(axis, lang, scan);
        }
        if let Some(axis) = &axes.value {
            scan_chart_axis(axis, lang, scan);
        }
    }
    if let Some(axis_list) = &chart.axis_list {
        for axis in axis_list {
            scan_chart_axis(axis, lang, scan);
        }
    }
}

fn scan_chart_series(series: &ChartSeries, lang: Option<&str>, scan: &mut PackageScan) {
    if let Some(name) = &series.name {
        scan_text(name, lang, &mut scan.hits);
    }
    for cat in &series.categories {
        scan_text(cat, lang, &mut scan.hits);
    }
    if let Some(fmt) = &series.value_format {
        scan_text(fmt, lang, &mut scan.hits);
    }
    if let Some(labels) = &series.data_labels {
        scan_chart_labels(labels, lang, scan, true);
    }
}

fn scan_chart_axis(axis: &ChartAxis, lang: Option<&str>, scan: &mut PackageScan) {
    if let Some(title) = &axis.title {
        scan_text(title, lang, &mut scan.hits);
    }
    if let Some(labels) = &axis.labels {
        for label in labels {
            scan_text(label, lang, &mut scan.hits);
        }
    }
    if let Some(fmt) = &axis.number_format {
        scan_text(fmt, lang, &mut scan.hits);
    }
    if let Some(tp) = &axis.text {
        push_chart_font(tp, &mut scan.families);
    }
}

fn scan_chart_labels(labels: &ChartDataLabels, lang: Option<&str>, scan: &mut PackageScan, recurse_points: bool) {
    if let Some(sep) = &labels.separator {
        scan_text(sep, lang, &mut scan.hits);
    }
    if let Some(fmt) = &labels.number_format {
        scan_text(fmt, lang, &mut scan.hits);
    }
    if let Some(tp) = &labels.text {
        push_chart_font(tp, &mut scan.families);
    }
    if recurse_points
        && let Some(points) = &labels.points
    {
        for point in points {
            if let Some(text) = &point.text {
                scan_text(text, lang, &mut scan.hits);
            }
            if let Some(runs) = &point.runs {
                for run in runs {
                    if let ChartLabelRun::Text(text) = run {
                        scan_text(text, lang, &mut scan.hits);
                    }
                }
            }
            scan_chart_labels(&point.labels, lang, scan, false);
        }
    }
}

fn scan_text(text: &str, lang: Option<&str>, hits: &mut CjkHits) {
    if text.is_ascii() {
        return;
    }
    let mut state = ParaCjkState::default();
    scan_fragment(text, lang, hits, &mut state);
    state.finish(hits);
}

fn scan_fragment(text: &str, lang: Option<&str>, hits: &mut CjkHits, state: &mut ParaCjkState) {
    if text.is_ascii() {
        return;
    }
    let mut han = false;
    for ch in text.chars() {
        match crate::fonts::explicit_cjk_script(ch) {
            Some("cjk-jp") => {
                hits.jp = true;
                state.kana = true;
            }
            Some("cjk-kr") => {
                hits.kr = true;
                state.hangul = true;
            }
            Some("cjk-tc") => {
                hits.tc = true;
                state.bopomofo = true;
            }
            _ if crate::fonts::cjk_char(ch) => han = true,
            _ => {}
        }
    }
    if han {
        match lang.and_then(ooxml_text::han_script_for_language) {
            Some("cjk-tc") => hits.tc = true,
            Some("cjk-jp") => hits.jp = true,
            Some("cjk-kr") => hits.kr = true,
            Some("cjk-sc") => hits.sc = true,
            _ => state.undecided_han = true,
        }
    }
}
