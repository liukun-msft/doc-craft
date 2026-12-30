use crate::docx::{parse_ooxml_rels, render_markdown_table};
use crate::error::{DocError, Result};
use crate::model::{
    parse_name_filter, truncate_markdown, DocFormat, EditReport, InspectResult, ReadOptions,
    ReadResult,
};
use crate::security::{atomic_write_bytes, read_zip_xml_string, validate_zip_archive, ZipLimits};
use crate::xml_patch::{repack_zip_with_overrides, xml_escape};
use formula_engine::{
    parse_qualified_cell_ref, CellAddr, CellValue, EvalReport, FormulaError, WorkbookModel,
};
use quick_xml::events::Event;
use quick_xml::Reader;
use rust_xlsxwriter::Workbook;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Cursor;
use std::path::Path;
use zip::ZipArchive;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XlsxSheetMeta {
    pub name: String,
    pub path: String,
    pub sheet_id: String,
    pub r_id: String,
}

#[derive(Debug, Clone)]
pub struct LoadedXlsx {
    pub sheets_meta: Vec<XlsxSheetMeta>,
    pub model: WorkbookModel,
    pub shared_strings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct XlsxEditSpec {
    /// `(SheetName!A1, raw_value_or_=formula)`
    pub cell_sets: Vec<(String, String)>,
    /// `(SheetName, row_values)`
    pub append_rows: Vec<(String, Vec<String>)>,
    /// Sheet names to create
    pub add_sheets: Vec<String>,
    pub dry_run: bool,
}

/// Load full XLSX workbook directly from OOXML parts so BOTH raw formulas `<f>` and cached `<v>` values
/// are extracted accurately without lossy conversion.
pub fn load_xlsx_bytes(bytes: &[u8]) -> Result<LoadedXlsx> {
    let limits = ZipLimits::default();
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    validate_zip_archive(&mut archive, limits)?;

    let workbook_xml = read_zip_xml_string(&mut archive, "xl/workbook.xml", limits)?;
    let rels_xml = read_zip_xml_string(&mut archive, "xl/_rels/workbook.xml.rels", limits)?;
    let rels: HashMap<String, String> = parse_ooxml_rels(&rels_xml)?.into_iter().collect();

    let shared_strings = if archive.by_name("xl/sharedStrings.xml").is_ok() {
        let ss_xml = read_zip_xml_string(&mut archive, "xl/sharedStrings.xml", limits)?;
        parse_shared_strings(&ss_xml)?
    } else {
        Vec::new()
    };

    let sheets_meta = parse_workbook_sheets(&workbook_xml, &rels)?;
    let mut model = WorkbookModel::new();

    for meta in &sheets_meta {
        model.ensure_sheet(&meta.name);
        if let Ok(sheet_xml) = read_zip_xml_string(&mut archive, &meta.path, limits) {
            parse_sheet_cells(&sheet_xml, &meta.name, &shared_strings, &mut model)?;
        }
    }

    Ok(LoadedXlsx {
        sheets_meta,
        model,
        shared_strings,
    })
}

fn parse_workbook_sheets(xml: &str, rels: &HashMap<String, String>) -> Result<Vec<XlsxSheetMeta>> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut sheets = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if e.name().as_ref().ends_with(b"sheet") && !e.name().as_ref().ends_with(b"sheets")
                {
                    let mut name = String::new();
                    let mut sheet_id = String::new();
                    let mut r_id = String::new();
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            b"name" => name = String::from_utf8_lossy(&attr.value).to_string(),
                            b"sheetId" => {
                                sheet_id = String::from_utf8_lossy(&attr.value).to_string()
                            }
                            b"r:id" => r_id = String::from_utf8_lossy(&attr.value).to_string(),
                            _ => {}
                        }
                    }
                    if !name.is_empty() && !r_id.is_empty() {
                        let target = rels.get(&r_id).cloned().unwrap_or_default();
                        let path = if target.starts_with('/') {
                            target.trim_start_matches('/').to_string()
                        } else if target.starts_with("xl/") {
                            target
                        } else {
                            format!("xl/{target}")
                        };
                        sheets.push(XlsxSheetMeta {
                            name,
                            path,
                            sheet_id,
                            r_id,
                        });
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(DocError::Spreadsheet(format!("workbook.xml error: {e}"))),
            _ => {}
        }
        buf.clear();
    }
    Ok(sheets)
}

fn parse_shared_strings(xml: &str) -> Result<Vec<String>> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut items = Vec::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut current = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"si" => {
                    in_si = true;
                    current.clear();
                }
                b"t" if in_si => in_t = true,
                _ => {}
            },
            Ok(Event::Text(t)) if in_t => {
                let decoded = t
                    .unescape()
                    .map_err(|e| DocError::Xml(format!("sharedStrings decode error: {e}")))?;
                current.push_str(&decoded);
            }
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"t" => in_t = false,
                b"si" if in_si => {
                    in_si = false;
                    items.push(std::mem::take(&mut current));
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => return Err(DocError::Xml(format!("sharedStrings error: {e}"))),
            _ => {}
        }
        buf.clear();
    }
    Ok(items)
}

fn parse_sheet_cells(
    xml: &str,
    sheet_name: &str,
    shared_strings: &[String],
    model: &mut WorkbookModel,
) -> Result<()> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();

    let mut cur_addr: Option<CellAddr> = None;
    let mut cur_type = String::new();
    let mut cur_formula: Option<String> = None;
    let mut cur_val = String::new();
    let mut cur_inline = String::new();
    let mut in_f = false;
    let mut in_v = false;
    let mut in_is_t = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"c" => {
                    cur_addr = None;
                    cur_type.clear();
                    cur_formula = None;
                    cur_val.clear();
                    cur_inline.clear();
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            b"r" => {
                                let s = String::from_utf8_lossy(&attr.value);
                                cur_addr = CellAddr::from_a1(&s);
                            }
                            b"t" => {
                                cur_type = String::from_utf8_lossy(&attr.value).to_string();
                            }
                            _ => {}
                        }
                    }
                }
                b"f" if cur_addr.is_some() => {
                    in_f = true;
                    cur_formula = Some(String::new());
                }
                b"v" if cur_addr.is_some() => {
                    in_v = true;
                }
                b"t" if cur_addr.is_some() && cur_type == "inlineStr" => {
                    in_is_t = true;
                }
                _ => {}
            },
            Ok(Event::Text(t)) => {
                let decoded = t
                    .unescape()
                    .map_err(|e| DocError::Xml(format!("sheet text decode error: {e}")))?;
                if in_f {
                    if let Some(ref mut f) = cur_formula {
                        f.push_str(&decoded);
                    }
                } else if in_v {
                    cur_val.push_str(&decoded);
                } else if in_is_t {
                    cur_inline.push_str(&decoded);
                }
            }
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"f" => in_f = false,
                b"v" => in_v = false,
                b"t" => in_is_t = false,
                b"c" => {
                    if let Some(addr) = cur_addr.take() {
                        let value =
                            decode_cell_value(&cur_type, &cur_val, &cur_inline, shared_strings);
                        if let Some(f) = cur_formula.take().filter(|s| !s.trim().is_empty()) {
                            model.set_formula(sheet_name, addr, f, value);
                        } else if !value.is_empty() {
                            model.set_value(sheet_name, addr, value);
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => return Err(DocError::Spreadsheet(format!("sheet XML error: {e}"))),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn decode_cell_value(
    cell_type: &str,
    raw_v: &str,
    inline: &str,
    shared_strings: &[String],
) -> CellValue {
    match cell_type {
        "s" => {
            if let Ok(idx) = raw_v.trim().parse::<usize>() {
                shared_strings
                    .get(idx)
                    .cloned()
                    .map(CellValue::Text)
                    .unwrap_or(CellValue::Empty)
            } else {
                CellValue::Empty
            }
        }
        "str" => CellValue::Text(raw_v.to_string()),
        "inlineStr" => CellValue::Text(inline.to_string()),
        "b" => CellValue::Bool(raw_v.trim() == "1" || raw_v.eq_ignore_ascii_case("true")),
        "e" => FormulaError::parse(raw_v)
            .map(CellValue::Error)
            .unwrap_or(CellValue::Error(FormulaError::Value)),
        _ => {
            if raw_v.trim().is_empty() {
                CellValue::Empty
            } else if let Ok(n) = raw_v.trim().parse::<f64>() {
                CellValue::Number(n)
            } else {
                CellValue::Text(raw_v.to_string())
            }
        }
    }
}

pub fn inspect_xlsx(path: &Path) -> Result<InspectResult> {
    let bytes = fs::read(path)?;
    let mut loaded = load_xlsx_bytes(&bytes)?;
    let eval = loaded.model.evaluate();

    let mut sheets_info = Vec::new();
    let mut outline = Vec::new();
    for meta in &loaded.sheets_meta {
        let cells = loaded.model.sheets.get(&meta.name);
        let cell_count = cells.map(|m| m.len()).unwrap_or(0);
        let formula_count = cells
            .map(|m| m.values().filter(|c| c.formula.is_some()).count())
            .unwrap_or(0);
        let (max_col, max_row) = loaded.model.sheet_bounds(&meta.name);
        let headers = extract_sheet_headers(&loaded.model, &meta.name);
        outline.push(format!(
            "{} ({} cells, {} formulas, headers: [{}])",
            meta.name,
            cell_count,
            formula_count,
            headers.join(", ")
        ));
        sheets_info.push(serde_json::json!({
            "name": meta.name,
            "cells": cell_count,
            "formulas": formula_count,
            "rows": if cell_count == 0 { 0 } else { max_row + 1 },
            "cols": if cell_count == 0 { 0 } else { max_col + 1 },
            "headers": headers,
        }));
    }

    let mut summary = BTreeMap::new();
    summary.insert(
        "sheet_count".into(),
        serde_json::json!(loaded.sheets_meta.len()),
    );
    summary.insert(
        "formula_count".into(),
        serde_json::json!(eval.formula_count),
    );
    summary.insert(
        "formula_errors".into(),
        serde_json::json!(eval.errors.len()),
    );
    summary.insert("cache_drifts".into(), serde_json::json!(eval.drifts.len()));
    summary.insert("cycles".into(), serde_json::json!(eval.cycles.len()));
    summary.insert("sheets".into(), serde_json::Value::Array(sheets_info));

    let mut warnings = Vec::new();
    if !eval.errors.is_empty() {
        warnings.push(format!("{} formula error(s) detected", eval.errors.len()));
    }
    if !eval.drifts.is_empty() {
        warnings.push(format!(
            "{} cell(s) have stale cached values vs recomputed formulas",
            eval.drifts.len()
        ));
    }
    if !eval.cycles.is_empty() {
        warnings.push(format!("{} circular reference cell(s)", eval.cycles.len()));
    }

    Ok(InspectResult {
        path: path.display().to_string(),
        format: DocFormat::Xlsx,
        file_bytes: bytes.len() as u64,
        summary,
        outline,
        warnings,
    })
}

fn extract_sheet_headers(model: &WorkbookModel, sheet: &str) -> Vec<String> {
    let Some(map) = model.sheets.get(sheet) else {
        return Vec::new();
    };
    let mut row0: Vec<(u32, String)> = map
        .iter()
        .filter(|(addr, _)| addr.row == 0)
        .map(|(addr, cell)| (addr.col, cell.value.to_display_string()))
        .collect();
    row0.sort_by_key(|(c, _)| *c);
    row0.into_iter().map(|(_, s)| s).collect()
}

pub fn read_xlsx(path: &Path, opts: &ReadOptions) -> Result<ReadResult> {
    let bytes = fs::read(path)?;
    let loaded = load_xlsx_bytes(&bytes)?;
    let filter: Option<Vec<String>> = opts.sheets.as_deref().map(parse_name_filter);

    let mut md = String::new();
    let mut json_sheets = Vec::new();

    for meta in &loaded.sheets_meta {
        if let Some(ref names) = filter {
            if !names.iter().any(|n| n.eq_ignore_ascii_case(&meta.name)) {
                continue;
            }
        }
        let Some(cells) = loaded.model.sheets.get(&meta.name) else {
            continue;
        };
        md.push_str(&format!("## Sheet: {}\n\n", meta.name));
        if cells.is_empty() {
            md.push_str("*(empty sheet)*\n\n");
            json_sheets.push(serde_json::json!({ "name": meta.name, "rows": [] }));
            continue;
        }

        let (max_col, max_row) = loaded.model.sheet_bounds(&meta.name);
        let max_r = max_row.min(500);
        let max_c = max_col.min(64);
        let mut table_rows: Vec<Vec<String>> = Vec::new();
        let mut json_rows = Vec::new();

        for r in 0..=max_r {
            let mut row_vals = Vec::with_capacity((max_c + 1) as usize);
            let mut jrow = Vec::new();
            let mut any_non_empty = false;
            for c in 0..=max_c {
                let addr = CellAddr::new(c, r);
                if let Some(cell) = cells.get(&addr) {
                    any_non_empty = true;
                    let disp = cell.value.to_display_string();
                    if let Some(ref f) = cell.formula {
                        row_vals.push(format!("{disp} (`={f}`)"));
                    } else {
                        row_vals.push(disp.clone());
                    }
                    jrow.push(serde_json::json!({
                        "cell": addr.to_a1(),
                        "value": cell.value,
                        "formula": cell.formula,
                    }));
                } else {
                    row_vals.push(String::new());
                }
            }
            if any_non_empty {
                table_rows.push(row_vals);
                json_rows.push(jrow);
            }
        }

        md.push_str(&render_markdown_table(&table_rows));
        md.push('\n');
        json_sheets.push(serde_json::json!({ "name": meta.name, "rows": json_rows }));
    }

    let (markdown, truncated, total_chars) =
        truncate_markdown(md.trim_end().to_string(), opts.max_chars);

    Ok(ReadResult {
        path: path.display().to_string(),
        format: DocFormat::Xlsx,
        markdown,
        truncated,
        total_chars,
        data: serde_json::json!({ "sheets": json_sheets }),
    })
}

/// Evaluate all formulas in an XLSX file and return the `EvalReport`.
pub fn eval_xlsx_file(path: &Path) -> Result<EvalReport> {
    let bytes = fs::read(path)?;
    let mut loaded = load_xlsx_bytes(&bytes)?;
    Ok(loaded.model.evaluate())
}

/// Surgically edit an XLSX workbook: update cells/formulas, append rows, add sheets,
/// automatically recalculate all formulas via `formula-engine`, and patch `<f>` & cached `<v>`
/// back into the sheet XML while preserving styles & untouched XML parts.
pub fn edit_xlsx_bytes(bytes: &[u8], spec: &XlsxEditSpec) -> Result<(Vec<u8>, Vec<String>, usize)> {
    let limits = ZipLimits::default();
    let mut loaded = load_xlsx_bytes(bytes)?;
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    validate_zip_archive(&mut archive, limits)?;

    let mut overrides: HashMap<String, Vec<u8>> = HashMap::new();
    let mut changes = Vec::new();
    let mut modified_sheets: HashMap<String, HashMap<CellAddr, (Option<String>, CellValue)>> =
        HashMap::new();

    // 1. Add new sheets if requested
    if !spec.add_sheets.is_empty() {
        let mut wb_xml = read_zip_xml_string(&mut archive, "xl/workbook.xml", limits)?;
        let mut rels_xml = read_zip_xml_string(&mut archive, "xl/_rels/workbook.xml.rels", limits)?;
        let mut ct_xml = read_zip_xml_string(&mut archive, "[Content_Types].xml", limits)?;

        for new_name in &spec.add_sheets {
            if loaded.model.resolve_sheet_name(new_name).is_some() {
                continue;
            }
            let next_num = loaded.sheets_meta.len() + 1;
            let sheet_id = (next_num + 10).to_string();
            let r_id = format!("rIdSheet{next_num}");
            let rel_target = format!("worksheets/sheet{next_num}.xml");
            let full_path = format!("xl/{rel_target}");

            let empty_sheet = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData/></worksheet>"#;
            overrides.insert(full_path.clone(), empty_sheet.as_bytes().to_vec());

            let sheet_tag = format!(
                r#"<sheet name="{}" sheetId="{}" r:id="{}"/>"#,
                xml_escape(new_name),
                sheet_id,
                r_id
            );
            wb_xml = wb_xml.replacen("</sheets>", &format!("{sheet_tag}</sheets>"), 1);

            let rel_tag = format!(
                r#"<Relationship Id="{r_id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="{rel_target}"/>"#
            );
            rels_xml =
                rels_xml.replacen("</Relationships>", &format!("{rel_tag}</Relationships>"), 1);

            let ct_tag = format!(
                r#"<Override PartName="/{full_path}" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#
            );
            ct_xml = ct_xml.replacen("</Types>", &format!("{ct_tag}</Types>"), 1);

            loaded.sheets_meta.push(XlsxSheetMeta {
                name: new_name.clone(),
                path: full_path,
                sheet_id,
                r_id,
            });
            loaded.model.ensure_sheet(new_name);
            changes.push(format!("added sheet '{new_name}'"));
        }

        overrides.insert("xl/workbook.xml".into(), wb_xml.into_bytes());
        overrides.insert("xl/_rels/workbook.xml.rels".into(), rels_xml.into_bytes());
        overrides.insert("[Content_Types].xml".into(), ct_xml.into_bytes());
    }

    let default_sheet = loaded
        .sheets_meta
        .first()
        .map(|s| s.name.clone())
        .ok_or_else(|| DocError::Spreadsheet("workbook contains no sheets".into()))?;

    // 2. Apply explicit cell updates
    for (target, raw_val) in &spec.cell_sets {
        let (sheet_opt, addr) = parse_qualified_cell_ref(target).ok_or_else(|| {
            DocError::InvalidArgument(format!("invalid cell reference '{target}'"))
        })?;
        let sheet_name = match sheet_opt {
            Some(ref s) => loaded
                .model
                .resolve_sheet_name(s)
                .ok_or_else(|| DocError::InvalidArgument(format!("sheet '{s}' not found")))?
                .to_string(),
            None => default_sheet.clone(),
        };

        if let Some(formula) = raw_val.strip_prefix('=') {
            loaded
                .model
                .set_formula(&sheet_name, addr, formula, CellValue::Empty);
            modified_sheets
                .entry(sheet_name.clone())
                .or_default()
                .insert(addr, (Some(formula.to_string()), CellValue::Empty));
            changes.push(format!("{sheet_name}!{} = ={formula}", addr.to_a1()));
        } else {
            let val = parse_literal_value(raw_val);
            loaded.model.set_value(&sheet_name, addr, val.clone());
            modified_sheets
                .entry(sheet_name.clone())
                .or_default()
                .insert(addr, (None, val.clone()));
            changes.push(format!(
                "{sheet_name}!{} = {}",
                addr.to_a1(),
                val.to_display_string()
            ));
        }
    }

    // 3. Apply appended rows
    for (sheet_req, row_vals) in &spec.append_rows {
        let sheet_name = loaded
            .model
            .resolve_sheet_name(sheet_req)
            .ok_or_else(|| DocError::InvalidArgument(format!("sheet '{sheet_req}' not found")))?
            .to_string();
        let next_row = match loaded.model.sheets.get(&sheet_name) {
            Some(m) if !m.is_empty() => m.keys().map(|a| a.row).max().unwrap_or(0) + 1,
            _ => 0,
        };
        for (col, raw) in row_vals.iter().enumerate() {
            let addr = CellAddr::new(col as u32, next_row);
            if let Some(formula) = raw.strip_prefix('=') {
                loaded
                    .model
                    .set_formula(&sheet_name, addr, formula, CellValue::Empty);
                modified_sheets
                    .entry(sheet_name.clone())
                    .or_default()
                    .insert(addr, (Some(formula.to_string()), CellValue::Empty));
            } else {
                let val = parse_literal_value(raw);
                loaded.model.set_value(&sheet_name, addr, val.clone());
                modified_sheets
                    .entry(sheet_name.clone())
                    .or_default()
                    .insert(addr, (None, val));
            }
        }
        changes.push(format!(
            "{sheet_name}: appended row {} ({} cells)",
            next_row + 1,
            row_vals.len()
        ));
    }

    // 4. Recalculate entire workbook DAG with formula-engine
    let eval_report = loaded.model.evaluate();
    for (saddr, computed) in &eval_report.computed {
        let formula = loaded
            .model
            .get_cell(&saddr.sheet, saddr.addr)
            .and_then(|c| c.formula.clone());
        modified_sheets
            .entry(saddr.sheet.clone())
            .or_default()
            .insert(saddr.addr, (formula, computed.clone()));
    }

    // 5. Surgically patch every affected sheet XML
    for meta in &loaded.sheets_meta {
        let Some(cell_updates) = modified_sheets.get(&meta.name) else {
            continue;
        };
        if cell_updates.is_empty() {
            continue;
        }
        let xml = if let Some(existing) = overrides.get(&meta.path) {
            String::from_utf8_lossy(existing).to_string()
        } else {
            read_zip_xml_string(&mut archive, &meta.path, limits)?
        };
        let patched = patch_sheet_xml(&xml, cell_updates)?;
        overrides.insert(meta.path.clone(), patched.into_bytes());
    }

    let out_bytes = repack_zip_with_overrides(bytes, &overrides, limits)?;
    Ok((out_bytes, changes, eval_report.formula_count))
}

pub fn edit_xlsx(path: &Path, output: &Path, spec: &XlsxEditSpec) -> Result<EditReport> {
    let original = fs::read(path)?;
    let (patched, changes, recalc) = edit_xlsx_bytes(&original, spec)?;
    atomic_write_bytes(output, &patched, spec.dry_run, |b| {
        load_xlsx_bytes(b)?;
        Ok(())
    })?;
    Ok(EditReport {
        path: path.display().to_string(),
        output_path: output.display().to_string(),
        format: DocFormat::Xlsx,
        dry_run: spec.dry_run,
        changes,
        formulas_recalculated: recalc,
        verification: None,
    })
}

fn parse_literal_value(s: &str) -> CellValue {
    let t = s.trim();
    if t.is_empty() {
        CellValue::Empty
    } else if let Ok(n) = t.parse::<f64>() {
        CellValue::Number(n)
    } else if t.eq_ignore_ascii_case("TRUE") {
        CellValue::Bool(true)
    } else if t.eq_ignore_ascii_case("FALSE") {
        CellValue::Bool(false)
    } else {
        CellValue::Text(s.to_string())
    }
}

/// Surgically update or insert `<c>` cells inside a worksheet XML `<sheetData>` block,
/// preserving existing cell style (`s="..."`) and untouched rows/cells/formatting.
fn patch_sheet_xml(
    xml: &str,
    updates: &HashMap<CellAddr, (Option<String>, CellValue)>,
) -> Result<String> {
    // Locate existing <c r="..."> spans and <row r="..."> spans
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();

    struct CellSpan {
        addr: CellAddr,
        start: usize,
        end: usize,
        style: Option<String>,
    }
    struct RowSpan {
        end_tag_start: usize,
    }

    let mut cell_spans: HashMap<CellAddr, CellSpan> = HashMap::new();
    let mut row_spans: HashMap<u32, RowSpan> = HashMap::new();
    let mut sheet_data_empty_span: Option<(usize, usize)> = None;
    let mut sheet_data_close_start: Option<usize> = None;

    let mut active_cell: Option<(CellAddr, usize, Option<String>)> = None;
    let mut active_row: Option<u32> = None;

    loop {
        let pos_before = reader.buffer_position() as usize;
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"row" => {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"r" {
                            if let Ok(r1) = String::from_utf8_lossy(&attr.value).parse::<u32>() {
                                if r1 >= 1 {
                                    active_row = Some(r1 - 1);
                                }
                            }
                        }
                    }
                }
                b"c" => {
                    let mut addr = None;
                    let mut style = None;
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            b"r" => {
                                addr = CellAddr::from_a1(&String::from_utf8_lossy(&attr.value));
                            }
                            b"s" => {
                                style = Some(String::from_utf8_lossy(&attr.value).to_string());
                            }
                            _ => {}
                        }
                    }
                    if let Some(a) = addr {
                        active_cell = Some((a, pos_before, style));
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(e)) => match e.name().as_ref() {
                b"sheetData" => {
                    sheet_data_empty_span = Some((pos_before, reader.buffer_position() as usize));
                }
                b"c" => {
                    let mut addr = None;
                    let mut style = None;
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            b"r" => {
                                addr = CellAddr::from_a1(&String::from_utf8_lossy(&attr.value));
                            }
                            b"s" => {
                                style = Some(String::from_utf8_lossy(&attr.value).to_string());
                            }
                            _ => {}
                        }
                    }
                    if let Some(a) = addr {
                        cell_spans.insert(
                            a,
                            CellSpan {
                                addr: a,
                                start: pos_before,
                                end: reader.buffer_position() as usize,
                                style,
                            },
                        );
                    }
                }
                _ => {}
            },
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"c" => {
                    if let Some((addr, start, style)) = active_cell.take() {
                        cell_spans.insert(
                            addr,
                            CellSpan {
                                addr,
                                start,
                                end: reader.buffer_position() as usize,
                                style,
                            },
                        );
                    }
                }
                b"row" => {
                    if let Some(r) = active_row.take() {
                        row_spans.insert(
                            r,
                            RowSpan {
                                end_tag_start: pos_before,
                            },
                        );
                    }
                }
                b"sheetData" => {
                    sheet_data_close_start = Some(pos_before);
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => return Err(DocError::Spreadsheet(format!("sheet patch error: {e}"))),
            _ => {}
        }
        buf.clear();
    }

    type PendingCell<'a> = (CellAddr, &'a Option<String>, &'a CellValue);
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut missing_by_row: BTreeMap<u32, Vec<PendingCell<'_>>> = BTreeMap::new();

    for (&addr, (formula, value)) in updates {
        if let Some(span) = cell_spans.get(&addr) {
            let new_xml =
                build_cell_xml(span.addr, span.style.as_deref(), formula.as_deref(), value);
            edits.push((span.start, span.end, new_xml));
        } else {
            missing_by_row
                .entry(addr.row)
                .or_default()
                .push((addr, formula, value));
        }
    }

    let mut new_rows_xml = String::new();
    for (row, mut cells) in missing_by_row {
        cells.sort_by_key(|(a, _, _)| a.col);
        if let Some(rspan) = row_spans.get(&row) {
            let mut insert = String::new();
            for (addr, formula, val) in cells {
                insert.push_str(&build_cell_xml(addr, None, formula.as_deref(), val));
            }
            edits.push((rspan.end_tag_start, rspan.end_tag_start, insert));
        } else {
            new_rows_xml.push_str(&format!(r#"<row r="{}">"#, row + 1));
            for (addr, formula, val) in cells {
                new_rows_xml.push_str(&build_cell_xml(addr, None, formula.as_deref(), val));
            }
            new_rows_xml.push_str("</row>");
        }
    }

    if !new_rows_xml.is_empty() {
        if let Some((s, e)) = sheet_data_empty_span {
            edits.push((s, e, format!("<sheetData>{new_rows_xml}</sheetData>")));
        } else if let Some(close_pos) = sheet_data_close_start {
            edits.push((close_pos, close_pos, new_rows_xml));
        }
    }

    edits.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut out = xml.to_string();
    for (start, end, repl) in edits {
        out.replace_range(start..end, &repl);
    }
    Ok(out)
}

fn build_cell_xml(
    addr: CellAddr,
    style: Option<&str>,
    formula: Option<&str>,
    value: &CellValue,
) -> String {
    let r = addr.to_a1();
    let s_attr = style
        .map(|s| format!(r#" s="{}""#, xml_escape(s)))
        .unwrap_or_default();

    if let Some(f) = formula {
        let f_esc = xml_escape(f);
        match value {
            CellValue::Number(n) => {
                format!(r#"<c r="{r}"{s_attr}><f>{f_esc}</f><v>{n}</v></c>"#)
            }
            CellValue::Text(t) => {
                format!(
                    r#"<c r="{r}"{s_attr} t="str"><f>{f_esc}</f><v>{}</v></c>"#,
                    xml_escape(t)
                )
            }
            CellValue::Bool(b) => {
                let bv = if *b { "1" } else { "0" };
                format!(r#"<c r="{r}"{s_attr} t="b"><f>{f_esc}</f><v>{bv}</v></c>"#)
            }
            CellValue::Error(e) => {
                format!(
                    r#"<c r="{r}"{s_attr} t="e"><f>{f_esc}</f><v>{}</v></c>"#,
                    xml_escape(e.as_str())
                )
            }
            CellValue::Empty => format!(r#"<c r="{r}"{s_attr}><f>{f_esc}</f></c>"#),
        }
    } else {
        match value {
            CellValue::Number(n) => format!(r#"<c r="{r}"{s_attr}><v>{n}</v></c>"#),
            CellValue::Text(t) => format!(
                r#"<c r="{r}"{s_attr} t="inlineStr"><is><t xml:space="preserve">{}</t></is></c>"#,
                xml_escape(t)
            ),
            CellValue::Bool(b) => {
                let bv = if *b { "1" } else { "0" };
                format!(r#"<c r="{r}"{s_attr} t="b"><v>{bv}</v></c>"#)
            }
            CellValue::Error(e) => format!(
                r#"<c r="{r}"{s_attr} t="e"><v>{}</v></c>"#,
                xml_escape(e.as_str())
            ),
            CellValue::Empty => format!(r#"<c r="{r}"{s_attr}/>"#),
        }
    }
}

/// JSON schema for `create_xlsx_from_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSheetSpec {
    pub name: String,
    pub rows: Vec<Vec<serde_json::Value>>,
}

/// Create a clean XLSX workbook from structured sheet specs, automatically evaluating formulas
/// and populating cached results so Excel/LibreOffice/agents all see up-to-date values.
pub fn create_xlsx_from_specs(output: &Path, sheets: &[CreateSheetSpec]) -> Result<()> {
    let mut wb = Workbook::new();
    let mut model = WorkbookModel::new();

    for spec in sheets {
        model.ensure_sheet(&spec.name);
        for (r, row) in spec.rows.iter().enumerate() {
            for (c, val) in row.iter().enumerate() {
                let addr = CellAddr::new(c as u32, r as u32);
                match val {
                    serde_json::Value::Number(n) => {
                        if let Some(f) = n.as_f64() {
                            model.set_value(&spec.name, addr, CellValue::Number(f));
                        }
                    }
                    serde_json::Value::Bool(b) => {
                        model.set_value(&spec.name, addr, CellValue::Bool(*b));
                    }
                    serde_json::Value::String(s) => {
                        if let Some(formula) = s.strip_prefix('=') {
                            model.set_formula(&spec.name, addr, formula, CellValue::Empty);
                        } else {
                            model.set_value(&spec.name, addr, CellValue::Text(s.clone()));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    model.evaluate();

    for spec in sheets {
        let ws = wb.add_worksheet();
        ws.set_name(&spec.name)
            .map_err(|e| DocError::Spreadsheet(e.to_string()))?;
        for (r, row) in spec.rows.iter().enumerate() {
            for (c, val) in row.iter().enumerate() {
                let row_u32 = r as u32;
                let col_u16 = c as u16;
                let addr = CellAddr::new(c as u32, row_u32);
                match val {
                    serde_json::Value::Number(n) => {
                        if let Some(f) = n.as_f64() {
                            ws.write_number(row_u32, col_u16, f)
                                .map_err(|e| DocError::Spreadsheet(e.to_string()))?;
                        }
                    }
                    serde_json::Value::Bool(b) => {
                        ws.write_boolean(row_u32, col_u16, *b)
                            .map_err(|e| DocError::Spreadsheet(e.to_string()))?;
                    }
                    serde_json::Value::String(s) => {
                        if s.starts_with('=') {
                            let mut formula = rust_xlsxwriter::Formula::new(s);
                            if let Some(cell) = model.get_cell(&spec.name, addr) {
                                formula = formula.set_result(cell.value.to_display_string());
                            }
                            ws.write_formula(row_u32, col_u16, formula)
                                .map_err(|e| DocError::Spreadsheet(e.to_string()))?;
                        } else {
                            ws.write_string(row_u32, col_u16, s)
                                .map_err(|e| DocError::Spreadsheet(e.to_string()))?;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    let bytes = wb
        .save_to_buffer()
        .map_err(|e| DocError::Spreadsheet(e.to_string()))?;
    atomic_write_bytes(output, &bytes, false, |b| {
        load_xlsx_bytes(b)?;
        Ok(())
    })
}

/// Create a clean XLSX workbook from a CSV file.
pub fn create_xlsx_from_csv(csv_path: &Path, output: &Path, sheet_name: &str) -> Result<()> {
    let raw = fs::read_to_string(csv_path)?;
    let mut rows = Vec::new();
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let fields = parse_csv_line(line);
        let jrow: Vec<serde_json::Value> = fields
            .into_iter()
            .map(|f| {
                let t = f.trim();
                if t.starts_with('=') {
                    serde_json::Value::String(t.to_string())
                } else if let Ok(n) = t.parse::<f64>() {
                    serde_json::json!(n)
                } else if t.eq_ignore_ascii_case("true") {
                    serde_json::Value::Bool(true)
                } else if t.eq_ignore_ascii_case("false") {
                    serde_json::Value::Bool(false)
                } else {
                    serde_json::Value::String(f)
                }
            })
            .collect();
        rows.push(jrow);
    }
    create_xlsx_from_specs(
        output,
        &[CreateSheetSpec {
            name: sheet_name.to_string(),
            rows,
        }],
    )
}

fn parse_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ',' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    fields.push(cur);
    fields
}
