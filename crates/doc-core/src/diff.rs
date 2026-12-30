use crate::docx::parse_docx_bytes;
use crate::error::{DocError, Result};
use crate::model::DocFormat;
use crate::pdf::parse_pdf_bytes;
use crate::pptx::parse_pptx_bytes;
use crate::xlsx::load_xlsx_bytes;
use serde::{Deserialize, Serialize};
use similar::{ChangeTag, TextDiff};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffChangeKind {
    Added,
    Removed,
    Modified,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffItem {
    pub location: String,
    pub kind: DiffChangeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffReport {
    pub left: String,
    pub right: String,
    pub format: DocFormat,
    pub identical: bool,
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    pub items: Vec<DiffItem>,
    pub unified_text: String,
}

pub fn diff_documents(left: &Path, right: &Path) -> Result<DiffReport> {
    let fmt_l = DocFormat::from_path(left)?;
    let fmt_r = DocFormat::from_path(right)?;
    if fmt_l != fmt_r {
        return Err(DocError::InvalidArgument(format!(
            "cannot diff different formats: {} vs {}",
            fmt_l.as_str(),
            fmt_r.as_str()
        )));
    }
    let bytes_l = fs::read(left)?;
    let bytes_r = fs::read(right)?;
    diff_bytes(
        fmt_l,
        &left.display().to_string(),
        &bytes_l,
        &right.display().to_string(),
        &bytes_r,
    )
}

pub fn diff_bytes(
    format: DocFormat,
    left_label: &str,
    left_bytes: &[u8],
    right_label: &str,
    right_bytes: &[u8],
) -> Result<DiffReport> {
    let (items, unified_text) = match format {
        DocFormat::Xlsx => diff_xlsx_bytes(left_bytes, right_bytes)?,
        DocFormat::Docx => diff_docx_bytes(left_bytes, right_bytes)?,
        DocFormat::Pptx => diff_pptx_bytes(left_bytes, right_bytes)?,
        DocFormat::Pdf => diff_pdf_bytes(left_bytes, right_bytes)?,
    };

    let added = items
        .iter()
        .filter(|i| i.kind == DiffChangeKind::Added)
        .count();
    let removed = items
        .iter()
        .filter(|i| i.kind == DiffChangeKind::Removed)
        .count();
    let modified = items
        .iter()
        .filter(|i| i.kind == DiffChangeKind::Modified)
        .count();

    Ok(DiffReport {
        left: left_label.to_string(),
        right: right_label.to_string(),
        format,
        identical: items.is_empty(),
        added,
        removed,
        modified,
        items,
        unified_text,
    })
}

fn diff_xlsx_bytes(left: &[u8], right: &[u8]) -> Result<(Vec<DiffItem>, String)> {
    let l = load_xlsx_bytes(left)?;
    let r = load_xlsx_bytes(right)?;

    let mut all_sheets: Vec<String> = Vec::new();
    for s in &l.model.sheet_order {
        if !all_sheets.contains(s) {
            all_sheets.push(s.clone());
        }
    }
    for s in &r.model.sheet_order {
        if !all_sheets.contains(s) {
            all_sheets.push(s.clone());
        }
    }

    let mut items = Vec::new();
    let mut unified = String::new();

    for sheet in all_sheets {
        let map_l = l.model.sheets.get(&sheet);
        let map_r = r.model.sheets.get(&sheet);
        match (map_l, map_r) {
            (None, Some(mr)) => {
                items.push(DiffItem {
                    location: sheet.clone(),
                    kind: DiffChangeKind::Added,
                    before: None,
                    after: Some(format!("{} cell(s)", mr.len())),
                    detail: Some("Worksheet added".into()),
                });
                unified.push_str(&format!("+ [Sheet Added] {sheet} ({} cells)\n", mr.len()));
            }
            (Some(ml), None) => {
                items.push(DiffItem {
                    location: sheet.clone(),
                    kind: DiffChangeKind::Removed,
                    before: Some(format!("{} cell(s)", ml.len())),
                    after: None,
                    detail: Some("Worksheet removed".into()),
                });
                unified.push_str(&format!("- [Sheet Removed] {sheet} ({} cells)\n", ml.len()));
            }
            (Some(ml), Some(mr)) => {
                let mut addrs = BTreeSet::new();
                addrs.extend(ml.keys().copied());
                addrs.extend(mr.keys().copied());
                for addr in addrs {
                    let loc = format!("{sheet}!{}", addr.to_a1());
                    match (ml.get(&addr), mr.get(&addr)) {
                        (None, Some(cr)) => {
                            let after = format_xlsx_cell(cr);
                            items.push(DiffItem {
                                location: loc.clone(),
                                kind: DiffChangeKind::Added,
                                before: None,
                                after: Some(after.clone()),
                                detail: None,
                            });
                            unified.push_str(&format!("+ {loc}: {after}\n"));
                        }
                        (Some(cl), None) => {
                            let before = format_xlsx_cell(cl);
                            items.push(DiffItem {
                                location: loc.clone(),
                                kind: DiffChangeKind::Removed,
                                before: Some(before.clone()),
                                after: None,
                                detail: None,
                            });
                            unified.push_str(&format!("- {loc}: {before}\n"));
                        }
                        (Some(cl), Some(cr)) => {
                            let val_same = cl.value.approx_eq(&cr.value, 1e-9);
                            let formula_same = cl.formula == cr.formula;
                            if !val_same || !formula_same {
                                let before = format_xlsx_cell(cl);
                                let after = format_xlsx_cell(cr);
                                let detail = match (val_same, formula_same) {
                                    (false, false) => "value & formula changed",
                                    (false, true) => "value changed",
                                    (true, false) => "formula changed",
                                    _ => "",
                                };
                                items.push(DiffItem {
                                    location: loc.clone(),
                                    kind: DiffChangeKind::Modified,
                                    before: Some(before.clone()),
                                    after: Some(after.clone()),
                                    detail: Some(detail.into()),
                                });
                                unified.push_str(&format!("- {loc}: {before}\n+ {loc}: {after}\n"));
                            }
                        }
                        (None, None) => {}
                    }
                }
            }
            (None, None) => {}
        }
    }

    Ok((items, unified.trim_end().to_string()))
}

fn format_xlsx_cell(cell: &formula_engine::SheetCell) -> String {
    let val = cell.value.to_display_string();
    match &cell.formula {
        Some(f) => format!("{val} [={f}]"),
        None => val,
    }
}

fn diff_docx_bytes(left: &[u8], right: &[u8]) -> Result<(Vec<DiffItem>, String)> {
    let l = parse_docx_bytes(left)?;
    let r = parse_docx_bytes(right)?;
    let mut items = Vec::new();
    let mut unified = String::new();

    // Paragraph-level semantic diff via `similar`
    let lp: Vec<&str> = l.paragraphs.iter().map(|p| p.text.as_str()).collect();
    let rp: Vec<&str> = r.paragraphs.iter().map(|p| p.text.as_str()).collect();
    let text_diff = TextDiff::from_slices(&lp, &rp);

    let mut pending_del: Vec<(usize, String)> = Vec::new();
    let mut p_idx_l = 0usize;
    let mut p_idx_r = 0usize;

    for change in text_diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Equal => {
                flush_pending_dels(&mut pending_del, &mut items, &mut unified);
                p_idx_l += 1;
                p_idx_r += 1;
            }
            ChangeTag::Delete => {
                p_idx_l += 1;
                pending_del.push((p_idx_l, (*change.value()).to_string()));
            }
            ChangeTag::Insert => {
                p_idx_r += 1;
                let inserted = (*change.value()).to_string();
                if let Some((del_idx, del_text)) = pending_del.first().cloned() {
                    pending_del.remove(0);
                    let loc = format!("Paragraph {del_idx}");
                    items.push(DiffItem {
                        location: loc.clone(),
                        kind: DiffChangeKind::Modified,
                        before: Some(del_text.clone()),
                        after: Some(inserted.clone()),
                        detail: None,
                    });
                    unified.push_str(&format!("- [{loc}] {del_text}\n+ [{loc}] {inserted}\n"));
                } else {
                    let loc = format!("Paragraph {p_idx_r}");
                    items.push(DiffItem {
                        location: loc.clone(),
                        kind: DiffChangeKind::Added,
                        before: None,
                        after: Some(inserted.clone()),
                        detail: None,
                    });
                    unified.push_str(&format!("+ [{loc}] {inserted}\n"));
                }
            }
        }
    }
    flush_pending_dels(&mut pending_del, &mut items, &mut unified);

    // Table cell-by-cell diff
    let max_tables = l.tables.len().max(r.tables.len());
    for ti in 0..max_tables {
        let rows_l = l.tables.get(ti).map(|t| t.rows.as_slice()).unwrap_or(&[]);
        let rows_r = r.tables.get(ti).map(|t| t.rows.as_slice()).unwrap_or(&[]);
        let max_rows = rows_l.len().max(rows_r.len());
        for ri in 0..max_rows {
            let cols_l = rows_l.get(ri).map(Vec::as_slice).unwrap_or(&[]);
            let cols_r = rows_r.get(ri).map(Vec::as_slice).unwrap_or(&[]);
            let max_cols = cols_l.len().max(cols_r.len());
            for ci in 0..max_cols {
                let cl = cols_l.get(ci).map(String::as_str);
                let cr = cols_r.get(ci).map(String::as_str);
                if cl != cr {
                    let loc = format!("Table {}, Row {}, Col {}", ti + 1, ri + 1, ci + 1);
                    let kind = match (cl, cr) {
                        (None, Some(_)) => DiffChangeKind::Added,
                        (Some(_), None) => DiffChangeKind::Removed,
                        _ => DiffChangeKind::Modified,
                    };
                    items.push(DiffItem {
                        location: loc.clone(),
                        kind,
                        before: cl.map(str::to_string),
                        after: cr.map(str::to_string),
                        detail: None,
                    });
                    if let Some(b) = cl {
                        unified.push_str(&format!("- [{loc}] {b}\n"));
                    }
                    if let Some(a) = cr {
                        unified.push_str(&format!("+ [{loc}] {a}\n"));
                    }
                }
            }
        }
    }

    // Header/Footer diff
    diff_named_pairs("Header", &l.headers, &r.headers, &mut items, &mut unified);
    diff_named_pairs("Footer", &l.footers, &r.footers, &mut items, &mut unified);

    Ok((items, unified.trim_end().to_string()))
}

fn flush_pending_dels(
    pending: &mut Vec<(usize, String)>,
    items: &mut Vec<DiffItem>,
    unified: &mut String,
) {
    for (idx, text) in pending.drain(..) {
        let loc = format!("Paragraph {idx}");
        items.push(DiffItem {
            location: loc.clone(),
            kind: DiffChangeKind::Removed,
            before: Some(text.clone()),
            after: None,
            detail: None,
        });
        unified.push_str(&format!("- [{loc}] {text}\n"));
    }
}

fn diff_named_pairs(
    kind_label: &str,
    left: &[(String, String)],
    right: &[(String, String)],
    items: &mut Vec<DiffItem>,
    unified: &mut String,
) {
    let max = left.len().max(right.len());
    for i in 0..max {
        let lv = left.get(i).map(|(_, t)| t.as_str());
        let rv = right.get(i).map(|(_, t)| t.as_str());
        if lv != rv {
            let loc = format!("{kind_label} {}", i + 1);
            let kind = match (lv, rv) {
                (None, Some(_)) => DiffChangeKind::Added,
                (Some(_), None) => DiffChangeKind::Removed,
                _ => DiffChangeKind::Modified,
            };
            items.push(DiffItem {
                location: loc.clone(),
                kind,
                before: lv.map(str::to_string),
                after: rv.map(str::to_string),
                detail: None,
            });
            if let Some(b) = lv {
                unified.push_str(&format!("- [{loc}] {b}\n"));
            }
            if let Some(a) = rv {
                unified.push_str(&format!("+ [{loc}] {a}\n"));
            }
        }
    }
}

fn diff_pptx_bytes(left: &[u8], right: &[u8]) -> Result<(Vec<DiffItem>, String)> {
    let l = parse_pptx_bytes(left)?;
    let r = parse_pptx_bytes(right)?;
    let mut items = Vec::new();
    let mut unified = String::new();

    let max_slides = l.slides.len().max(r.slides.len());
    for idx in 0..max_slides {
        let snum = idx + 1;
        match (l.slides.get(idx), r.slides.get(idx)) {
            (None, Some(sr)) => {
                let loc = format!("Slide {snum}");
                items.push(DiffItem {
                    location: loc.clone(),
                    kind: DiffChangeKind::Added,
                    before: None,
                    after: sr.title.clone(),
                    detail: Some("Slide added".into()),
                });
                unified.push_str(&format!(
                    "+ [{loc}] Added: {}\n",
                    sr.title.as_deref().unwrap_or("(untitled)")
                ));
            }
            (Some(sl), None) => {
                let loc = format!("Slide {snum}");
                items.push(DiffItem {
                    location: loc.clone(),
                    kind: DiffChangeKind::Removed,
                    before: sl.title.clone(),
                    after: None,
                    detail: Some("Slide removed".into()),
                });
                unified.push_str(&format!(
                    "- [{loc}] Removed: {}\n",
                    sl.title.as_deref().unwrap_or("(untitled)")
                ));
            }
            (Some(sl), Some(sr)) => {
                let max_shapes = sl.shapes.len().max(sr.shapes.len());
                for si in 0..max_shapes {
                    let a = sl.shapes.get(si);
                    let b = sr.shapes.get(si);
                    let ta = a.map(|s| s.full_text());
                    let tb = b.map(|s| s.full_text());
                    if ta != tb {
                        let name = b.or(a).map(|s| s.name.as_str()).unwrap_or("Shape");
                        let loc = format!("Slide {snum} / {name}");
                        let kind = match (&ta, &tb) {
                            (None, Some(_)) => DiffChangeKind::Added,
                            (Some(_), None) => DiffChangeKind::Removed,
                            _ => DiffChangeKind::Modified,
                        };
                        items.push(DiffItem {
                            location: loc.clone(),
                            kind,
                            before: ta.clone(),
                            after: tb.clone(),
                            detail: None,
                        });
                        if let Some(before) = ta {
                            unified.push_str(&format!("- [{loc}] {before}\n"));
                        }
                        if let Some(after) = tb {
                            unified.push_str(&format!("+ [{loc}] {after}\n"));
                        }
                    }
                }

                if sl.notes != sr.notes {
                    let loc = format!("Slide {snum} / Notes");
                    let kind = match (&sl.notes, &sr.notes) {
                        (None, Some(_)) => DiffChangeKind::Added,
                        (Some(_), None) => DiffChangeKind::Removed,
                        _ => DiffChangeKind::Modified,
                    };
                    items.push(DiffItem {
                        location: loc.clone(),
                        kind,
                        before: sl.notes.clone(),
                        after: sr.notes.clone(),
                        detail: None,
                    });
                    if let Some(ref before) = sl.notes {
                        unified.push_str(&format!("- [{loc}] {before}\n"));
                    }
                    if let Some(ref after) = sr.notes {
                        unified.push_str(&format!("+ [{loc}] {after}\n"));
                    }
                }
            }
            (None, None) => {}
        }
    }

    Ok((items, unified.trim_end().to_string()))
}

fn diff_pdf_bytes(left: &[u8], right: &[u8]) -> Result<(Vec<DiffItem>, String)> {
    let l = parse_pdf_bytes(left)?;
    let r = parse_pdf_bytes(right)?;
    let mut items = Vec::new();
    let mut unified = String::new();

    if l.page_count != r.page_count {
        items.push(DiffItem {
            location: "Document / Pages".into(),
            kind: DiffChangeKind::Modified,
            before: Some(l.page_count.to_string()),
            after: Some(r.page_count.to_string()),
            detail: Some("Page count changed".into()),
        });
        unified.push_str(&format!(
            "- [Pages] {}\n+ [Pages] {}\n",
            l.page_count, r.page_count
        ));
    }

    let mut meta_keys: BTreeSet<&String> = BTreeSet::new();
    meta_keys.extend(l.metadata.keys());
    meta_keys.extend(r.metadata.keys());
    for k in meta_keys {
        let lv = l.metadata.get(k);
        let rv = r.metadata.get(k);
        if lv != rv {
            let loc = format!("Metadata / {k}");
            let kind = match (lv, rv) {
                (None, Some(_)) => DiffChangeKind::Added,
                (Some(_), None) => DiffChangeKind::Removed,
                _ => DiffChangeKind::Modified,
            };
            items.push(DiffItem {
                location: loc.clone(),
                kind,
                before: lv.cloned(),
                after: rv.cloned(),
                detail: None,
            });
            if let Some(b) = lv {
                unified.push_str(&format!("- [{loc}] {b}\n"));
            }
            if let Some(a) = rv {
                unified.push_str(&format!("+ [{loc}] {a}\n"));
            }
        }
    }

    let max_pages = l.pages.len().max(r.pages.len());
    for i in 0..max_pages {
        let pnum = i + 1;
        let lt = l.pages.get(i).map(|p| p.text.as_str()).unwrap_or("");
        let rt = r.pages.get(i).map(|p| p.text.as_str()).unwrap_or("");
        if lt != rt {
            let loc = format!("Page {pnum}");
            let kind = match (l.pages.get(i), r.pages.get(i)) {
                (None, Some(_)) => DiffChangeKind::Added,
                (Some(_), None) => DiffChangeKind::Removed,
                _ => DiffChangeKind::Modified,
            };
            items.push(DiffItem {
                location: loc.clone(),
                kind,
                before: if lt.is_empty() {
                    None
                } else {
                    Some(lt.to_string())
                },
                after: if rt.is_empty() {
                    None
                } else {
                    Some(rt.to_string())
                },
                detail: None,
            });
            let line_diff = TextDiff::from_lines(lt, rt);
            unified.push_str(&format!("@@ {loc} @@\n"));
            for ch in line_diff.iter_all_changes() {
                let sign = match ch.tag() {
                    ChangeTag::Delete => "-",
                    ChangeTag::Insert => "+",
                    ChangeTag::Equal => " ",
                };
                if ch.tag() != ChangeTag::Equal {
                    unified.push_str(&format!("{sign} {}", ch.value().trim_end()));
                    unified.push('\n');
                }
            }
        }
    }

    Ok((items, unified.trim_end().to_string()))
}

pub fn render_diff_terminal(report: &DiffReport, use_color: bool) -> String {
    let (red, green, cyan, dim, reset) = if use_color {
        ("\x1b[31m", "\x1b[32m", "\x1b[36m", "\x1b[2m", "\x1b[0m")
    } else {
        ("", "", "", "", "")
    };

    if report.identical {
        return format!(
            "{green}IDENTICAL{reset} {} == {} [{}]",
            report.left,
            report.right,
            report.format.as_str().to_uppercase()
        );
    }

    let mut out = format!(
        "{cyan}DIFF{reset} {} -> {} [{}] (+{} / -{} / ~{})\n",
        report.left,
        report.right,
        report.format.as_str().to_uppercase(),
        report.added,
        report.removed,
        report.modified
    );
    for item in &report.items {
        let note = item
            .detail
            .as_deref()
            .map(|d| format!(" {dim}({d}){reset}"))
            .unwrap_or_default();
        out.push_str(&format!("  {cyan}{}{reset}{note}\n", item.location));
        if let Some(ref before) = item.before {
            out.push_str(&format!("    {red}- {before}{reset}\n"));
        }
        if let Some(ref after) = item.after {
            out.push_str(&format!("    {green}+ {after}{reset}\n"));
        }
    }
    out.trim_end().to_string()
}

pub fn render_diff_markdown(report: &DiffReport) -> String {
    if report.identical {
        return format!(
            "**No semantic differences** between `{}` and `{}` (`{}`).",
            report.left,
            report.right,
            report.format.as_str()
        );
    }

    let mut out = format!(
        "## Semantic Diff (`{}`)\n\n- **Before:** `{}`\n- **After:** `{}`\n- **Summary:** +{} added, -{} removed, ~{} modified\n\n| Location | Change | Before | After |\n| --- | --- | --- | --- |\n",
        report.format.as_str().to_uppercase(),
        report.left,
        report.right,
        report.added,
        report.removed,
        report.modified
    );

    for item in &report.items {
        let kind = match item.kind {
            DiffChangeKind::Added => "Added",
            DiffChangeKind::Removed => "Removed",
            DiffChangeKind::Modified => "Modified",
        };
        let b = item
            .before
            .as_deref()
            .unwrap_or("—")
            .replace('|', "\\|")
            .replace('\n', " ");
        let a = item
            .after
            .as_deref()
            .unwrap_or("—")
            .replace('|', "\\|")
            .replace('\n', " ");
        out.push_str(&format!(
            "| `{}` | {} | {} | {} |\n",
            item.location, kind, b, a
        ));
    }

    if !report.unified_text.is_empty() {
        out.push_str("\n```diff\n");
        out.push_str(&report.unified_text);
        out.push_str("\n```\n");
    }

    out.trim_end().to_string()
}
