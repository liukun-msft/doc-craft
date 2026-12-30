mod bench;
mod mcp;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use doc_core::docx::DocxEditSpec;
use doc_core::model::{DocFormat, ReadOptions};
use doc_core::pdf::{pdf_extract_pages, pdf_merge, pdf_split};
use doc_core::pptx::PptxEditSpec;
use doc_core::xlsx::{
    create_xlsx_from_csv, create_xlsx_from_specs, eval_xlsx_file, CreateSheetSpec, XlsxEditSpec,
};
use doc_core::{
    diff_documents, edit_docx_checked, edit_pptx_checked, edit_xlsx_checked, inspect_document,
    read_document, render_diff_markdown, render_diff_terminal, render_verify_terminal,
    verify_document,
};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "doc-craft",
    version,
    about = "Tiny pure-Rust Office & PDF engine for AI agents — read, surgically edit, evaluate Excel formulas, diff, and lint DOCX / XLSX / PPTX / PDF."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Inspect document structure, outline, sheet/slide/page counts, and quick warnings
    Inspect {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Read document content as compact LLM-friendly Markdown or JSON (supports slicing)
    Read {
        path: PathBuf,
        #[arg(long)]
        pages: Option<String>,
        #[arg(long)]
        sheets: Option<String>,
        #[arg(long)]
        slides: Option<String>,
        #[arg(long)]
        max_chars: Option<usize>,
        #[arg(long)]
        json: bool,
    },
    /// Surgically edit DOCX / XLSX / PPTX while preserving formatting and recalculating formulas
    Edit {
        path: PathBuf,
        /// Optional output path (defaults to atomic in-place replacement)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Replace text/placeholder (DOCX/PPTX): key=value (repeatable)
        #[arg(long = "replace")]
        replaces: Vec<String>,
        /// Set XLSX cell value or =formula: Sheet1!B5=1200 (repeatable)
        #[arg(long = "set")]
        sets: Vec<String>,
        /// Append XLSX row: Sheet1=v1,v2,v3 (repeatable)
        #[arg(long = "append-row")]
        append_rows: Vec<String>,
        /// Add a new XLSX sheet (repeatable)
        #[arg(long = "add-sheet")]
        add_sheets: Vec<String>,
        /// Update DOCX paragraph by 0-based index: idx=text (repeatable)
        #[arg(long = "paragraph")]
        paragraphs: Vec<String>,
        /// Update DOCX table cell: table:row:col=text (repeatable)
        #[arg(long = "table-cell")]
        table_cells: Vec<String>,
        /// Update PPTX slide shape text: slide:shape=text (repeatable)
        #[arg(long = "slide-text")]
        slide_texts: Vec<String>,
        /// Update PPTX speaker notes: slide=text (repeatable)
        #[arg(long = "notes")]
        notes: Vec<String>,
        /// Validate and report changes without writing to disk
        #[arg(long)]
        dry_run: bool,
        /// Run deterministic verification after editing; refuse to overwrite if any new Error is introduced
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        json: bool,
    },
    /// Run deterministic verification / linting on DOCX / XLSX / PPTX / PDF (alias: lint)
    #[command(alias = "lint")]
    Verify {
        path: PathBuf,
        /// Output machine-readable JSON diagnostics
        #[arg(long)]
        json: bool,
        /// Exit non-zero if any Error (or Warning when --fail-on-warn is set) is found
        #[arg(long)]
        strict: bool,
        /// Treat warnings as failures under --strict
        #[arg(long)]
        fail_on_warn: bool,
        /// Disable ANSI colors
        #[arg(long)]
        no_color: bool,
    },
    /// Semantic redline diff between two DOCX / XLSX / PPTX / PDF documents
    Diff {
        left: PathBuf,
        right: PathBuf,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        markdown: bool,
        #[arg(long)]
        no_color: bool,
    },
    /// Evaluate all formulas in an XLSX workbook and display computed values, errors, cycles, and cache drifts
    Eval {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Create a clean XLSX spreadsheet from a JSON or CSV input file
    Create {
        /// Output .xlsx path
        output: PathBuf,
        /// Input JSON file ([{ "name": "Sheet1", "rows": [...] }])
        #[arg(long)]
        from_json: Option<PathBuf>,
        /// Input CSV file
        #[arg(long)]
        from_csv: Option<PathBuf>,
        /// Sheet name when importing CSV
        #[arg(long, default_value = "Sheet1")]
        sheet: String,
    },
    /// PDF operations (info, merge, split, extract-pages)
    Pdf {
        #[command(subcommand)]
        op: PdfCommands,
    },
    /// Start built-in pure-Rust JSON-RPC 2.0 MCP Server over stdio
    Mcp,
    /// Print ready-to-paste MCP server configuration for Claude Code, Copilot CLI, Codex, or Cursor
    McpConfig {
        #[arg(long, value_enum, default_value_t = McpClient::Generic)]
        client: McpClient,
    },
    /// Agent Skill integration commands
    Skill {
        #[command(subcommand)]
        op: SkillCommands,
    },
    /// Benchmark inspect / verify / edit / diff across DOCX / XLSX / PPTX / PDF and report binary size
    Bench {
        #[arg(short = 'n', long, default_value_t = 20)]
        iterations: usize,
        #[arg(long)]
        json: bool,
    },
    /// Generate realistic sample DOCX/XLSX/PPTX/PDF documents in a directory for demos and testing
    #[command(hide = true)]
    DemoFixtures { dir: PathBuf },
}

#[derive(Clone, Copy, ValueEnum)]
enum McpClient {
    Generic,
    Claude,
    Copilot,
    Cursor,
    Codex,
}

#[derive(Subcommand)]
enum SkillCommands {
    /// Print the embedded SKILL.md to stdout
    Print,
}

#[derive(Subcommand)]
enum PdfCommands {
    /// Display PDF metadata, page count, encryption, outline, and scanned-page detection
    Info {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Merge multiple PDF files into one
    Merge {
        #[arg(short, long)]
        output: PathBuf,
        inputs: Vec<PathBuf>,
    },
    /// Split a PDF into single-page PDFs inside an output directory
    Split {
        path: PathBuf,
        #[arg(short, long)]
        output_dir: PathBuf,
    },
    /// Extract selected 1-based pages (e.g. "1-3,5") into a new PDF
    ExtractPages {
        path: PathBuf,
        #[arg(long)]
        pages: String,
        #[arg(short, long)]
        output: PathBuf,
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Inspect { path, json } => {
            cmd_inspect(&path, json)?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Read {
            path,
            pages,
            sheets,
            slides,
            max_chars,
            json,
        } => {
            let opts = ReadOptions {
                pages,
                sheets,
                slides,
                max_chars,
            };
            let res = read_document(&path, &opts)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                println!("{}", res.markdown);
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Edit {
            path,
            output,
            replaces,
            sets,
            append_rows,
            add_sheets,
            paragraphs,
            table_cells,
            slide_texts,
            notes,
            dry_run,
            strict,
            json,
        } => {
            let out_path = output.unwrap_or_else(|| path.clone());
            let fmt = DocFormat::from_path(&path)?;
            let report = match fmt {
                DocFormat::Docx => {
                    let mut spec = DocxEditSpec {
                        dry_run,
                        ..Default::default()
                    };
                    for item in replaces {
                        let (k, v) = split_kv(&item)?;
                        spec.replacements.push((k, v));
                    }
                    for item in paragraphs {
                        let (k, v) = split_kv(&item)?;
                        let idx: usize = k.parse().context("paragraph index must be integer")?;
                        spec.paragraph_edits.push((idx, v));
                    }
                    for item in table_cells {
                        let (k, v) = split_kv(&item)?;
                        let parts: Vec<&str> = k.split(':').collect();
                        if parts.len() != 3 {
                            bail!("expected table:row:col=value, got '{item}'");
                        }
                        spec.table_edits.push((
                            parts[0].parse()?,
                            parts[1].parse()?,
                            parts[2].parse()?,
                            v,
                        ));
                    }
                    edit_docx_checked(&path, &out_path, &spec, strict)?
                }
                DocFormat::Xlsx => {
                    let mut spec = XlsxEditSpec {
                        add_sheets,
                        dry_run,
                        ..Default::default()
                    };
                    for item in sets {
                        let (k, v) = split_kv(&item)?;
                        spec.cell_sets.push((k, v));
                    }
                    for item in append_rows {
                        let (sheet, vals) = split_kv(&item)?;
                        let row: Vec<String> = vals.split(',').map(|s| s.to_string()).collect();
                        spec.append_rows.push((sheet, row));
                    }
                    edit_xlsx_checked(&path, &out_path, &spec, strict)?
                }
                DocFormat::Pptx => {
                    let mut spec = PptxEditSpec {
                        dry_run,
                        ..Default::default()
                    };
                    for item in replaces {
                        let (k, v) = split_kv(&item)?;
                        spec.replacements.push((k, v));
                    }
                    for item in slide_texts {
                        let (k, v) = split_kv(&item)?;
                        let (s, shape) = k.split_once(':').context("expected slide:shape=text")?;
                        spec.shape_edits.push((s.parse()?, shape.to_string(), v));
                    }
                    for item in notes {
                        let (k, v) = split_kv(&item)?;
                        spec.notes_edits.push((k.parse()?, v));
                    }
                    edit_pptx_checked(&path, &out_path, &spec, strict)?
                }
                DocFormat::Pdf => {
                    bail!(
                        "use `doc-craft pdf <info|merge|split|extract-pages>` for PDF operations"
                    );
                }
            };

            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let verb = if report.dry_run {
                    "Dry-run validated"
                } else {
                    "Updated"
                };
                println!(
                    "{verb} {} ({} change(s), {} formula(s) recalculated)",
                    report.output_path,
                    report.changes.len(),
                    report.formulas_recalculated
                );
                for c in &report.changes {
                    println!("  - {c}");
                }
                if let Some(ref vr) = report.verification {
                    let use_color = std::io::stdout().is_terminal();
                    println!("{}", render_verify_terminal(vr, use_color));
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Verify {
            path,
            json,
            strict,
            fail_on_warn,
            no_color,
        } => {
            let report = verify_document(&path)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let use_color = !no_color && std::io::stdout().is_terminal();
                println!("{}", render_verify_terminal(&report, use_color));
            }
            let failed = report.error_count > 0 || (fail_on_warn && report.warning_count > 0);
            if strict && failed {
                Ok(ExitCode::from(2))
            } else {
                Ok(ExitCode::SUCCESS)
            }
        }
        Commands::Diff {
            left,
            right,
            json,
            markdown,
            no_color,
        } => {
            let report = diff_documents(&left, &right)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if markdown {
                println!("{}", render_diff_markdown(&report));
            } else {
                let use_color = !no_color && std::io::stdout().is_terminal();
                println!("{}", render_diff_terminal(&report, use_color));
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Eval { path, json } => {
            let report = eval_xlsx_file(&path)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Evaluated {} formula(s): {} error(s), {} cycle(s), {} cache drift(s)",
                    report.formula_count,
                    report.errors.len(),
                    report.cycles.len(),
                    report.drifts.len()
                );
                for (cell, val) in &report.computed {
                    println!("  {cell} = {val}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Create {
            output,
            from_json,
            from_csv,
            sheet,
        } => {
            if let Some(json_path) = from_json {
                let raw = std::fs::read_to_string(&json_path)?;
                let specs: Vec<CreateSheetSpec> = serde_json::from_str(&raw)
                    .context("JSON must be an array of { name, rows } sheet objects")?;
                create_xlsx_from_specs(&output, &specs)?;
                println!("Created {} ({} sheet(s))", output.display(), specs.len());
            } else if let Some(csv_path) = from_csv {
                create_xlsx_from_csv(&csv_path, &output, &sheet)?;
                println!("Created {} from CSV (sheet '{}')", output.display(), sheet);
            } else {
                bail!("provide either --from-json <file> or --from-csv <file>");
            }
            Ok(ExitCode::SUCCESS)
        }
        Commands::Pdf { op } => match op {
            PdfCommands::Info { path, json } => {
                cmd_inspect(&path, json)?;
                Ok(ExitCode::SUCCESS)
            }
            PdfCommands::Merge { output, inputs } => {
                let pages = pdf_merge(&inputs, &output)?;
                println!(
                    "Merged {} files -> {} ({pages} pages)",
                    inputs.len(),
                    output.display()
                );
                Ok(ExitCode::SUCCESS)
            }
            PdfCommands::Split { path, output_dir } => {
                let files = pdf_split(&path, &output_dir)?;
                println!(
                    "Split {} into {} files in {}",
                    path.display(),
                    files.len(),
                    output_dir.display()
                );
                Ok(ExitCode::SUCCESS)
            }
            PdfCommands::ExtractPages {
                path,
                pages,
                output,
            } => {
                let count = pdf_extract_pages(&path, &pages, &output)?;
                println!("Extracted {count} page(s) -> {}", output.display());
                Ok(ExitCode::SUCCESS)
            }
        },
        Commands::Mcp => {
            mcp::run_mcp_stdio()?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::McpConfig { client } => {
            print_mcp_config(client)?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Skill { op } => match op {
            SkillCommands::Print => {
                print!("{}", include_str!("../../../SKILL.md"));
                Ok(ExitCode::SUCCESS)
            }
        },
        Commands::Bench { iterations, json } => {
            bench::run_bench(iterations, json)?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::DemoFixtures { dir } => {
            bench::write_demo_fixtures(&dir)?;
            println!("Wrote demo fixtures to {}", dir.display());
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn print_mcp_config(client: McpClient) -> Result<()> {
    match client {
        McpClient::Codex => {
            println!("[mcp_servers.doc-craft]\ncommand = \"doc-craft\"\nargs = [\"mcp\"]");
        }
        McpClient::Copilot | McpClient::Claude | McpClient::Cursor | McpClient::Generic => {
            let cfg = serde_json::json!({
                "mcpServers": {
                    "doc-craft": {
                        "command": "doc-craft",
                        "args": ["mcp"]
                    }
                }
            });
            println!("{}", serde_json::to_string_pretty(&cfg)?);
        }
    }
    Ok(())
}

fn cmd_inspect(path: &Path, json: bool) -> Result<()> {
    let res = inspect_document(path)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        println!(
            "{} [{}] ({} bytes)",
            res.path,
            res.format.as_str().to_uppercase(),
            res.file_bytes
        );
        for (k, v) in &res.summary {
            if !v.is_array() && !v.is_object() {
                println!("  {k}: {v}");
            }
        }
        if !res.outline.is_empty() {
            println!("Outline:");
            for item in &res.outline {
                println!("  {item}");
            }
        }
        if !res.warnings.is_empty() {
            println!("Warnings:");
            for w in &res.warnings {
                println!("  ! {w}");
            }
        }
    }
    Ok(())
}

fn split_kv(s: &str) -> Result<(String, String)> {
    let (k, v) = s
        .split_once('=')
        .with_context(|| format!("expected key=value, got '{s}'"))?;
    Ok((k.to_string(), v.to_string()))
}
