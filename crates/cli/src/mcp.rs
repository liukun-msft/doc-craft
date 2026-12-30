use anyhow::Result;
use doc_core::docx::DocxEditSpec;
use doc_core::model::{DocFormat, ReadOptions};
use doc_core::pdf::{pdf_extract_pages, pdf_merge, pdf_split};
use doc_core::pptx::PptxEditSpec;
use doc_core::xlsx::{create_xlsx_from_csv, create_xlsx_from_specs, CreateSheetSpec, XlsxEditSpec};
use doc_core::{
    diff_documents, edit_docx_checked, edit_pptx_checked, edit_xlsx_checked, inspect_document,
    read_document, render_diff_markdown, verify_document,
};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

const PROTOCOL_VERSION: &str = "2024-11-05";

/// Run a pure synchronous JSON-RPC 2.0 MCP Server over stdio (newline-delimited JSON).
pub fn run_mcp_stdio() -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                writeln!(out, "{}", serde_json::to_string(&err_resp)?)?;
                out.flush()?;
                continue;
            }
        };

        if let Some(resp) = handle_request(&req) {
            writeln!(out, "{}", serde_json::to_string(&resp)?)?;
            out.flush()?;
        }
    }

    Ok(())
}

fn handle_request(req: &Value) -> Option<Value> {
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let id = req.get("id").cloned();

    // JSON-RPC notifications have no "id" and expect no response.
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap();
    let params = req.get("params").cloned().unwrap_or(Value::Null);

    let response = match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL_VERSION);
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": client_ver,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "doc-craft",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            })
        }
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": tool_definitions()
            }
        }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match dispatch_tool(name, &args) {
                Ok(payload) => {
                    let text = match payload {
                        Value::String(s) => s,
                        other => serde_json::to_string_pretty(&other).unwrap_or_default(),
                    };
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    })
                }
                Err(err) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": format!("error: {err}") }],
                        "isError": true
                    }
                }),
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {method}")
            }
        }),
    };

    Some(response)
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "inspect_document",
            "description": "Inspect structure, metadata, outline, sheet/slide/page counts, and quick warnings for DOCX, XLSX, PPTX, or PDF.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the document file (.docx, .xlsx, .pptx, .pdf)." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "read_document",
            "description": "Read DOCX, XLSX, PPTX, or PDF into compact LLM-friendly Markdown and structured JSON with slicing controls.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the document file." },
                    "pages": { "type": "string", "description": "1-based PDF page filter (e.g. '1-3,5')." },
                    "sheets": { "type": "string", "description": "Comma-separated XLSX sheet names (e.g. 'Revenue,Summary')." },
                    "slides": { "type": "string", "description": "1-based PPTX slide filter (e.g. '1-2,4')." },
                    "max_chars": { "type": "integer", "description": "Maximum Markdown characters to return." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "edit_document",
            "description": "Surgically edit DOCX, XLSX, or PPTX while preserving styles, healing split Word XML runs, and auto-recalculating Excel formulas. Set strict=true for atomic rollback if new errors appear.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Source document path." },
                    "output": { "type": "string", "description": "Optional output path (defaults to atomic in-place update)." },
                    "replacements": {
                        "type": "object",
                        "description": "Map of placeholder/text -> replacement value (DOCX/PPTX).",
                        "additionalProperties": { "type": "string" }
                    },
                    "cell_sets": {
                        "type": "object",
                        "description": "Map of Sheet!Cell -> value or '=formula' (XLSX).",
                        "additionalProperties": { "type": "string" }
                    },
                    "append_rows": {
                        "type": "array",
                        "description": "Rows to append to XLSX sheets: [{ sheet, values }].",
                        "items": {
                            "type": "object",
                            "properties": {
                                "sheet": { "type": "string" },
                                "values": { "type": "array", "items": { "type": "string" } }
                            },
                            "required": ["sheet", "values"]
                        }
                    },
                    "add_sheets": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "New worksheet names to add (XLSX)."
                    },
                    "paragraph_edits": {
                        "type": "array",
                        "description": "DOCX paragraph index edits: [{ index, text }].",
                        "items": {
                            "type": "object",
                            "properties": {
                                "index": { "type": "integer" },
                                "text": { "type": "string" }
                            },
                            "required": ["index", "text"]
                        }
                    },
                    "table_edits": {
                        "type": "array",
                        "description": "DOCX table cell edits: [{ table, row, col, text }].",
                        "items": {
                            "type": "object",
                            "properties": {
                                "table": { "type": "integer" },
                                "row": { "type": "integer" },
                                "col": { "type": "integer" },
                                "text": { "type": "string" }
                            },
                            "required": ["table", "row", "col", "text"]
                        }
                    },
                    "slide_texts": {
                        "type": "array",
                        "description": "PPTX shape edits: [{ slide, shape, text }].",
                        "items": {
                            "type": "object",
                            "properties": {
                                "slide": { "type": "integer" },
                                "shape": { "type": "string" },
                                "text": { "type": "string" }
                            },
                            "required": ["slide", "shape", "text"]
                        }
                    },
                    "notes": {
                        "type": "array",
                        "description": "PPTX speaker notes edits: [{ slide, text }].",
                        "items": {
                            "type": "object",
                            "properties": {
                                "slide": { "type": "integer" },
                                "text": { "type": "string" }
                            },
                            "required": ["slide", "text"]
                        }
                    },
                    "dry_run": { "type": "boolean", "description": "Validate edits without writing to disk." },
                    "strict": { "type": "boolean", "description": "Run deterministic verify before saving; abort if any new Error diagnostic is introduced." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "verify_document",
            "description": "Deterministically lint DOCX, XLSX, PPTX, or PDF for formula errors (#DIV/0!/#CYCLE!/cache-drift/inconsistency), PPTX text overflow & shape overlaps, DOCX placeholders & heading jumps, and PDF corruption/scanned pages.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the document to verify." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "diff_documents",
            "description": "Produce a semantic redline diff between two DOCX, XLSX, PPTX, or PDF files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "left": { "type": "string", "description": "Baseline document path." },
                    "right": { "type": "string", "description": "Modified document path." },
                    "format": { "type": "string", "enum": ["json", "markdown"], "description": "Output format (default: json)." }
                },
                "required": ["left", "right"]
            }
        },
        {
            "name": "pdf_ops",
            "description": "Perform pure-Rust PDF operations: info, merge, split, or extract_pages.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "operation": { "type": "string", "enum": ["info", "merge", "split", "extract_pages"] },
                    "path": { "type": "string", "description": "Input PDF path (for info/split/extract_pages)." },
                    "inputs": { "type": "array", "items": { "type": "string" }, "description": "Input PDF paths (for merge)." },
                    "output": { "type": "string", "description": "Output PDF path (for merge/extract_pages)." },
                    "output_dir": { "type": "string", "description": "Output directory (for split)." },
                    "pages": { "type": "string", "description": "1-based page range (e.g. '1-3,5') for extract_pages." }
                },
                "required": ["operation"]
            }
        },
        {
            "name": "create_spreadsheet",
            "description": "Create a clean XLSX workbook from structured sheet rows (with automatic formula evaluation & cached values) or a CSV file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "output": { "type": "string", "description": "Output .xlsx path." },
                    "sheets": {
                        "type": "array",
                        "description": "Array of { name, rows } sheet definitions.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "rows": { "type": "array", "items": { "type": "array" } }
                            },
                            "required": ["name", "rows"]
                        }
                    },
                    "from_csv": { "type": "string", "description": "Optional CSV input file path." },
                    "sheet_name": { "type": "string", "description": "Sheet name when importing CSV (default: Sheet1)." }
                },
                "required": ["output"]
            }
        }
    ])
}

fn dispatch_tool(name: &str, args: &Value) -> Result<Value> {
    match name {
        "inspect_document" => {
            let path = req_path(args, "path")?;
            let res = inspect_document(&path)?;
            Ok(serde_json::to_value(res)?)
        }
        "read_document" => {
            let path = req_path(args, "path")?;
            let opts = ReadOptions {
                pages: args
                    .get("pages")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                sheets: args
                    .get("sheets")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                slides: args
                    .get("slides")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                max_chars: args
                    .get("max_chars")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize),
            };
            let res = read_document(&path, &opts)?;
            Ok(serde_json::to_value(res)?)
        }
        "edit_document" => {
            let path = req_path(args, "path")?;
            let output = args
                .get("output")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| path.clone());
            let dry_run = args
                .get("dry_run")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let strict = args.get("strict").and_then(Value::as_bool).unwrap_or(false);

            let fmt = DocFormat::from_path(&path)?;
            let report = match fmt {
                DocFormat::Docx => {
                    let mut spec = DocxEditSpec {
                        dry_run,
                        ..Default::default()
                    };
                    if let Some(map) = args.get("replacements").and_then(Value::as_object) {
                        for (k, v) in map {
                            if let Some(s) = v.as_str() {
                                spec.replacements.push((k.clone(), s.to_string()));
                            }
                        }
                    }
                    if let Some(arr) = args.get("paragraph_edits").and_then(Value::as_array) {
                        for item in arr {
                            let idx =
                                item.get("index").and_then(Value::as_u64).ok_or_else(|| {
                                    anyhow::anyhow!("paragraph_edits.index required")
                                })? as usize;
                            let text = item
                                .get("text")
                                .and_then(Value::as_str)
                                .ok_or_else(|| anyhow::anyhow!("paragraph_edits.text required"))?;
                            spec.paragraph_edits.push((idx, text.to_string()));
                        }
                    }
                    if let Some(arr) = args.get("table_edits").and_then(Value::as_array) {
                        for item in arr {
                            let t = item.get("table").and_then(Value::as_u64).unwrap_or(0) as usize;
                            let r = item.get("row").and_then(Value::as_u64).unwrap_or(0) as usize;
                            let c = item.get("col").and_then(Value::as_u64).unwrap_or(0) as usize;
                            let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                            spec.table_edits.push((t, r, c, text.to_string()));
                        }
                    }
                    edit_docx_checked(&path, &output, &spec, strict)?
                }
                DocFormat::Xlsx => {
                    let mut spec = XlsxEditSpec {
                        dry_run,
                        ..Default::default()
                    };
                    if let Some(map) = args.get("cell_sets").and_then(Value::as_object) {
                        for (k, v) in map {
                            let val_str = match v {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            spec.cell_sets.push((k.clone(), val_str));
                        }
                    }
                    if let Some(arr) = args.get("append_rows").and_then(Value::as_array) {
                        for item in arr {
                            let sheet = item
                                .get("sheet")
                                .and_then(Value::as_str)
                                .ok_or_else(|| anyhow::anyhow!("append_rows.sheet required"))?;
                            let vals = item
                                .get("values")
                                .and_then(Value::as_array)
                                .ok_or_else(|| anyhow::anyhow!("append_rows.values required"))?
                                .iter()
                                .map(|v| match v {
                                    Value::String(s) => s.clone(),
                                    other => other.to_string(),
                                })
                                .collect();
                            spec.append_rows.push((sheet.to_string(), vals));
                        }
                    }
                    if let Some(arr) = args.get("add_sheets").and_then(Value::as_array) {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                spec.add_sheets.push(s.to_string());
                            }
                        }
                    }
                    edit_xlsx_checked(&path, &output, &spec, strict)?
                }
                DocFormat::Pptx => {
                    let mut spec = PptxEditSpec {
                        dry_run,
                        ..Default::default()
                    };
                    if let Some(map) = args.get("replacements").and_then(Value::as_object) {
                        for (k, v) in map {
                            if let Some(s) = v.as_str() {
                                spec.replacements.push((k.clone(), s.to_string()));
                            }
                        }
                    }
                    if let Some(arr) = args.get("slide_texts").and_then(Value::as_array) {
                        for item in arr {
                            let slide = item
                                .get("slide")
                                .and_then(Value::as_u64)
                                .ok_or_else(|| anyhow::anyhow!("slide_texts.slide required"))?
                                as usize;
                            let shape = item
                                .get("shape")
                                .and_then(Value::as_str)
                                .ok_or_else(|| anyhow::anyhow!("slide_texts.shape required"))?;
                            let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                            spec.shape_edits
                                .push((slide, shape.to_string(), text.to_string()));
                        }
                    }
                    if let Some(arr) = args.get("notes").and_then(Value::as_array) {
                        for item in arr {
                            let slide = item
                                .get("slide")
                                .and_then(Value::as_u64)
                                .ok_or_else(|| anyhow::anyhow!("notes.slide required"))?
                                as usize;
                            let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                            spec.notes_edits.push((slide, text.to_string()));
                        }
                    }
                    edit_pptx_checked(&path, &output, &spec, strict)?
                }
                DocFormat::Pdf => {
                    anyhow::bail!("use pdf_ops tool for PDF operations");
                }
            };
            Ok(serde_json::to_value(report)?)
        }
        "verify_document" => {
            let path = req_path(args, "path")?;
            let report = verify_document(&path)?;
            Ok(serde_json::to_value(report)?)
        }
        "diff_documents" => {
            let left = req_path(args, "left")?;
            let right = req_path(args, "right")?;
            let report = diff_documents(&left, &right)?;
            if args.get("format").and_then(Value::as_str) == Some("markdown") {
                Ok(Value::String(render_diff_markdown(&report)))
            } else {
                Ok(serde_json::to_value(report)?)
            }
        }
        "pdf_ops" => {
            let op = args
                .get("operation")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("operation required"))?;
            match op {
                "info" => {
                    let path = req_path(args, "path")?;
                    let res = inspect_document(&path)?;
                    Ok(serde_json::to_value(res)?)
                }
                "merge" => {
                    let inputs: Vec<PathBuf> = args
                        .get("inputs")
                        .and_then(Value::as_array)
                        .ok_or_else(|| anyhow::anyhow!("inputs array required"))?
                        .iter()
                        .filter_map(|v| v.as_str().map(PathBuf::from))
                        .collect();
                    let output = req_path(args, "output")?;
                    let pages = pdf_merge(&inputs, &output)?;
                    Ok(
                        json!({ "output": output, "merged_files": inputs.len(), "total_pages": pages }),
                    )
                }
                "split" => {
                    let path = req_path(args, "path")?;
                    let out_dir = req_path(args, "output_dir")?;
                    let files = pdf_split(&path, &out_dir)?;
                    Ok(json!({ "output_dir": out_dir, "files": files }))
                }
                "extract_pages" => {
                    let path = req_path(args, "path")?;
                    let pages = args
                        .get("pages")
                        .and_then(Value::as_str)
                        .ok_or_else(|| anyhow::anyhow!("pages required"))?;
                    let output = req_path(args, "output")?;
                    let count = pdf_extract_pages(&path, pages, &output)?;
                    Ok(json!({ "output": output, "extracted_pages": count }))
                }
                other => anyhow::bail!("unknown pdf_ops operation '{other}'"),
            }
        }
        "create_spreadsheet" => {
            let output = req_path(args, "output")?;
            if let Some(csv) = args.get("from_csv").and_then(Value::as_str) {
                let sheet_name = args
                    .get("sheet_name")
                    .and_then(Value::as_str)
                    .unwrap_or("Sheet1");
                create_xlsx_from_csv(&PathBuf::from(csv), &output, sheet_name)?;
                Ok(json!({ "output": output, "source": "csv", "sheet": sheet_name }))
            } else if let Some(sheets_val) = args.get("sheets") {
                let specs: Vec<CreateSheetSpec> = serde_json::from_value(sheets_val.clone())?;
                let count = specs.len();
                create_xlsx_from_specs(&output, &specs)?;
                Ok(json!({ "output": output, "sheets": count }))
            } else {
                anyhow::bail!("provide either 'sheets' or 'from_csv'")
            }
        }
        other => anyhow::bail!("unknown tool '{other}'"),
    }
}

fn req_path(args: &Value, key: &str) -> Result<PathBuf> {
    args.get(key)
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("missing required string argument '{key}'"))
}
