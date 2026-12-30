use anyhow::Result;
use doc_core::docx::{edit_docx_bytes, DocxEditSpec};
use doc_core::fixtures::{
    build_sample_docx, build_sample_pdf, build_sample_pptx, build_sample_xlsx,
};
use doc_core::pptx::{edit_pptx_bytes, PptxEditSpec};
use doc_core::xlsx::{edit_xlsx_bytes, XlsxEditSpec};
use doc_core::{diff_documents, inspect_document, verify_document};
use serde::Serialize;
use std::fs;
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Serialize)]
pub struct BenchEntry {
    pub operation: String,
    pub format: String,
    pub iterations: usize,
    pub avg_ms: f64,
    pub p95_ms: f64,
}

#[derive(Debug, Serialize)]
pub struct BenchReport {
    pub binary_path: String,
    pub binary_bytes: u64,
    pub binary_mb: f64,
    pub iterations: usize,
    pub entries: Vec<BenchEntry>,
}

pub fn run_bench(iterations: usize, as_json: bool) -> Result<()> {
    let iters = iterations.max(1);
    let tmp = std::env::temp_dir().join(format!("doc_craft_bench_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;

    let xlsx_v1 = tmp.join("model_v1.xlsx");
    let xlsx_v2 = tmp.join("model_v2.xlsx");
    let docx_v1 = tmp.join("proposal_v1.docx");
    let docx_v2 = tmp.join("proposal_v2.docx");
    let pptx_v1 = tmp.join("deck_v1.pptx");
    let pptx_v2 = tmp.join("deck_v2.pptx");
    let pdf_v1 = tmp.join("report_v1.pdf");
    let pdf_v2 = tmp.join("report_v2.pdf");

    let x1_bytes = build_sample_xlsx(true, false)?;
    let x2_bytes = build_sample_xlsx(false, false)?;
    let d1_bytes = build_sample_docx(true)?;
    let d2_bytes = build_sample_docx(false)?;
    let p1_bytes = build_sample_pptx(true)?;
    let p2_bytes = build_sample_pptx(false)?;
    let f1_bytes = build_sample_pdf(
        &[
            "Q4 Financial Report\nRevenue  580M\nCost  352M",
            "Regional Breakdown\nNorth America  320M\nEMEA  260M",
        ],
        "Q4 Report V1",
    )?;
    let f2_bytes = build_sample_pdf(
        &[
            "Q4 Financial Report\nRevenue  610M\nCost  352M",
            "Regional Breakdown\nNorth America  340M\nEMEA  270M",
        ],
        "Q4 Report V2",
    )?;

    fs::write(&xlsx_v1, &x1_bytes)?;
    fs::write(&xlsx_v2, &x2_bytes)?;
    fs::write(&docx_v1, &d1_bytes)?;
    fs::write(&docx_v2, &d2_bytes)?;
    fs::write(&pptx_v1, &p1_bytes)?;
    fs::write(&pptx_v2, &p2_bytes)?;
    fs::write(&pdf_v1, &f1_bytes)?;
    fs::write(&pdf_v2, &f2_bytes)?;

    let mut entries = Vec::new();

    for (fmt, path) in [
        ("xlsx", &xlsx_v1),
        ("docx", &docx_v1),
        ("pptx", &pptx_v1),
        ("pdf", &pdf_v1),
    ] {
        entries.push(measure("inspect", fmt, iters, || {
            let _ = inspect_document(path)?;
            Ok(())
        })?);
        entries.push(measure("verify", fmt, iters, || {
            let _ = verify_document(path)?;
            Ok(())
        })?);
    }

    entries.push(measure("edit+recalc", "xlsx", iters, || {
        let spec = XlsxEditSpec {
            cell_sets: vec![("Revenue!B4".into(), "160".into())],
            ..Default::default()
        };
        let _ = edit_xlsx_bytes(&x1_bytes, &spec)?;
        Ok(())
    })?);
    entries.push(measure("edit (split-run)", "docx", iters, || {
        let spec = DocxEditSpec {
            replacements: vec![("{{client_name}}".into(), "Contoso".into())],
            ..Default::default()
        };
        let _ = edit_docx_bytes(&d1_bytes, &spec)?;
        Ok(())
    })?);
    entries.push(measure("edit", "pptx", iters, || {
        let spec = PptxEditSpec {
            replacements: vec![("{{company}}".into(), "Contoso".into())],
            ..Default::default()
        };
        let _ = edit_pptx_bytes(&p1_bytes, &spec)?;
        Ok(())
    })?);

    for (fmt, l, r) in [
        ("xlsx", &xlsx_v1, &xlsx_v2),
        ("docx", &docx_v1, &docx_v2),
        ("pptx", &pptx_v1, &pptx_v2),
        ("pdf", &pdf_v1, &pdf_v2),
    ] {
        entries.push(measure("diff", fmt, iters, || {
            let _ = diff_documents(l, r)?;
            Ok(())
        })?);
    }

    let exe = std::env::current_exe().unwrap_or_default();
    let binary_bytes = fs::metadata(&exe).map(|m| m.len()).unwrap_or(0);
    let report = BenchReport {
        binary_path: exe.display().to_string(),
        binary_bytes,
        binary_mb: (binary_bytes as f64) / (1024.0 * 1024.0),
        iterations: iters,
        entries,
    };

    let _ = fs::remove_dir_all(&tmp);

    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "doc-craft benchmark ({} iterations) — binary size: {:.2} MiB ({} bytes)",
            report.iterations, report.binary_mb, report.binary_bytes
        );
        println!(
            "{:<18} {:<6} {:>10} {:>10}",
            "Operation", "Format", "Avg (ms)", "P95 (ms)"
        );
        println!("{}", "-".repeat(48));
        for e in &report.entries {
            println!(
                "{:<18} {:<6} {:>10.3} {:>10.3}",
                e.operation, e.format, e.avg_ms, e.p95_ms
            );
        }
    }
    Ok(())
}

/// Write realistic sample documents (defective XLSX, DOCX, PPTX, PDF) into `dir` for demos and quick trials.
pub fn write_demo_fixtures(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join("q4-model.xlsx"), build_sample_xlsx(true, false)?)?;
    fs::write(dir.join("proposal.docx"), build_sample_docx(true)?)?;
    fs::write(dir.join("board-deck.pptx"), build_sample_pptx(true)?)?;
    fs::write(
        dir.join("annual-report.pdf"),
        build_sample_pdf(
            &[
                "Annual Financial Summary\nQuarter  Revenue  Margin\nQ1  100M  40%\nQ4  200M  40%",
                "Appendix: Risk Factors and Compliance Notes",
            ],
            "Annual Report 2026",
        )?,
    )?;
    Ok(())
}

fn measure<F>(op: &str, format: &str, iters: usize, mut f: F) -> Result<BenchEntry>
where
    F: FnMut() -> Result<()>,
{
    // Warm-up 1 pass
    f()?;
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        f()?;
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let avg_ms = samples.iter().sum::<f64>() / samples.len() as f64;
    let p95_idx = ((samples.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(samples.len() - 1);
    Ok(BenchEntry {
        operation: op.to_string(),
        format: format.to_string(),
        iterations: iters,
        avg_ms,
        p95_ms: samples[p95_idx],
    })
}
