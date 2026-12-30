use crate::error::{DocError, Result};
use crate::model::{
    truncate_markdown, DocFormat, EditReport, InspectResult, ReadOptions, ReadResult,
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
pub struct DocxParagraph {
    pub index: usize,
    pub style: Option<String>,
    pub heading_level: Option<u8>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocxTable {
    pub index: usize,
    pub rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocxDocument {
    pub paragraphs: Vec<DocxParagraph>,
    pub tables: Vec<DocxTable>,
    pub headers: Vec<(String, String)>,
    pub footers: Vec<(String, String)>,
    pub placeholders: Vec<String>,
    pub rel_targets: Vec<(String, String)>,
    pub zip_entries: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DocxEditSpec {
    pub replacements: Vec<(String, String)>,
    pub paragraph_edits: Vec<(usize, String)>,
    pub table_edits: Vec<(usize, usize, usize, String)>,
    pub dry_run: bool,
}

pub fn parse_docx_bytes(bytes: &[u8]) -> Result<DocxDocument> {
    let limits = ZipLimits::default();
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    validate_zip_archive(&mut archive, limits)?;

    let mut zip_entries = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i)?;
        zip_entries.push(entry.name().to_string());
    }

    let doc_xml = read_zip_xml_string(&mut archive, "word/document.xml", limits)?;
    let (paragraphs, tables) = parse_word_body(&doc_xml)?;

    let mut header_names: Vec<String> = zip_entries
        .iter()
        .filter(|n| n.starts_with("word/header") && n.ends_with(".xml"))
        .cloned()
        .collect();
    header_names.sort();
    let mut headers = Vec::new();
    for h in header_names {
        if let Ok(xml) = read_zip_xml_string(&mut archive, &h, limits) {
            let (ps, _) = parse_word_body(&xml)?;
            let text = ps
                .into_iter()
                .map(|p| p.text)
                .filter(|t| !t.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !text.is_empty() {
                headers.push((h, text));
            }
        }
    }

    let mut footer_names: Vec<String> = zip_entries
        .iter()
        .filter(|n| n.starts_with("word/footer") && n.ends_with(".xml"))
        .cloned()
        .collect();
    footer_names.sort();
    let mut footers = Vec::new();
    for f in footer_names {
        if let Ok(xml) = read_zip_xml_string(&mut archive, &f, limits) {
            let (ps, _) = parse_word_body(&xml)?;
            let text = ps
                .into_iter()
                .map(|p| p.text)
                .filter(|t| !t.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !text.is_empty() {
                footers.push((f, text));
            }
        }
    }

    let mut placeholders = Vec::new();
    let mut push_ph = |text: &str| {
        for p in find_placeholders(text) {
            if !placeholders.contains(&p) {
                placeholders.push(p);
            }
        }
    };
    for p in &paragraphs {
        push_ph(&p.text);
    }
    for t in &tables {
        for r in &t.rows {
            for c in r {
                push_ph(c);
            }
        }
    }
    for (_, h) in &headers {
        push_ph(h);
    }
    for (_, f) in &footers {
        push_ph(f);
    }

    let rel_targets = if zip_entries
        .iter()
        .any(|e| e == "word/_rels/document.xml.rels")
    {
        let rels_xml = read_zip_xml_string(&mut archive, "word/_rels/document.xml.rels", limits)?;
        parse_ooxml_rels(&rels_xml)?
    } else {
        Vec::new()
    };

    Ok(DocxDocument {
        paragraphs,
        tables,
        headers,
        footers,
        placeholders,
        rel_targets,
        zip_entries,
    })
}

pub fn parse_ooxml_rels(xml: &str) -> Result<Vec<(String, String)>> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut rels = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if e.name().as_ref().ends_with(b"Relationship") {
                    let mut id = String::new();
                    let mut target = String::new();
                    let mut is_external = false;
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            b"Id" => id = String::from_utf8_lossy(&attr.value).to_string(),
                            b"Target" => target = String::from_utf8_lossy(&attr.value).to_string(),
                            b"TargetMode" => {
                                is_external = attr.value.as_ref().eq_ignore_ascii_case(b"External");
                            }
                            _ => {}
                        }
                    }
                    if !is_external && !target.is_empty() {
                        rels.push((id, target));
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(DocError::Xml(format!("rels parse error: {e}"))),
            _ => {}
        }
        buf.clear();
    }
    Ok(rels)
}

fn parse_word_body(xml: &str) -> Result<(Vec<DocxParagraph>, Vec<DocxTable>)> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();

    let mut paragraphs = Vec::new();
    let mut tables = Vec::new();

    let mut in_table = 0usize;
    let mut current_table: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_cell_paras: Vec<String> = Vec::new();

    let mut in_para = false;
    let mut para_style: Option<String> = None;
    let mut para_text = String::new();
    let mut in_t = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.name();
                match name.as_ref() {
                    b"w:tbl" => {
                        in_table += 1;
                        if in_table == 1 {
                            current_table = Vec::new();
                        }
                    }
                    b"w:tr" if in_table == 1 => {
                        current_row = Vec::new();
                    }
                    b"w:tc" if in_table == 1 => {
                        current_cell_paras = Vec::new();
                    }
                    b"w:p" => {
                        in_para = true;
                        para_style = None;
                        para_text.clear();
                    }
                    b"w:pStyle" if in_para => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"w:val" {
                                para_style = Some(String::from_utf8_lossy(&attr.value).to_string());
                            }
                        }
                    }
                    b"w:t" if in_para => {
                        in_t = true;
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let name = e.name();
                match name.as_ref() {
                    b"w:pStyle" if in_para => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"w:val" {
                                para_style = Some(String::from_utf8_lossy(&attr.value).to_string());
                            }
                        }
                    }
                    b"w:tab" if in_para => para_text.push('\t'),
                    b"w:br" if in_para => para_text.push('\n'),
                    _ => {}
                }
            }
            Ok(Event::Text(t)) if in_t => {
                let decoded = t
                    .unescape()
                    .map_err(|e| DocError::Xml(format!("DOCX text decode error: {e}")))?;
                para_text.push_str(&decoded);
            }
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"w:t" => in_t = false,
                b"w:p" if in_para => {
                    in_para = false;
                    let text = std::mem::take(&mut para_text);
                    if in_table == 0 {
                        let heading_level = para_style.as_deref().and_then(detect_heading_level);
                        paragraphs.push(DocxParagraph {
                            index: paragraphs.len(),
                            style: para_style.take(),
                            heading_level,
                            text,
                        });
                    } else if in_table == 1 {
                        current_cell_paras.push(text);
                    }
                }
                b"w:tc" if in_table == 1 => {
                    let cell_text = current_cell_paras
                        .drain(..)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    current_row.push(cell_text);
                }
                b"w:tr" if in_table == 1 => {
                    current_table.push(std::mem::take(&mut current_row));
                }
                b"w:tbl" if in_table > 0 => {
                    in_table -= 1;
                    if in_table == 0 {
                        tables.push(DocxTable {
                            index: tables.len(),
                            rows: std::mem::take(&mut current_table),
                        });
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => return Err(DocError::Xml(format!("DOCX parse error: {e}"))),
            _ => {}
        }
        buf.clear();
    }

    Ok((paragraphs, tables))
}

fn detect_heading_level(style: &str) -> Option<u8> {
    let lower = style.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("heading") {
        let trimmed = rest.trim();
        if let Ok(lvl) = trimmed.parse::<u8>() {
            if (1..=6).contains(&lvl) {
                return Some(lvl);
            }
        }
    }
    if lower == "title" {
        return Some(1);
    }
    None
}

pub fn inspect_docx(path: &Path) -> Result<InspectResult> {
    let bytes = fs::read(path)?;
    let doc = parse_docx_bytes(&bytes)?;
    let mut summary = BTreeMap::new();
    summary.insert("paragraphs".into(), serde_json::json!(doc.paragraphs.len()));
    summary.insert("tables".into(), serde_json::json!(doc.tables.len()));
    summary.insert("headers".into(), serde_json::json!(doc.headers.len()));
    summary.insert("footers".into(), serde_json::json!(doc.footers.len()));
    summary.insert("placeholders".into(), serde_json::json!(doc.placeholders));

    let outline: Vec<String> = doc
        .paragraphs
        .iter()
        .filter_map(|p| {
            p.heading_level
                .map(|lvl| format!("{} {}", "#".repeat(lvl as usize), p.text.trim()))
        })
        .collect();

    let mut warnings = Vec::new();
    if !doc.placeholders.is_empty() {
        warnings.push(format!(
            "{} unreplaced placeholder(s): {}",
            doc.placeholders.len(),
            doc.placeholders.join(", ")
        ));
    }

    Ok(InspectResult {
        path: path.display().to_string(),
        format: DocFormat::Docx,
        file_bytes: bytes.len() as u64,
        summary,
        outline,
        warnings,
    })
}

pub fn read_docx(path: &Path, opts: &ReadOptions) -> Result<ReadResult> {
    let bytes = fs::read(path)?;
    let doc = parse_docx_bytes(&bytes)?;
    let mut md = String::new();

    if !doc.headers.is_empty() {
        for (_, h) in &doc.headers {
            md.push_str(&format!("> Header: {}\n", h.replace('\n', " | ")));
        }
        md.push('\n');
    }

    for p in &doc.paragraphs {
        let trimmed = p.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(lvl) = p.heading_level {
            md.push_str(&format!("{} {}\n\n", "#".repeat(lvl as usize), trimmed));
        } else {
            md.push_str(trimmed);
            md.push_str("\n\n");
        }
    }

    for table in &doc.tables {
        if table.rows.is_empty() {
            continue;
        }
        md.push_str(&format!("<!-- Table {} -->\n", table.index + 1));
        md.push_str(&render_markdown_table(&table.rows));
        md.push('\n');
    }

    if !doc.footers.is_empty() {
        for (_, f) in &doc.footers {
            md.push_str(&format!("> Footer: {}\n", f.replace('\n', " | ")));
        }
    }

    let (markdown, truncated, total_chars) =
        truncate_markdown(md.trim_end().to_string(), opts.max_chars);
    let data = serde_json::to_value(&doc).unwrap_or(serde_json::Value::Null);

    Ok(ReadResult {
        path: path.display().to_string(),
        format: DocFormat::Docx,
        markdown,
        truncated,
        total_chars,
        data,
    })
}

pub fn render_markdown_table(rows: &[Vec<String>]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if cols == 0 {
        return String::new();
    }
    let mut out = String::new();
    for (ri, row) in rows.iter().enumerate() {
        out.push('|');
        for ci in 0..cols {
            let cell = row
                .get(ci)
                .map(|s| s.replace('|', "\\|").replace('\n', " "))
                .unwrap_or_default();
            out.push(' ');
            out.push_str(cell.trim());
            out.push_str(" |");
        }
        out.push('\n');
        if ri == 0 {
            out.push('|');
            for _ in 0..cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
    out
}

/// Surgically edit a DOCX file, healing split `<w:r>` runs and preserving formatting.
pub fn edit_docx_bytes(bytes: &[u8], spec: &DocxEditSpec) -> Result<(Vec<u8>, Vec<String>)> {
    let limits = ZipLimits::default();
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    validate_zip_archive(&mut archive, limits)?;

    let mut xml_parts: Vec<String> = Vec::new();
    for i in 0..archive.len() {
        let name = archive.by_index_raw(i)?.name().to_string();
        if name == "word/document.xml"
            || (name.starts_with("word/header") && name.ends_with(".xml"))
            || (name.starts_with("word/footer") && name.ends_with(".xml"))
        {
            xml_parts.push(name);
        }
    }

    let mut overrides: HashMap<String, Vec<u8>> = HashMap::new();
    let mut changes = Vec::new();

    for part in xml_parts {
        let mut xml = read_zip_xml_string(&mut archive, &part, limits)?;
        let mut part_modified = false;

        if !spec.replacements.is_empty() {
            let (patched, count) = replace_across_runs(&xml, "w:p", "w:t", &spec.replacements)?;
            if count > 0 {
                xml = patched;
                part_modified = true;
                changes.push(format!(
                    "{part}: replaced {count} occurrence(s) across runs"
                ));
            }
        }

        if part == "word/document.xml" {
            for (para_idx, new_text) in &spec.paragraph_edits {
                let (patched, ok) =
                    replace_paragraph_by_index(&xml, "w:p", "w:t", *para_idx, new_text)?;
                if ok {
                    xml = patched;
                    part_modified = true;
                    changes.push(format!("paragraph[{para_idx}] updated"));
                } else {
                    return Err(DocError::InvalidArgument(format!(
                        "paragraph index {para_idx} out of range"
                    )));
                }
            }

            for (tbl_idx, row_idx, col_idx, new_text) in &spec.table_edits {
                let (patched, ok) =
                    replace_docx_table_cell(&xml, *tbl_idx, *row_idx, *col_idx, new_text)?;
                if ok {
                    xml = patched;
                    part_modified = true;
                    changes.push(format!("table[{tbl_idx}][{row_idx}][{col_idx}] updated"));
                } else {
                    return Err(DocError::InvalidArgument(format!(
                        "table cell ({tbl_idx},{row_idx},{col_idx}) not found"
                    )));
                }
            }
        }

        if part_modified {
            overrides.insert(part, xml.into_bytes());
        }
    }

    let out_bytes = repack_zip_with_overrides(bytes, &overrides, limits)?;
    Ok((out_bytes, changes))
}

pub fn edit_docx(path: &Path, output: &Path, spec: &DocxEditSpec) -> Result<EditReport> {
    let original = fs::read(path)?;
    let (patched, changes) = edit_docx_bytes(&original, spec)?;
    atomic_write_bytes(output, &patched, spec.dry_run, |b| {
        parse_docx_bytes(b)?;
        Ok(())
    })?;
    Ok(EditReport {
        path: path.display().to_string(),
        output_path: output.display().to_string(),
        format: DocFormat::Docx,
        dry_run: spec.dry_run,
        changes,
        formulas_recalculated: 0,
        verification: None,
    })
}

fn replace_docx_table_cell(
    xml: &str,
    target_tbl: usize,
    target_row: usize,
    target_col: usize,
    new_text: &str,
) -> Result<(String, bool)> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut tbl_depth = 0usize;
    let mut tbl_idx: isize = -1;
    let mut row_idx: isize = -1;
    let mut col_idx: isize = -1;
    let mut cell_span: Option<(usize, usize)> = None;
    let mut cell_start = 0usize;

    loop {
        let pos_before = reader.buffer_position() as usize;
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"w:tbl" => {
                    tbl_depth += 1;
                    if tbl_depth == 1 {
                        tbl_idx += 1;
                        row_idx = -1;
                    }
                }
                b"w:tr" if tbl_depth == 1 => {
                    row_idx += 1;
                    col_idx = -1;
                }
                b"w:tc" if tbl_depth == 1 => {
                    col_idx += 1;
                    if tbl_idx as usize == target_tbl
                        && row_idx as usize == target_row
                        && col_idx as usize == target_col
                    {
                        cell_start = pos_before;
                    }
                }
                _ => {}
            },
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"w:tc" if tbl_depth == 1 => {
                    if tbl_idx as usize == target_tbl
                        && row_idx as usize == target_row
                        && col_idx as usize == target_col
                    {
                        cell_span = Some((cell_start, reader.buffer_position() as usize));
                        break;
                    }
                }
                b"w:tbl" if tbl_depth > 0 => {
                    tbl_depth -= 1;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => return Err(DocError::Xml(format!("table cell locate error: {e}"))),
            _ => {}
        }
        buf.clear();
    }

    let Some((start, end)) = cell_span else {
        return Ok((xml.to_string(), false));
    };
    let cell_xml = &xml[start..end];
    let (patched_cell, ok) = replace_paragraph_by_index(cell_xml, "w:p", "w:t", 0, new_text)?;
    if !ok {
        return Ok((xml.to_string(), false));
    }
    let mut out = String::with_capacity(xml.len() + new_text.len());
    out.push_str(&xml[..start]);
    out.push_str(&patched_cell);
    out.push_str(&xml[end..]);
    Ok((out, true))
}
