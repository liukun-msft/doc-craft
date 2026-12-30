use doc_core::fixtures::{build_sample_pdf, build_sample_xlsx};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_doc-craft")
}

fn send_rpc(
    stdin: &mut impl Write,
    reader: &mut BufReader<impl std::io::Read>,
    msg: Value,
) -> Value {
    writeln!(stdin, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    assert!(n > 0, "MCP server closed stdout unexpectedly");
    serde_json::from_str(&line).unwrap()
}

#[test]
fn mcp_stdio_subprocess_full_lifecycle() {
    let tmp = std::env::temp_dir().join(format!("doc_craft_mcp_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    let v1 = tmp.join("model_v1.xlsx");
    let v2 = tmp.join("model_v2.xlsx");
    let created = tmp.join("created.xlsx");
    let pdf1 = tmp.join("a.pdf");
    let pdf2 = tmp.join("b.pdf");
    let pdf_merged = tmp.join("merged.pdf");

    fs::write(&v1, build_sample_xlsx(true, false).unwrap()).unwrap();
    fs::write(&pdf1, build_sample_pdf(&["Page 1"], "A").unwrap()).unwrap();
    fs::write(&pdf2, build_sample_pdf(&["Page 2"], "B").unwrap()).unwrap();

    let mut child = Command::new(bin())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn doc-craft mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    // 1. initialize
    let init = send_rpc(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0" }
            }
        }),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "doc-craft");

    // 2. notifications/initialized (no response expected)
    writeln!(
        stdin,
        "{}",
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .unwrap()
    )
    .unwrap();
    stdin.flush().unwrap();

    // 3. ping
    let ping = send_rpc(
        &mut stdin,
        &mut reader,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
    );
    assert_eq!(ping["id"], 2);

    // 4. tools/list
    let list = send_rpc(
        &mut stdin,
        &mut reader,
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
    );
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 7);

    // 5. inspect_document
    let insp = send_rpc(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "inspect_document",
                "arguments": { "path": v1.to_str().unwrap() }
            }
        }),
    );
    assert_eq!(insp["result"]["isError"], false);
    let insp_text = insp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(insp_text.contains("Revenue"));

    // 6. edit_document with strict: true fixing #DIV/0! and hardcoded cell
    let edit = send_rpc(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "edit_document",
                "arguments": {
                    "path": v1.to_str().unwrap(),
                    "output": v2.to_str().unwrap(),
                    "cell_sets": {
                        "Revenue!B4": "160",
                        "Revenue!D5": "=(B5-C5)/B5"
                    },
                    "strict": true
                }
            }
        }),
    );
    assert_eq!(edit["result"]["isError"], false);

    // 7. verify_document on v2 -> passed == true
    let ver = send_rpc(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "verify_document",
                "arguments": { "path": v2.to_str().unwrap() }
            }
        }),
    );
    assert_eq!(ver["result"]["isError"], false);
    let ver_json: Value =
        serde_json::from_str(ver["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ver_json["passed"], true);
    assert_eq!(ver_json["error_count"], 0);

    // 8. diff_documents (markdown)
    let diff = send_rpc(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "diff_documents",
                "arguments": {
                    "left": v1.to_str().unwrap(),
                    "right": v2.to_str().unwrap(),
                    "format": "markdown"
                }
            }
        }),
    );
    assert_eq!(diff["result"]["isError"], false);
    let diff_md = diff["result"]["content"][0]["text"].as_str().unwrap();
    assert!(diff_md.contains("Revenue!B4"));
    assert!(diff_md.contains("Summary!B2"));

    // 9. create_spreadsheet
    let create = send_rpc(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "create_spreadsheet",
                "arguments": {
                    "output": created.to_str().unwrap(),
                    "sheets": [{
                        "name": "KPIs",
                        "rows": [
                            ["Metric", "Value"],
                            ["ARR", 1200],
                            ["Target", "=B2*1.25"]
                        ]
                    }]
                }
            }
        }),
    );
    assert_eq!(create["result"]["isError"], false);
    assert!(created.exists());

    // 10. pdf_ops merge
    let merge = send_rpc(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "pdf_ops",
                "arguments": {
                    "operation": "merge",
                    "inputs": [pdf1.to_str().unwrap(), pdf2.to_str().unwrap()],
                    "output": pdf_merged.to_str().unwrap()
                }
            }
        }),
    );
    assert_eq!(merge["result"]["isError"], false);
    assert!(pdf_merged.exists());

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());

    let _ = fs::remove_dir_all(&tmp);
}
