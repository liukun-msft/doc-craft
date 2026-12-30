use crate::docx::parse_docx_bytes;
use crate::error::Result;
use crate::model::DocFormat;
use crate::pdf::parse_pdf_bytes;
use crate::pptx::{normalize_ooxml_path, parse_pptx_bytes, PptxShape};
use crate::xlsx::load_xlsx_bytes;
use crate::xml_patch::find_placeholders;
use formula_engine::{CellAddr, CellValue, FormulaError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    pub fn as_str(&self) -> &'static str {
        match self {
            Severity::Error => "ERROR",
            Severity::Warning => "WARN",
            Severity::Info => "INFO",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub rule: String,
    pub severity: Severity,
    pub location: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    pub path: String,
    pub format: DocFormat,
    pub passed: bool,
    pub error_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
    pub diagnostics: Vec<Diagnostic>,
}

impl VerifyReport {
    fn from_diagnostics(path: String, format: DocFormat, diagnostics: Vec<Diagnostic>) -> Self {
        let error_count = diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count();
        let warning_count = diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count();
        let info_count = diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Info)
            .count();
        Self {
            path,
            format,
            passed: error_count == 0,
            error_count,
            warning_count,
            info_count,
            diagnostics,
        }
    }

    /// Return identifiers of Error-level diagnostics so `edit --strict` can detect newly introduced errors.
    pub fn error_keys(&self) -> HashSet<(String, String)> {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .map(|d| (d.rule.clone(), d.location.clone()))
            .collect()
    }

    /// Count errors in `self` that did not exist in `baseline`.
    pub fn new_errors_compared_to(&self, baseline: &VerifyReport) -> Vec<&Diagnostic> {
        let before = baseline.error_keys();
        self.diagnostics
            .iter()
            .filter(|d| {
                d.severity == Severity::Error
                    && !before.contains(&(d.rule.clone(), d.location.clone()))
            })
            .collect()
    }
}

pub fn verify_document(path: &Path) -> Result<VerifyReport> {
    let format = DocFormat::from_path(path)?;
    let bytes = fs::read(path)?;
    verify_bytes(format, &path.display().to_string(), &bytes)
}

pub fn verify_bytes(format: DocFormat, label: &str, bytes: &[u8]) -> Result<VerifyReport> {
    let diags = match format {
        DocFormat::Xlsx => lint_xlsx_bytes(bytes)?,
        DocFormat::Pptx => lint_pptx_bytes(bytes)?,
        DocFormat::Docx => lint_docx_bytes(bytes)?,
        DocFormat::Pdf => lint_pdf_bytes(bytes),
    };
    Ok(VerifyReport::from_diagnostics(
        label.to_string(),
        format,
        diags,
    ))
}

fn lint_xlsx_bytes(bytes: &[u8]) -> Result<Vec<Diagnostic>> {
    let mut loaded = load_xlsx_bytes(bytes)?;
    let mut diags = Vec::new();

    // Check empty sheets & formula column consistency BEFORE overwriting values
    for meta in &loaded.sheets_meta {
        let Some(cells) = loaded.model.sheets.get(&meta.name) else {
            continue;
        };
        if cells.is_empty() {
            diags.push(Diagnostic {
                rule: "xlsx/empty-sheet".into(),
                severity: Severity::Warning,
                location: meta.name.clone(),
                message: format!("Worksheet '{}' contains no cells", meta.name),
                suggestion: Some("Remove unused empty sheet or populate expected data.".into()),
            });
            continue;
        }

        // Detect hardcoded numbers inside a formula column (excluding header row 0)
        let mut col_formulas: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        let mut col_hardcoded_nums: BTreeMap<u32, Vec<(u32, f64)>> = BTreeMap::new();

        for (&addr, cell) in cells {
            if addr.row == 0 {
                continue;
            }
            if cell.formula.is_some() {
                col_formulas.entry(addr.col).or_default().push(addr.row);
            } else if let CellValue::Number(n) = cell.value {
                col_hardcoded_nums
                    .entry(addr.col)
                    .or_default()
                    .push((addr.row, n));
            }
        }

        for (col, formula_rows) in &col_formulas {
            if formula_rows.len() >= 2 {
                if let Some(hardcoded) = col_hardcoded_nums.get(col) {
                    let min_f = *formula_rows.iter().min().unwrap_or(&1);
                    let max_f = *formula_rows.iter().max().unwrap_or(&1);
                    for &(row, val) in hardcoded {
                        // Flag hardcoded values within or directly adjacent to the formula column span
                        if row >= min_f.saturating_sub(1) && row <= max_f + 1 {
                            let coord =
                                format!("{}!{}", meta.name, CellAddr::new(*col, row).to_a1());
                            diags.push(Diagnostic {
                                rule: "xlsx/formula-inconsistency".into(),
                                severity: Severity::Warning,
                                location: coord,
                                message: format!(
                                    "Hardcoded number ({val}) inside a formula column ({} formula rows in column {})",
                                    formula_rows.len(),
                                    formula_engine::format_col(*col)
                                ),
                                suggestion: Some(
                                    "Replace hardcoded override with the column's formula pattern to avoid silent calculation drift.".into(),
                                ),
                            });
                        }
                    }
                }
            }
        }
    }

    // Run full formula-engine DAG evaluation
    let eval = loaded.model.evaluate();

    for cnode in &eval.cycles {
        diags.push(Diagnostic {
            rule: "xlsx/circular-reference".into(),
            severity: Severity::Error,
            location: cnode.format_ref(),
            message: format!(
                "Circular dependency detected at {} (#CYCLE!)",
                cnode.format_ref()
            ),
            suggestion: Some(
                "Break the cyclic reference chain between dependent formula cells.".into(),
            ),
        });
    }

    let cycle_set: HashSet<_> = eval.cycles.iter().collect();
    for err in &eval.errors {
        if err.error == FormulaError::Cycle && cycle_set.contains(&err.cell) {
            continue;
        }
        let suggestion = match err.error {
            FormulaError::Div0 => {
                "Ensure denominator is non-zero or guard with IFERROR(..., 0).".to_string()
            }
            FormulaError::Ref => {
                "Verify referenced sheet name and cell coordinates exist.".to_string()
            }
            FormulaError::Name => "Check function spelling or unsupported named range.".to_string(),
            FormulaError::Na => {
                "Verify lookup key exists in lookup range or wrap with IFNA/XLOOKUP default."
                    .to_string()
            }
            _ => "Inspect formula operands and data types.".to_string(),
        };
        diags.push(Diagnostic {
            rule: "xlsx/formula-error".into(),
            severity: Severity::Error,
            location: err.cell.format_ref(),
            message: format!(
                "Formula `={}` evaluates to {}",
                err.formula,
                err.error.as_str()
            ),
            suggestion: Some(suggestion),
        });
    }

    for drift in &eval.drifts {
        // Don't double-report cache drift if the cell is already an error
        if drift.computed.is_error() && drift.cached.is_error() {
            continue;
        }
        diags.push(Diagnostic {
            rule: "xlsx/cache-drift".into(),
            severity: Severity::Warning,
            location: drift.cell.format_ref(),
            message: format!(
                "Cached value ({}) disagrees with recomputed value ({}) for `={}`",
                drift.cached.to_display_string(),
                drift.computed.to_display_string(),
                drift.formula
            ),
            suggestion: Some(
                "Recalculate and refresh cached <v> values using `doc-craft edit`.".into(),
            ),
        });
    }

    Ok(diags)
}

fn lint_pptx_bytes(bytes: &[u8]) -> Result<Vec<Diagnostic>> {
    let pres = parse_pptx_bytes(bytes)?;
    let mut diags = Vec::new();
    let entry_set: HashSet<&str> = pres.zip_entries.iter().map(String::as_str).collect();

    for slide in &pres.slides {
        let slide_loc = format!("Slide {}", slide.number);

        // 1. Check broken relationship targets
        for (rid, target) in &slide.rel_targets {
            let normalized = normalize_ooxml_path("ppt/slides", target);
            if !entry_set.contains(normalized.as_str()) {
                diags.push(Diagnostic {
                    rule: "pptx/broken-relationship".into(),
                    severity: Severity::Error,
                    location: format!("{slide_loc} ({rid})"),
                    message: format!("Missing OOXML relationship target '{normalized}'"),
                    suggestion: Some(
                        "Remove the dangling relationship or restore the missing slide part."
                            .into(),
                    ),
                });
            }
        }

        // 2. Per-shape checks (overflow, out-of-bounds, empty placeholder, residual placeholders)
        for sp in &slide.shapes {
            let loc = format!("{slide_loc} / {}", sp.name);
            let full_text = sp.full_text();
            let trimmed = full_text.trim();

            if sp.placeholder_type.is_some() && trimmed.is_empty() {
                diags.push(Diagnostic {
                    rule: "pptx/empty-placeholder".into(),
                    severity: Severity::Warning,
                    location: loc.clone(),
                    message: format!(
                        "Empty placeholder shape '{}' (type={})",
                        sp.name,
                        sp.placeholder_type.as_deref().unwrap_or("body")
                    ),
                    suggestion: Some(
                        "Populate the placeholder or remove unused template box.".into(),
                    ),
                });
            }

            for ph in find_placeholders(&full_text) {
                diags.push(Diagnostic {
                    rule: "pptx/unreplaced-placeholder".into(),
                    severity: Severity::Warning,
                    location: loc.clone(),
                    message: format!("Unreplaced placeholder '{ph}' found in shape '{}'", sp.name),
                    suggestion: Some(format!(
                        "Replace '{ph}' via `doc-craft edit --replace {ph}=<value>`."
                    )),
                });
            }

            // Bounds check
            if sp.cx_emu > 0 && sp.cy_emu > 0 {
                let tol_x = pres.slide_width_emu / 100;
                let tol_y = pres.slide_height_emu / 100;
                if sp.x_emu < -tol_x
                    || sp.y_emu < -tol_y
                    || sp.x_emu + sp.cx_emu > pres.slide_width_emu + tol_x
                    || sp.y_emu + sp.cy_emu > pres.slide_height_emu + tol_y
                {
                    diags.push(Diagnostic {
                        rule: "pptx/out-of-bounds".into(),
                        severity: Severity::Warning,
                        location: loc.clone(),
                        message: format!(
                            "Shape '{}' extends beyond slide canvas ({}x{} EMU)",
                            sp.name, pres.slide_width_emu, pres.slide_height_emu
                        ),
                        suggestion: Some(
                            "Reposition or resize the shape within slide bounds.".into(),
                        ),
                    });
                }

                // Text overflow estimation (1 pt = 12,700 EMU)
                if !trimmed.is_empty() {
                    if let Some((est_lines, max_lines)) = estimate_text_overflow(sp) {
                        diags.push(Diagnostic {
                            rule: "pptx/text-overflow".into(),
                            severity: Severity::Error,
                            location: loc,
                            message: format!(
                                "Text in '{}' ({:.0}pt, {} chars) likely overflows box (~{est_lines} lines needed, ~{max_lines} fit)",
                                sp.name,
                                sp.font_size_pt,
                                trimmed.chars().count()
                            ),
                            suggestion: Some(
                                "Shorten text, reduce font size, or enlarge the text box height/width.".into(),
                            ),
                        });
                    }
                }
            }
        }

        // 3. Non-background shape bounding-box overlap detection
        let active_shapes: Vec<&PptxShape> = slide
            .shapes
            .iter()
            .filter(|s| {
                !s.is_background && s.cx_emu > 0 && s.cy_emu > 0 && !s.full_text().trim().is_empty()
            })
            .collect();

        for i in 0..active_shapes.len() {
            for j in (i + 1)..active_shapes.len() {
                let a = active_shapes[i];
                let b = active_shapes[j];
                if let Some(pct) = bbox_overlap_ratio(a, b) {
                    if pct >= 0.10 {
                        diags.push(Diagnostic {
                            rule: "pptx/shape-overlap".into(),
                            severity: Severity::Error,
                            location: format!("{slide_loc} / {} & {}", a.name, b.name),
                            message: format!(
                                "Shapes '{}' and '{}' overlap by {:.0}% of smaller shape area",
                                a.name,
                                b.name,
                                pct * 100.0
                            ),
                            suggestion: Some(
                                "Adjust x/y coordinates or widths so shapes do not collide visually.".into(),
                            ),
                        });
                    }
                }
            }
        }

        if let Some(ref notes) = slide.notes {
            for ph in find_placeholders(notes) {
                diags.push(Diagnostic {
                    rule: "pptx/unreplaced-placeholder".into(),
                    severity: Severity::Warning,
                    location: format!("{slide_loc} / Notes"),
                    message: format!("Unreplaced placeholder '{ph}' found in speaker notes"),
                    suggestion: Some(format!(
                        "Replace '{ph}' via `doc-craft edit --replace {ph}=<value>`."
                    )),
                });
            }
        }
    }

    Ok(diags)
}

fn estimate_text_overflow(sp: &PptxShape) -> Option<(usize, usize)> {
    const EMU_PER_PT: f64 = 12_700.0;
    let margin_x = 182_880.0; // ~0.2 in horizontal padding
    let margin_y = 91_440.0; // ~0.1 in vertical padding
    let avail_w = (sp.cx_emu as f64 - margin_x).max(EMU_PER_PT * sp.font_size_pt);
    let avail_h = (sp.cy_emu as f64 - margin_y).max(1.0);

    let char_w = sp.font_size_pt * 0.52 * EMU_PER_PT;
    let line_h = sp.font_size_pt * 1.25 * EMU_PER_PT;
    let chars_per_line = (avail_w / char_w).floor().max(1.0) as usize;
    let max_lines = (avail_h / line_h).floor().max(1.0) as usize;

    let mut needed_lines = 0usize;
    for para in &sp.paragraphs {
        let len = para.trim().chars().count();
        if len == 0 {
            continue;
        }
        needed_lines += len.div_ceil(chars_per_line);
    }

    if needed_lines as f64 > (max_lines as f64 * 1.15) && needed_lines > max_lines {
        Some((needed_lines, max_lines))
    } else {
        None
    }
}

fn bbox_overlap_ratio(a: &PptxShape, b: &PptxShape) -> Option<f64> {
    let x1 = a.x_emu.max(b.x_emu);
    let y1 = a.y_emu.max(b.y_emu);
    let x2 = (a.x_emu + a.cx_emu).min(b.x_emu + b.cx_emu);
    let y2 = (a.y_emu + a.cy_emu).min(b.y_emu + b.cy_emu);
    if x2 <= x1 || y2 <= y1 {
        return None;
    }
    let inter = (x2 - x1) as f64 * (y2 - y1) as f64;
    let area_a = (a.cx_emu as f64) * (a.cy_emu as f64);
    let area_b = (b.cx_emu as f64) * (b.cy_emu as f64);
    let min_area = area_a.min(area_b);
    if min_area <= 0.0 {
        None
    } else {
        Some(inter / min_area)
    }
}

fn lint_docx_bytes(bytes: &[u8]) -> Result<Vec<Diagnostic>> {
    let doc = parse_docx_bytes(bytes)?;
    let mut diags = Vec::new();
    let entry_set: HashSet<&str> = doc.zip_entries.iter().map(String::as_str).collect();

    // 1. Residual placeholders (Error)
    for p in &doc.paragraphs {
        for ph in find_placeholders(&p.text) {
            diags.push(Diagnostic {
                rule: "docx/unreplaced-placeholder".into(),
                severity: Severity::Error,
                location: format!("Paragraph {}", p.index + 1),
                message: format!("Unreplaced placeholder '{ph}'"),
                suggestion: Some(format!(
                    "Replace via `doc-craft edit --replace {ph}=<value>`."
                )),
            });
        }
    }
    for (part, h) in &doc.headers {
        for ph in find_placeholders(h) {
            diags.push(Diagnostic {
                rule: "docx/unreplaced-placeholder".into(),
                severity: Severity::Error,
                location: part.clone(),
                message: format!("Unreplaced placeholder '{ph}' in header"),
                suggestion: Some(format!(
                    "Replace via `doc-craft edit --replace {ph}=<value>`."
                )),
            });
        }
    }
    for (part, f) in &doc.footers {
        for ph in find_placeholders(f) {
            diags.push(Diagnostic {
                rule: "docx/unreplaced-placeholder".into(),
                severity: Severity::Error,
                location: part.clone(),
                message: format!("Unreplaced placeholder '{ph}' in footer"),
                suggestion: Some(format!(
                    "Replace via `doc-craft edit --replace {ph}=<value>`."
                )),
            });
        }
    }

    // 2. Heading hierarchy jump (Warning)
    let mut last_heading: Option<u8> = None;
    for p in &doc.paragraphs {
        if let Some(lvl) = p.heading_level {
            if let Some(prev) = last_heading {
                if lvl > prev + 1 {
                    diags.push(Diagnostic {
                        rule: "docx/heading-jump".into(),
                        severity: Severity::Warning,
                        location: format!("Paragraph {}", p.index + 1),
                        message: format!(
                            "Heading level jumps from H{prev} directly to H{lvl} ('{}')",
                            p.text.trim()
                        ),
                        suggestion: Some(format!(
                            "Change style to Heading{} for valid outline hierarchy.",
                            prev + 1
                        )),
                    });
                }
            }
            last_heading = Some(lvl);
        }
    }

    // 3. Empty table cells (Warning) & table placeholders (Error)
    for t in &doc.tables {
        for (ri, row) in t.rows.iter().enumerate() {
            for (ci, cell) in row.iter().enumerate() {
                let loc = format!("Table {}, Row {}, Col {}", t.index + 1, ri + 1, ci + 1);
                if cell.trim().is_empty() {
                    diags.push(Diagnostic {
                        rule: "docx/empty-table-cell".into(),
                        severity: Severity::Warning,
                        location: loc.clone(),
                        message: "Empty table cell".into(),
                        suggestion: Some(
                            "Populate missing value or explicitly write 'N/A' / '-'.".into(),
                        ),
                    });
                }
                for ph in find_placeholders(cell) {
                    diags.push(Diagnostic {
                        rule: "docx/unreplaced-placeholder".into(),
                        severity: Severity::Error,
                        location: loc.clone(),
                        message: format!("Unreplaced placeholder '{ph}' in table cell"),
                        suggestion: Some(format!(
                            "Replace via `doc-craft edit --replace {ph}=<value>`."
                        )),
                    });
                }
            }
        }
    }

    // 4. Broken OOXML relationships (Error)
    for (rid, target) in &doc.rel_targets {
        let normalized = normalize_ooxml_path("word", target);
        if !entry_set.contains(normalized.as_str()) {
            diags.push(Diagnostic {
                rule: "docx/broken-relationship".into(),
                severity: Severity::Error,
                location: format!("word/_rels/document.xml.rels ({rid})"),
                message: format!("Missing OOXML relationship target '{normalized}'"),
                suggestion: Some(
                    "Restore the missing part or remove the dangling relationship.".into(),
                ),
            });
        }
    }

    Ok(diags)
}

fn lint_pdf_bytes(bytes: &[u8]) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let info = match parse_pdf_bytes(bytes) {
        Ok(info) => info,
        Err(e) => {
            diags.push(Diagnostic {
                rule: "pdf/corrupt-document".into(),
                severity: Severity::Error,
                location: "PDF root/xref".into(),
                message: format!("Corrupt or unreadable PDF structure: {e}"),
                suggestion: Some("Re-export or repair the PDF cross-reference table.".into()),
            });
            return diags;
        }
    };

    if info.encrypted {
        diags.push(Diagnostic {
            rule: "pdf/encrypted".into(),
            severity: Severity::Warning,
            location: "Trailer /Encrypt".into(),
            message: "PDF is encrypted; text extraction or editing may be restricted".into(),
            suggestion: Some(
                "Provide a decrypted copy for reliable automated agent processing.".into(),
            ),
        });
    }

    if info.page_count > 0 && info.image_only_pages.len() == info.page_count {
        diags.push(Diagnostic {
            rule: "pdf/scanned-no-text".into(),
            severity: Severity::Warning,
            location: format!("Pages 1-{}", info.page_count),
            message: "All pages contain 0 extractable text (pure image/scanned PDF)".into(),
            suggestion: Some("Run OCR before expecting text search or agent extraction.".into()),
        });
    } else {
        for p in &info.image_only_pages {
            diags.push(Diagnostic {
                rule: "pdf/scanned-no-text".into(),
                severity: Severity::Warning,
                location: format!("Page {p}"),
                message: format!("Page {p} has no extractable text layer"),
                suggestion: Some(
                    "Verify whether this page is an embedded image/scan needing OCR.".into(),
                ),
            });
        }
    }

    for (obj_ref, size) in &info.large_streams {
        diags.push(Diagnostic {
            rule: "pdf/large-stream".into(),
            severity: Severity::Info,
            location: format!("Object {obj_ref}"),
            message: format!(
                "Large embedded stream ({:.1} MiB)",
                *size as f64 / (1024.0 * 1024.0)
            ),
            suggestion: Some(
                "Consider downsampling large embedded images to reduce file size.".into(),
            ),
        });
    }

    diags
}

/// Render a human-friendly (optionally ANSI-colored) terminal verification report.
pub fn render_verify_terminal(report: &VerifyReport, use_color: bool) -> String {
    let (red, yellow, cyan, green, dim, reset) = if use_color {
        (
            "\x1b[31m", "\x1b[33m", "\x1b[36m", "\x1b[32m", "\x1b[2m", "\x1b[0m",
        )
    } else {
        ("", "", "", "", "", "")
    };

    let mut out = String::new();
    let status = if report.passed {
        format!("{green}PASS{reset}")
    } else {
        format!("{red}FAIL{reset}")
    };
    out.push_str(&format!(
        "{status} {} [{}] — {} error(s), {} warning(s), {} info\n",
        report.path,
        report.format.as_str().to_uppercase(),
        report.error_count,
        report.warning_count,
        report.info_count
    ));

    for d in &report.diagnostics {
        let color = match d.severity {
            Severity::Error => red,
            Severity::Warning => yellow,
            Severity::Info => cyan,
        };
        out.push_str(&format!(
            "  {color}[{}]{reset} {} {dim}({}){reset}: {}\n",
            d.severity.as_str(),
            d.location,
            d.rule,
            d.message
        ));
        if let Some(ref sug) = d.suggestion {
            out.push_str(&format!("         {dim}fix: {sug}{reset}\n"));
        }
    }

    out.trim_end().to_string()
}
