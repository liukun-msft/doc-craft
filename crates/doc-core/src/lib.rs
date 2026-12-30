pub mod docx;
pub mod error;
pub mod fixtures;
pub mod model;
pub mod pdf;
pub mod pptx;
pub mod security;
pub mod xlsx;
pub mod xml_patch;

pub use error::{DocError, Result};
pub use model::{DocFormat, EditReport, InspectResult, ReadOptions, ReadResult};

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
}
