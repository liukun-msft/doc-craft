use doc_core::fixtures::{build_sample_docx, build_sample_pptx, build_sample_xlsx};
use std::fs;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_doc-craft")
}

#[test]
fn cli_verify_edit_strict_and_diff_e2e() {
    let tmp = std::env::temp_dir().join(format!("doc_craft_cli_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    let broken = tmp.join("model_v1.xlsx");
    let fixed = tmp.join("model_v2.xlsx");
    fs::write(&broken, build_sample_xlsx(true, false).unwrap()).unwrap();

    // 1. verify --strict must fail with exit code 2 on broken workbook
    let out = Command::new(bin())
        .args(["verify", broken.to_str().unwrap(), "--strict", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let vjson: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(vjson["passed"], false);
    assert!(vjson["error_count"].as_u64().unwrap() >= 1);

    // 2. edit --strict fixes Revenue!B4=160 and Revenue!D5=(B5-C5)/B5 -> passes!
    let edit_out = Command::new(bin())
        .args([
            "edit",
            broken.to_str().unwrap(),
            "-o",
            fixed.to_str().unwrap(),
            "--set",
            "Revenue!B4=160",
            "--set",
            "Revenue!D5==(B5-C5)/B5",
            "--strict",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        edit_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&edit_out.stderr)
    );
    let ejson: serde_json::Value = serde_json::from_slice(&edit_out.stdout).unwrap();
    assert_eq!(ejson["verification"]["passed"], true);
    assert_eq!(ejson["verification"]["warning_count"], 0);

    // 3. verify --strict on fixed workbook passes with exit code 0
    let ok_out = Command::new(bin())
        .args(["verify", fixed.to_str().unwrap(), "--strict"])
        .output()
        .unwrap();
    assert!(ok_out.status.success());

    // 4. diff --markdown shows semantic changes
    let diff_out = Command::new(bin())
        .args([
            "diff",
            broken.to_str().unwrap(),
            fixed.to_str().unwrap(),
            "--markdown",
        ])
        .output()
        .unwrap();
    assert!(diff_out.status.success());
    let md = String::from_utf8_lossy(&diff_out.stdout);
    assert!(md.contains("Revenue!B4"));
    assert!(md.contains("Revenue!D4"));
    assert!(md.contains("Summary!B2"));

    // 5. DOCX split-run edit + PPTX lint check
    let docx = tmp.join("proposal.docx");
    fs::write(&docx, build_sample_docx(true).unwrap()).unwrap();
    let docx_out = Command::new(bin())
        .args([
            "edit",
            docx.to_str().unwrap(),
            "--replace",
            "{{client_name}}=Northwind",
            "--replace",
            "[TBD]=Q4 2026",
            "--strict",
        ])
        .output()
        .unwrap();
    assert!(docx_out.status.success());

    let pptx = tmp.join("deck.pptx");
    fs::write(&pptx, build_sample_pptx(true).unwrap()).unwrap();
    let pptx_verify = Command::new(bin())
        .args(["lint", pptx.to_str().unwrap(), "--strict"])
        .output()
        .unwrap();
    assert_eq!(pptx_verify.status.code(), Some(2));

    let _ = fs::remove_dir_all(&tmp);
}
