use crate::docx::{parse_ooxml_rels, render_markdown_table};
use crate::error::{DocError, Result};
use crate::model::{
    parse_index_filter, truncate_markdown, DocFormat, EditReport, InspectResult, ReadOptions,
    ReadResult,
};
use crate::security::{atomic_write_bytes, read_zip_xml_string, validate_zip_archive, ZipLimits};
use crate::xml_patch::{
    find_placeholders, repack_zip_with_overrides, replace_across_runs, replace_paragraph_by_index,
};
use quick_xml::events::Event;
use quick_xml::Reader;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Cursor;
use std::path::Path;
use zip::ZipArchive;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PptxShape {
    pub id: String,
    pub name: String,
    pub placeholder_type: Option<String>,
    pub x_emu: i64,
    pub y_emu: i64,
    pub cx_emu: i64,
    pub cy_emu: i64,
    /// Font size in points (default 18.0 if unspecified).
    pub font_size_pt: f64,
    pub paragraphs: Vec<String>,
    pub is_background: bool,
}

impl PptxShape {
    pub fn full_text(&self) -> String {
        self.paragraphs.join("\n")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PptxSlide {
    pub number: usize,
    pub path: String,
    pub title: Option<String>,
    pub shapes: Vec<PptxShape>,
    pub tables: Vec<Vec<Vec<String>>>,
    pub notes: Option<String>,
    pub notes_path: Option<String>,
    pub rel_targets: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PptxPresentation {
    pub slide_width_emu: i64,
    pub slide_height_emu: i64,
    pub slides: Vec<PptxSlide>,
    pub zip_entries: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PptxEditSpec {
    pub replacements: Vec<(String, String)>,
    /// `(1-based slide_num, shape_name_or_index, new_text)`
    pub shape_edits: Vec<(usize, String, String)>,
    /// `(1-based slide_num, new_notes_text)`
    pub notes_edits: Vec<(usize, String)>,
    pub dry_run: bool,
}

pub fn parse_pptx_bytes(bytes: &[u8]) -> Result<PptxPresentation> {
    let limits = ZipLimits::default();
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    validate_zip_archive(&mut archive, limits)?;

    let mut zip_entries = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        zip_entries.push(archive.by_index_raw(i)?.name().to_string());
    }

    let pres_xml = read_zip_xml_string(&mut archive, "ppt/presentation.xml", limits)?;
    let (slide_width_emu, slide_height_emu, slide_rids) = parse_presentation_xml(&pres_xml)?;

    let pres_rels_xml =
        read_zip_xml_string(&mut archive, "ppt/_rels/presentation.xml.rels", limits)?;
    let pres_rels: HashMap<String, String> =
        parse_ooxml_rels(&pres_rels_xml)?.into_iter().collect();

    let mut slide_paths: Vec<String> = Vec::new();
    for rid in slide_rids {
        if let Some(target) = pres_rels.get(&rid) {
            let full = normalize_ooxml_path("ppt", target);
            slide_paths.push(full);
        }
    }
    if slide_paths.is_empty() {
        slide_paths = zip_entries
            .iter()
            .filter(|e| e.starts_with("ppt/slides/slide") && e.ends_with(".xml"))
            .cloned()
            .collect();
        slide_paths.sort();
    }

    let mut slides = Vec::new();
    for (idx, slide_path) in slide_paths.into_iter().enumerate() {
        let slide_xml = read_zip_xml_string(&mut archive, &slide_path, limits)?;
        let (shapes, tables) = parse_slide_xml(&slide_xml)?;
        let title = shapes
            .iter()
            .find(|s| {
                matches!(
                    s.placeholder_type.as_deref(),
                    Some("title") | Some("ctrTitle")
                )
            })
            .or_else(|| shapes.iter().find(|s| !s.full_text().trim().is_empty()))
            .map(|s| s.full_text().trim().to_string())
            .filter(|s| !s.is_empty());

        // Resolve slide rels to locate notesSlide and validate targets
        let rels_path = slide_rels_path(&slide_path);
        let rel_targets = if zip_entries.iter().any(|e| e == &rels_path) {
            let rxml = read_zip_xml_string(&mut archive, &rels_path, limits)?;
            parse_ooxml_rels(&rxml)?
        } else {
            Vec::new()
        };

        let notes_path = rel_targets
            .iter()
            .find(|(_, t)| t.contains("notesSlide"))
            .map(|(_, t)| normalize_ooxml_path("ppt/slides", t));

        let notes = if let Some(ref np) = notes_path {
            if let Ok(nxml) = read_zip_xml_string(&mut archive, np, limits) {
                let (nshapes, _) = parse_slide_xml(&nxml)?;
                let text = nshapes
                    .into_iter()
                    .filter(|s| s.placeholder_type.as_deref() != Some("sldNum"))
                    .map(|s| s.full_text())
                    .filter(|t| !t.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.is_empty() {
                    None
                } else {
                    Some(text)
                }
            } else {
                None
            }
        } else {
            None
        };

        slides.push(PptxSlide {
            number: idx + 1,
            path: slide_path,
            title,
            shapes,
            tables,
            notes,
            notes_path,
            rel_targets,
        });
    }

    Ok(PptxPresentation {
        slide_width_emu,
        slide_height_emu,
        slides,
        zip_entries,
    })
}

fn slide_rels_path(slide_path: &str) -> String {
    if let Some((dir, file)) = slide_path.rsplit_once('/') {
        format!("{dir}/_rels/{file}.rels")
    } else {
        format!("_rels/{slide_path}.rels")
    }
}

pub fn normalize_ooxml_path(base_dir: &str, target: &str) -> String {
    if let Some(stripped) = target.strip_prefix('/') {
        return stripped.to_string();
    }
    let mut parts: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn parse_presentation_xml(xml: &str) -> Result<(i64, i64, Vec<String>)> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    // Standard 16:9 widescreen default: 12192000 x 6858000 EMU (13.333 x 7.5 in)
    let mut width: i64 = 12_192_000;
    let mut height: i64 = 6_858_000;
    let mut rids = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.name().as_ref() {
                b"p:sldSz" => {
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            b"cx" => {
                                if let Ok(v) = String::from_utf8_lossy(&attr.value).parse::<i64>() {
                                    width = v;
                                }
                            }
                            b"cy" => {
                                if let Ok(v) = String::from_utf8_lossy(&attr.value).parse::<i64>() {
                                    height = v;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                b"p:sldId" => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"r:id" {
                            rids.push(String::from_utf8_lossy(&attr.value).to_string());
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => return Err(DocError::Xml(format!("presentation.xml error: {e}"))),
            _ => {}
        }
        buf.clear();
    }

    Ok((width, height, rids))
}

type PptxTable = Vec<Vec<String>>;

fn parse_slide_xml(xml: &str) -> Result<(Vec<PptxShape>, Vec<PptxTable>)> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();

    let mut shapes = Vec::new();
    let mut tables = Vec::new();

    let mut in_sp = false;
    let mut cur_shape: Option<PptxShape> = None;
    let mut in_xfrm = false;
    let mut in_ap = false;
    let mut cur_para = String::new();
    let mut in_at = false;
    let mut font_sizes: Vec<f64> = Vec::new();

    let mut in_tbl = false;
    let mut cur_table: Vec<Vec<String>> = Vec::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut cur_cell = String::new();
    let mut in_tc = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"p:sp" => {
                    in_sp = true;
                    font_sizes.clear();
                    cur_shape = Some(PptxShape {
                        id: String::new(),
                        name: String::new(),
                        placeholder_type: None,
                        x_emu: 0,
                        y_emu: 0,
                        cx_emu: 0,
                        cy_emu: 0,
                        font_size_pt: 18.0,
                        paragraphs: Vec::new(),
                        is_background: false,
                    });
                }
                b"p:cNvPr" if in_sp => {
                    if let Some(ref mut sp) = cur_shape {
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                b"id" => sp.id = String::from_utf8_lossy(&attr.value).to_string(),
                                b"name" => {
                                    sp.name = String::from_utf8_lossy(&attr.value).to_string();
                                    if sp.name.to_ascii_lowercase().contains("background") {
                                        sp.is_background = true;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                b"p:ph" if in_sp => {
                    if let Some(ref mut sp) = cur_shape {
                        let mut ph_type = "body".to_string();
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"type" {
                                ph_type = String::from_utf8_lossy(&attr.value).to_string();
                            }
                        }
                        sp.placeholder_type = Some(ph_type);
                    }
                }
                b"a:xfrm" if in_sp => in_xfrm = true,
                b"a:off" if in_sp && in_xfrm => {
                    if let Some(ref mut sp) = cur_shape {
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                b"x" => {
                                    if let Ok(v) = String::from_utf8_lossy(&attr.value).parse() {
                                        sp.x_emu = v;
                                    }
                                }
                                b"y" => {
                                    if let Ok(v) = String::from_utf8_lossy(&attr.value).parse() {
                                        sp.y_emu = v;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                b"a:ext" if in_sp && in_xfrm => {
                    if let Some(ref mut sp) = cur_shape {
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                b"cx" => {
                                    if let Ok(v) = String::from_utf8_lossy(&attr.value).parse() {
                                        sp.cx_emu = v;
                                    }
                                }
                                b"cy" => {
                                    if let Ok(v) = String::from_utf8_lossy(&attr.value).parse() {
                                        sp.cy_emu = v;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                b"a:rPr" | b"a:defRPr" if in_sp => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"sz" {
                            if let Ok(hundredths) =
                                String::from_utf8_lossy(&attr.value).parse::<f64>()
                            {
                                font_sizes.push(hundredths / 100.0);
                            }
                        }
                    }
                }
                b"a:tbl" => {
                    in_tbl = true;
                    cur_table = Vec::new();
                }
                b"a:tr" if in_tbl => cur_row = Vec::new(),
                b"a:tc" if in_tbl => {
                    in_tc = true;
                    cur_cell.clear();
                }
                b"a:p" if in_sp || in_tc => {
                    in_ap = true;
                    cur_para.clear();
                }
                b"a:t" if in_ap => in_at = true,
                _ => {}
            },
            Ok(Event::Empty(e)) => match e.name().as_ref() {
                b"p:cNvPr" if in_sp => {
                    if let Some(ref mut sp) = cur_shape {
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                b"id" => sp.id = String::from_utf8_lossy(&attr.value).to_string(),
                                b"name" => {
                                    sp.name = String::from_utf8_lossy(&attr.value).to_string();
                                    if sp.name.to_ascii_lowercase().contains("background") {
                                        sp.is_background = true;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                b"p:ph" if in_sp => {
                    if let Some(ref mut sp) = cur_shape {
                        let mut ph_type = "body".to_string();
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"type" {
                                ph_type = String::from_utf8_lossy(&attr.value).to_string();
                            }
                        }
                        sp.placeholder_type = Some(ph_type);
                    }
                }
                b"a:off" if in_sp && in_xfrm => {
                    if let Some(ref mut sp) = cur_shape {
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                b"x" => {
                                    if let Ok(v) = String::from_utf8_lossy(&attr.value).parse() {
                                        sp.x_emu = v;
                                    }
                                }
                                b"y" => {
                                    if let Ok(v) = String::from_utf8_lossy(&attr.value).parse() {
                                        sp.y_emu = v;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                b"a:ext" if in_sp && in_xfrm => {
                    if let Some(ref mut sp) = cur_shape {
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                b"cx" => {
                                    if let Ok(v) = String::from_utf8_lossy(&attr.value).parse() {
                                        sp.cx_emu = v;
                                    }
                                }
                                b"cy" => {
                                    if let Ok(v) = String::from_utf8_lossy(&attr.value).parse() {
                                        sp.cy_emu = v;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                b"a:rPr" | b"a:defRPr" if in_sp => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"sz" {
                            if let Ok(hundredths) =
                                String::from_utf8_lossy(&attr.value).parse::<f64>()
                            {
                                font_sizes.push(hundredths / 100.0);
                            }
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Text(t)) if in_at => {
                let decoded = t
                    .unescape()
                    .map_err(|e| DocError::Xml(format!("PPTX text decode error: {e}")))?;
                cur_para.push_str(&decoded);
            }
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"a:t" => in_at = false,
                b"a:p" if in_ap => {
                    in_ap = false;
                    let text = std::mem::take(&mut cur_para);
                    if in_tc {
                        if !cur_cell.is_empty() && !text.is_empty() {
                            cur_cell.push(' ');
                        }
                        cur_cell.push_str(&text);
                    } else if let Some(ref mut sp) = cur_shape {
                        sp.paragraphs.push(text);
                    }
                }
                b"a:xfrm" => in_xfrm = false,
                b"p:sp" if in_sp => {
                    in_sp = false;
                    if let Some(mut sp) = cur_shape.take() {
                        if !font_sizes.is_empty() {
                            sp.font_size_pt = font_sizes.iter().copied().fold(0.0_f64, f64::max);
                        } else if matches!(
                            sp.placeholder_type.as_deref(),
                            Some("title") | Some("ctrTitle")
                        ) {
                            sp.font_size_pt = 32.0;
                        }
                        shapes.push(sp);
                    }
                }
                b"a:tc" if in_tc => {
                    in_tc = false;
                    cur_row.push(std::mem::take(&mut cur_cell));
                }
                b"a:tr" if in_tbl => {
                    cur_table.push(std::mem::take(&mut cur_row));
                }
                b"a:tbl" if in_tbl => {
                    in_tbl = false;
                    tables.push(std::mem::take(&mut cur_table));
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => return Err(DocError::Xml(format!("PPTX slide XML error: {e}"))),
            _ => {}
        }
        buf.clear();
    }

    Ok((shapes, tables))
}

pub fn inspect_pptx(path: &Path) -> Result<InspectResult> {
    let bytes = fs::read(path)?;
    let pres = parse_pptx_bytes(&bytes)?;

    let mut summary = BTreeMap::new();
    summary.insert("slide_count".into(), serde_json::json!(pres.slides.len()));
    summary.insert(
        "slide_size_emu".into(),
        serde_json::json!([pres.slide_width_emu, pres.slide_height_emu]),
    );
    let total_shapes: usize = pres.slides.iter().map(|s| s.shapes.len()).sum();
    let total_tables: usize = pres.slides.iter().map(|s| s.tables.len()).sum();
    let notes_slides = pres.slides.iter().filter(|s| s.notes.is_some()).count();
    summary.insert("shape_count".into(), serde_json::json!(total_shapes));
    summary.insert("table_count".into(), serde_json::json!(total_tables));
    summary.insert("slides_with_notes".into(), serde_json::json!(notes_slides));

    let mut outline = Vec::new();
    let mut placeholders = Vec::new();
    for s in &pres.slides {
        outline.push(format!(
            "Slide {}: {}",
            s.number,
            s.title.as_deref().unwrap_or("(untitled)")
        ));
        for sp in &s.shapes {
            for p in find_placeholders(&sp.full_text()) {
                if !placeholders.contains(&p) {
                    placeholders.push(p);
                }
            }
        }
    }

    let mut warnings = Vec::new();
    if !placeholders.is_empty() {
        warnings.push(format!(
            "{} placeholder(s): {}",
            placeholders.len(),
            placeholders.join(", ")
        ));
    }

    Ok(InspectResult {
        path: path.display().to_string(),
        format: DocFormat::Pptx,
        file_bytes: bytes.len() as u64,
        summary,
        outline,
        warnings,
    })
}

pub fn read_pptx(path: &Path, opts: &ReadOptions) -> Result<ReadResult> {
    let bytes = fs::read(path)?;
    let pres = parse_pptx_bytes(&bytes)?;
    let selected: Vec<usize> = match opts.slides.as_deref() {
        Some(spec) => parse_index_filter(spec, pres.slides.len())?,
        None => (1..=pres.slides.len()).collect(),
    };

    let mut md = String::new();
    let mut selected_slides = Vec::new();

    for slide in &pres.slides {
        if !selected.contains(&slide.number) {
            continue;
        }
        selected_slides.push(slide.clone());
        md.push_str(&format!(
            "## Slide {}: {}\n\n",
            slide.number,
            slide.title.as_deref().unwrap_or("(untitled)")
        ));
        for sp in &slide.shapes {
            let txt = sp.full_text();
            if txt.trim().is_empty() {
                continue;
            }
            md.push_str(&format!(
                "- **[{}]** ({:.1}pt): {}\n",
                sp.name,
                sp.font_size_pt,
                txt.trim().replace('\n', " / ")
            ));
        }
        for tbl in &slide.tables {
            md.push('\n');
            md.push_str(&render_markdown_table(tbl));
        }
        if let Some(ref notes) = slide.notes {
            md.push_str(&format!("\n> Speaker Notes: {}\n", notes.trim()));
        }
        md.push('\n');
    }

    let (markdown, truncated, total_chars) =
        truncate_markdown(md.trim_end().to_string(), opts.max_chars);

    Ok(ReadResult {
        path: path.display().to_string(),
        format: DocFormat::Pptx,
        markdown,
        truncated,
        total_chars,
        data: serde_json::json!({
            "slide_width_emu": pres.slide_width_emu,
            "slide_height_emu": pres.slide_height_emu,
            "slides": selected_slides,
        }),
    })
}

pub fn edit_pptx_bytes(bytes: &[u8], spec: &PptxEditSpec) -> Result<(Vec<u8>, Vec<String>)> {
    let limits = ZipLimits::default();
    let pres = parse_pptx_bytes(bytes)?;
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    validate_zip_archive(&mut archive, limits)?;

    let mut overrides: HashMap<String, Vec<u8>> = HashMap::new();
    let mut changes = Vec::new();

    // 1. Global placeholder/text replacements across all slides and notes
    if !spec.replacements.is_empty() {
        for slide in &pres.slides {
            let xml = read_zip_xml_string(&mut archive, &slide.path, limits)?;
            let (patched, count) = replace_across_runs(&xml, "a:p", "a:t", &spec.replacements)?;
            if count > 0 {
                overrides.insert(slide.path.clone(), patched.into_bytes());
                changes.push(format!(
                    "Slide {}: replaced {count} occurrence(s)",
                    slide.number
                ));
            }
            if let Some(ref npath) = slide.notes_path {
                if let Ok(nxml) = read_zip_xml_string(&mut archive, npath, limits) {
                    let (npatched, ncount) =
                        replace_across_runs(&nxml, "a:p", "a:t", &spec.replacements)?;
                    if ncount > 0 {
                        overrides.insert(npath.clone(), npatched.into_bytes());
                        changes.push(format!(
                            "Slide {} notes: replaced {ncount} occurrence(s)",
                            slide.number
                        ));
                    }
                }
            }
        }
    }

    // 2. Targeted slide shape text edits
    for (slide_num, shape_key, new_text) in &spec.shape_edits {
        let slide = pres
            .slides
            .iter()
            .find(|s| s.number == *slide_num)
            .ok_or_else(|| DocError::InvalidArgument(format!("slide {slide_num} not found")))?;
        let xml = if let Some(b) = overrides.get(&slide.path) {
            String::from_utf8_lossy(b).to_string()
        } else {
            read_zip_xml_string(&mut archive, &slide.path, limits)?
        };
        let (patched, ok) = replace_pptx_shape_text(&xml, shape_key, new_text)?;
        if !ok {
            return Err(DocError::InvalidArgument(format!(
                "shape '{shape_key}' not found on slide {slide_num}"
            )));
        }
        overrides.insert(slide.path.clone(), patched.into_bytes());
        changes.push(format!(
            "Slide {slide_num} shape '{shape_key}' text updated"
        ));
    }

    // 3. Speaker notes edits
    for (slide_num, new_notes) in &spec.notes_edits {
        let slide = pres
            .slides
            .iter()
            .find(|s| s.number == *slide_num)
            .ok_or_else(|| DocError::InvalidArgument(format!("slide {slide_num} not found")))?;
        let Some(ref npath) = slide.notes_path else {
            return Err(DocError::InvalidArgument(format!(
                "slide {slide_num} has no notesSlide part"
            )));
        };
        let nxml = if let Some(b) = overrides.get(npath) {
            String::from_utf8_lossy(b).to_string()
        } else {
            read_zip_xml_string(&mut archive, npath, limits)?
        };
        let (patched, ok) = replace_paragraph_by_index(&nxml, "a:p", "a:t", 0, new_notes)?;
        if ok {
            overrides.insert(npath.clone(), patched.into_bytes());
            changes.push(format!("Slide {slide_num} speaker notes updated"));
        }
    }

    let out = repack_zip_with_overrides(bytes, &overrides, limits)?;
    Ok((out, changes))
}

pub fn edit_pptx(path: &Path, output: &Path, spec: &PptxEditSpec) -> Result<EditReport> {
    let original = fs::read(path)?;
    let (patched, changes) = edit_pptx_bytes(&original, spec)?;
    atomic_write_bytes(output, &patched, spec.dry_run, |b| {
        parse_pptx_bytes(b)?;
        Ok(())
    })?;
    Ok(EditReport {
        path: path.display().to_string(),
        output_path: output.display().to_string(),
        format: DocFormat::Pptx,
        dry_run: spec.dry_run,
        changes,
        formulas_recalculated: 0,
        verification: None,
    })
}

fn replace_pptx_shape_text(xml: &str, shape_key: &str, new_text: &str) -> Result<(String, bool)> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut in_sp = false;
    let mut sp_start = 0usize;
    let mut sp_idx = 0usize;
    let mut sp_name = String::new();
    let mut sp_id = String::new();
    let mut target_span: Option<(usize, usize)> = None;

    loop {
        let pos_before = reader.buffer_position() as usize;
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"p:sp" => {
                    in_sp = true;
                    sp_start = pos_before;
                    sp_name.clear();
                    sp_id.clear();
                }
                b"p:cNvPr" if in_sp => {
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            b"name" => sp_name = String::from_utf8_lossy(&attr.value).to_string(),
                            b"id" => sp_id = String::from_utf8_lossy(&attr.value).to_string(),
                            _ => {}
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(e)) if in_sp && e.name().as_ref() == b"p:cNvPr" => {
                for attr in e.attributes().flatten() {
                    match attr.key.as_ref() {
                        b"name" => sp_name = String::from_utf8_lossy(&attr.value).to_string(),
                        b"id" => sp_id = String::from_utf8_lossy(&attr.value).to_string(),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) if e.name().as_ref() == b"p:sp" && in_sp => {
                in_sp = false;
                let matches = sp_name.eq_ignore_ascii_case(shape_key)
                    || sp_id == shape_key
                    || shape_key.parse::<usize>().ok() == Some(sp_idx);
                if matches {
                    target_span = Some((sp_start, reader.buffer_position() as usize));
                    break;
                }
                sp_idx += 1;
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(DocError::Xml(format!("shape locate error: {e}"))),
            _ => {}
        }
        buf.clear();
    }

    let Some((start, end)) = target_span else {
        return Ok((xml.to_string(), false));
    };
    let shape_xml = &xml[start..end];
    let (patched_sp, ok) = replace_paragraph_by_index(shape_xml, "a:p", "a:t", 0, new_text)?;
    if !ok {
        return Ok((xml.to_string(), false));
    }
    let mut out = String::with_capacity(xml.len() + new_text.len());
    out.push_str(&xml[..start]);
    out.push_str(&patched_sp);
    out.push_str(&xml[end..]);
    Ok((out, true))
}
