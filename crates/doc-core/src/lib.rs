pub mod diff;
pub mod docx;
pub mod error;
pub mod fixtures;
pub mod model;
pub mod pdf;
pub mod pptx;
pub mod security;
pub mod verify;
pub mod xlsx;
pub mod xml_patch;

pub use diff::{
    diff_bytes, diff_documents, render_diff_markdown, render_diff_terminal, DiffChangeKind,
    DiffItem, DiffReport,
};
pub use error::{DocError, Result};
pub use model::{DocFormat, EditReport, InspectResult, ReadOptions, ReadResult};
pub use verify::{
    render_verify_terminal, verify_bytes, verify_document, Diagnostic, Severity, VerifyReport,
};

use crate::docx::{edit_docx_bytes, parse_docx_bytes, DocxEditSpec};
use crate::pptx::{edit_pptx_bytes, parse_pptx_bytes, PptxEditSpec};
use crate::security::atomic_write_bytes;
use crate::xlsx::{edit_xlsx_bytes, load_xlsx_bytes, XlsxEditSpec};
use std::fs;
use std::path::Path;

/// Inspect any supported document (DOCX / XLSX / PPTX / PDF).
pub fn inspect_document(path: &Path) -> Result<InspectResult> {
    match DocFormat::from_path(path)? {
        DocFormat::Docx => docx::inspect_docx(path),
        DocFormat::Xlsx => xlsx::inspect_xlsx(path),
        DocFormat::Pptx => pptx::inspect_pptx(path),
        DocFormat::Pdf => pdf::inspect_pdf(path),
    }
}

/// Read any supported document into compact LLM-friendly Markdown + structured JSON.
pub fn read_document(path: &Path, opts: &ReadOptions) -> Result<ReadResult> {
    match DocFormat::from_path(path)? {
        DocFormat::Docx => docx::read_docx(path, opts),
        DocFormat::Xlsx => xlsx::read_xlsx(path, opts),
        DocFormat::Pptx => pptx::read_pptx(path, opts),
        DocFormat::Pdf => pdf::read_pdf(path, opts),
    }
}

/// Surgically edit a DOCX file; when `strict = true`, runs `verify` before writing
/// and refuses to overwrite the target if any new Error-level diagnostic is introduced.
pub fn edit_docx_checked(
    path: &Path,
    output: &Path,
    spec: &DocxEditSpec,
    strict: bool,
) -> Result<EditReport> {
    let original = fs::read(path)?;
    let (patched, changes) = edit_docx_bytes(&original, spec)?;
    let verification = run_strict_guard(DocFormat::Docx, output, &original, &patched, strict)?;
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
        verification,
    })
}

/// Surgically edit an XLSX file; when `strict = true`, refuses to write if new Error-level diagnostics appear.
pub fn edit_xlsx_checked(
    path: &Path,
    output: &Path,
    spec: &XlsxEditSpec,
    strict: bool,
) -> Result<EditReport> {
    let original = fs::read(path)?;
    let (patched, changes, recalc) = edit_xlsx_bytes(&original, spec)?;
    let verification = run_strict_guard(DocFormat::Xlsx, output, &original, &patched, strict)?;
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
        verification,
    })
}

/// Surgically edit a PPTX file; when `strict = true`, refuses to write if new Error-level diagnostics appear.
pub fn edit_pptx_checked(
    path: &Path,
    output: &Path,
    spec: &PptxEditSpec,
    strict: bool,
) -> Result<EditReport> {
    let original = fs::read(path)?;
    let (patched, changes) = edit_pptx_bytes(&original, spec)?;
    let verification = run_strict_guard(DocFormat::Pptx, output, &original, &patched, strict)?;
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
        verification,
    })
}

fn run_strict_guard(
    format: DocFormat,
    output: &Path,
    original: &[u8],
    patched: &[u8],
    strict: bool,
) -> Result<Option<VerifyReport>> {
    if !strict {
        return Ok(None);
    }
    let label = output.display().to_string();
    let before = verify_bytes(format, &label, original)?;
    let after = verify_bytes(format, &label, patched)?;
    let newly_introduced = after.new_errors_compared_to(&before);
    if !newly_introduced.is_empty() {
        return Err(DocError::StrictVerifyFailed {
            errors: newly_introduced.len(),
        });
    }
    Ok(Some(after))
}

#[cfg(test)]
mod tests {
    use crate::docx::{edit_docx_bytes, parse_docx_bytes, DocxEditSpec};
    use crate::fixtures::{
        build_sample_docx, build_sample_pdf, build_sample_pptx, build_sample_xlsx,
    };
    use crate::pdf::{parse_pdf_bytes, pdf_extract_pages, pdf_merge, pdf_split};
    use crate::pptx::{edit_pptx_bytes, parse_pptx_bytes, PptxEditSpec};
    use crate::security::{check_xml_depth, validate_zip_archive, ZipLimits};
    use crate::xlsx::{create_xlsx_from_csv, edit_xlsx_bytes, load_xlsx_bytes, XlsxEditSpec};
    use formula_engine::{CellAddr, CellValue};
    use std::io::Cursor;

    #[test]
    fn docx_split_run_replacement_preserves_formatting() {
        let bytes = build_sample_docx(true).unwrap();
        let before = parse_docx_bytes(&bytes).unwrap();
        assert!(before.placeholders.iter().any(|p| p == "{{client_name}}"));

        let spec = DocxEditSpec {
            replacements: vec![
                ("{{client_name}}".into(), "Contoso Cloud".into()),
                ("[TBD]".into(), "Q3 2026".into()),
            ],
            table_edits: vec![(0, 1, 1, "$500,000".into())],
            ..Default::default()
        };
        let (patched, changes) = edit_docx_bytes(&bytes, &spec).unwrap();
        assert!(!changes.is_empty());

        let after = parse_docx_bytes(&patched).unwrap();
        assert!(after.placeholders.is_empty());
        assert!(after.paragraphs[1].text.contains("Contoso Cloud"));
        assert_eq!(after.tables[0].rows[1][1], "$500,000");
        assert!(after.headers[0].1.contains("Contoso Cloud"));

        // Verify bold formatting <w:b/> on the first run was preserved byte-for-byte
        let mut archive = zip::ZipArchive::new(Cursor::new(&patched)).unwrap();
        let xml = crate::security::read_zip_xml_string(
            &mut archive,
            "word/document.xml",
            ZipLimits::default(),
        )
        .unwrap();
        assert!(xml
            .contains(r#"<w:rPr><w:b/><w:color w:val="1F4E79"/></w:rPr><w:t>Contoso Cloud</w:t>"#));
    }

    #[test]
    fn xlsx_edit_recalculates_formulas_and_writes_cached_values() {
        let bytes = build_sample_xlsx(true, false).unwrap();
        let spec = XlsxEditSpec {
            cell_sets: vec![
                ("Revenue!B4".into(), "160".into()),
                ("Revenue!D5".into(), "=(B5-C5)/B5".into()),
            ],
            ..Default::default()
        };
        let (patched, changes, recalc) = edit_xlsx_bytes(&bytes, &spec).unwrap();
        assert!(!changes.is_empty());
        assert!(recalc >= 6);

        let mut loaded = load_xlsx_bytes(&patched).unwrap();
        // Check cached values written back into XML before evaluate()
        assert_eq!(
            loaded
                .model
                .get_cell("Summary", CellAddr::from_a1("B2").unwrap())
                .unwrap()
                .value,
            CellValue::Number(580.0)
        );
        let report = loaded.model.evaluate();
        assert!(report.errors.is_empty());
        assert!(report.drifts.is_empty());
    }

    #[test]
    fn pptx_edit_updates_slide_and_notes() {
        let bytes = build_sample_pptx(true).unwrap();
        let spec = PptxEditSpec {
            replacements: vec![("{{company}}".into(), "Acme AI".into())],
            shape_edits: vec![(1, "Summary Box".into(), "Concise Q4 highlight.".into())],
            notes_edits: vec![(1, "Updated speaker talking points.".into())],
            dry_run: false,
        };
        let (patched, changes) = edit_pptx_bytes(&bytes, &spec).unwrap();
        assert!(changes.len() >= 3);
        let after = parse_pptx_bytes(&patched).unwrap();
        assert!(after.slides[0]
            .title
            .as_deref()
            .unwrap()
            .contains("Acme AI"));
        assert_eq!(
            after.slides[0].shapes[1].full_text(),
            "Concise Q4 highlight."
        );
        assert_eq!(
            after.slides[0].notes.as_deref(),
            Some("Updated speaker talking points.")
        );
    }

    #[test]
    fn pdf_inspect_merge_split_extract_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("doc_craft_pdf_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let p1 = tmp.join("a.pdf");
        let p2 = tmp.join("b.pdf");
        let merged = tmp.join("merged.pdf");
        let extracted = tmp.join("extracted.pdf");
        let split_dir = tmp.join("split");

        std::fs::write(
            &p1,
            build_sample_pdf(&["Page One Revenue  100\nCost  60", ""], "Doc A").unwrap(),
        )
        .unwrap();
        std::fs::write(
            &p2,
            build_sample_pdf(&["Page Three Forecast"], "Doc B").unwrap(),
        )
        .unwrap();

        let info_a = parse_pdf_bytes(&std::fs::read(&p1).unwrap()).unwrap();
        assert_eq!(info_a.page_count, 2);
        assert_eq!(info_a.image_only_pages, vec![2]);

        let merged_pages = pdf_merge(&[p1.clone(), p2.clone()], &merged).unwrap();
        assert_eq!(merged_pages, 3);

        let kept = pdf_extract_pages(&merged, "1,3", &extracted).unwrap();
        assert_eq!(kept, 2);
        let ext_info = parse_pdf_bytes(&std::fs::read(&extracted).unwrap()).unwrap();
        assert_eq!(ext_info.page_count, 2);

        let parts = pdf_split(&merged, &split_dir).unwrap();
        assert_eq!(parts.len(), 3);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn security_guards_reject_deep_xml_and_oversized_zip() {
        let mut deep = String::new();
        for _ in 0..140 {
            deep.push_str("<a>");
        }
        for _ in 0..140 {
            deep.push_str("</a>");
        }
        assert!(check_xml_depth(deep.as_bytes(), 128).is_err());

        let bytes = build_sample_docx(false).unwrap();
        let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
        let tight = ZipLimits {
            max_total_bytes: 10,
            ..ZipLimits::default()
        };
        assert!(validate_zip_archive(&mut archive, tight).is_err());
    }

    #[test]
    fn create_xlsx_from_csv_evaluates_formulas() {
        let tmp = std::env::temp_dir().join(format!("doc_craft_csv_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let csv_path = tmp.join("input.csv");
        let xlsx_path = tmp.join("out.xlsx");
        std::fs::write(
            &csv_path,
            "Item,Qty,Price,Total\nWidget,5,10,=B2*C2\nGadget,3,20,=B3*C3\n",
        )
        .unwrap();
        create_xlsx_from_csv(&csv_path, &xlsx_path, "Orders").unwrap();

        let loaded = load_xlsx_bytes(&std::fs::read(&xlsx_path).unwrap()).unwrap();
        assert_eq!(
            loaded
                .model
                .get_cell("Orders", CellAddr::from_a1("D2").unwrap())
                .unwrap()
                .value,
            CellValue::Number(50.0)
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn verify_linters_detect_defects_across_all_four_formats() {
        // 1. XLSX linter: #DIV/0!, cache-drift, formula-inconsistency, circular-reference
        let xlsx_bad = build_sample_xlsx(true, true).unwrap();
        let rx = crate::verify_bytes(crate::DocFormat::Xlsx, "bad.xlsx", &xlsx_bad).unwrap();
        assert!(!rx.passed);
        assert!(rx
            .diagnostics
            .iter()
            .any(|d| d.rule == "xlsx/formula-error" && d.location == "Revenue!D4"));
        assert!(rx
            .diagnostics
            .iter()
            .any(|d| d.rule == "xlsx/circular-reference"));
        assert!(rx
            .diagnostics
            .iter()
            .any(|d| d.rule == "xlsx/cache-drift" && d.location == "Summary!B2"));
        assert!(rx
            .diagnostics
            .iter()
            .any(|d| d.rule == "xlsx/formula-inconsistency" && d.location == "Revenue!D5"));

        let xlsx_clean = build_sample_xlsx(false, false).unwrap();
        let rx_ok = crate::verify_bytes(crate::DocFormat::Xlsx, "clean.xlsx", &xlsx_clean).unwrap();
        assert!(rx_ok.passed);
        assert_eq!(rx_ok.error_count, 0);
        assert_eq!(rx_ok.warning_count, 0);

        // 2. PPTX linter: text-overflow, shape-overlap, empty-placeholder
        let pptx_bad = build_sample_pptx(true).unwrap();
        let rp = crate::verify_bytes(crate::DocFormat::Pptx, "bad.pptx", &pptx_bad).unwrap();
        assert!(!rp.passed);
        assert!(rp
            .diagnostics
            .iter()
            .any(|d| d.rule == "pptx/text-overflow"));
        assert!(rp
            .diagnostics
            .iter()
            .any(|d| d.rule == "pptx/shape-overlap"));
        assert!(rp
            .diagnostics
            .iter()
            .any(|d| d.rule == "pptx/empty-placeholder"));

        // 3. DOCX linter: unreplaced-placeholder, heading-jump, empty-table-cell
        let docx_bad = build_sample_docx(true).unwrap();
        let rd = crate::verify_bytes(crate::DocFormat::Docx, "bad.docx", &docx_bad).unwrap();
        assert!(!rd.passed);
        assert!(rd
            .diagnostics
            .iter()
            .any(|d| d.rule == "docx/unreplaced-placeholder"));
        assert!(rd.diagnostics.iter().any(|d| d.rule == "docx/heading-jump"));
        assert!(rd
            .diagnostics
            .iter()
            .any(|d| d.rule == "docx/empty-table-cell"));

        // 4. PDF linter: scanned/no-text page & corrupt PDF
        let pdf_scanned = build_sample_pdf(&["Cover text", ""], "Scan Test").unwrap();
        let rpdf = crate::verify_bytes(crate::DocFormat::Pdf, "scan.pdf", &pdf_scanned).unwrap();
        assert!(rpdf.passed); // warnings only
        assert!(rpdf
            .diagnostics
            .iter()
            .any(|d| d.rule == "pdf/scanned-no-text" && d.location == "Page 2"));

        let rcorrupt =
            crate::verify_bytes(crate::DocFormat::Pdf, "broken.pdf", b"not-a-pdf").unwrap();
        assert!(!rcorrupt.passed);
        assert!(rcorrupt
            .diagnostics
            .iter()
            .any(|d| d.rule == "pdf/corrupt-document"));
    }

    #[test]
    fn edit_strict_refuses_to_overwrite_when_introducing_error() {
        let tmp =
            std::env::temp_dir().join(format!("doc_craft_strict_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let clean_path = tmp.join("model.xlsx");
        let original = build_sample_xlsx(false, false).unwrap();
        std::fs::write(&clean_path, &original).unwrap();

        // Attempting to set Revenue!B4=0 introduces #DIV/0! at Revenue!D4
        let bad_spec = XlsxEditSpec {
            cell_sets: vec![("Revenue!B4".into(), "0".into())],
            ..Default::default()
        };
        let err = crate::edit_xlsx_checked(&clean_path, &clean_path, &bad_spec, true).unwrap_err();
        assert!(matches!(
            err,
            crate::DocError::StrictVerifyFailed { errors: 1 }
        ));

        // Verify original file on disk is 100% untouched
        let on_disk = std::fs::read(&clean_path).unwrap();
        assert_eq!(on_disk, original);

        // Valid edit succeeds under --strict
        let good_spec = XlsxEditSpec {
            cell_sets: vec![("Revenue!B4".into(), "180".into())],
            ..Default::default()
        };
        let report = crate::edit_xlsx_checked(&clean_path, &clean_path, &good_spec, true).unwrap();
        assert!(report.verification.unwrap().passed);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn semantic_diff_works_across_all_four_formats() {
        // XLSX diff
        let x1 = build_sample_xlsx(true, false).unwrap();
        let x2 = build_sample_xlsx(false, false).unwrap();
        let dx = crate::diff_bytes(crate::DocFormat::Xlsx, "v1.xlsx", &x1, "v2.xlsx", &x2).unwrap();
        assert!(!dx.identical);
        assert!(dx.items.iter().any(|i| i.location == "Revenue!B4"));
        assert!(dx.items.iter().any(|i| i.location == "Revenue!D4"));
        assert!(crate::render_diff_markdown(&dx).contains("```diff"));

        // DOCX diff
        let d1 = build_sample_docx(true).unwrap();
        let (d2, _) = edit_docx_bytes(
            &d1,
            &DocxEditSpec {
                replacements: vec![("{{client_name}}".into(), "Fabrikam".into())],
                table_edits: vec![(0, 1, 1, "$480,000".into())],
                ..Default::default()
            },
        )
        .unwrap();
        let dd = crate::diff_bytes(crate::DocFormat::Docx, "v1.docx", &d1, "v2.docx", &d2).unwrap();
        assert!(!dd.identical);
        assert!(dd.items.iter().any(|i| i.location == "Paragraph 2"));
        assert!(dd.items.iter().any(|i| i.location.contains("Table 1")));

        // PPTX diff
        let p1 = build_sample_pptx(true).unwrap();
        let p2 = build_sample_pptx(false).unwrap();
        let dp = crate::diff_bytes(crate::DocFormat::Pptx, "v1.pptx", &p1, "v2.pptx", &p2).unwrap();
        assert!(!dp.identical);
        assert!(dp.items.iter().any(|i| i.location.contains("Summary Box")));

        // PDF diff
        let f1 = build_sample_pdf(&["Revenue: 100M"], "V1").unwrap();
        let f2 = build_sample_pdf(&["Revenue: 140M", "Appendix"], "V2").unwrap();
        let df = crate::diff_bytes(crate::DocFormat::Pdf, "v1.pdf", &f1, "v2.pdf", &f2).unwrap();
        assert!(!df.identical);
        assert!(df.items.iter().any(|i| i.location == "Document / Pages"));
        assert!(df.items.iter().any(|i| i.location == "Page 1"));
    }
}
