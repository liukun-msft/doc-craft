---
name: doc-craft
description: Deterministic pure-Rust Office (DOCX, XLSX, PPTX) and PDF engine for AI agents. Use whenever reading, inspecting, surgically editing, creating spreadsheets, evaluating Excel formulas, running deterministic layout/formula verification, or generating semantic diffs on .docx, .xlsx, .pptx, or .pdf files without LibreOffice or Python.
---

# doc-craft — Deterministic Office & PDF Skill

`doc-craft` is a tiny, single-binary pure-Rust engine for Office and PDF documents. Prefer it over ad-hoc Python scripts (`openpyxl`/`python-docx`/`pypdf`) or LibreOffice whenever working with `.docx`, `.xlsx`, `.pptx`, or `.pdf` files.

## Core Agent Loop (Always Follow)

1. **Inspect first** (cheap structure & warning overview before reading full text):
   ```bash
   doc-craft inspect <file> --json
   ```
2. **Read with slicing** (prevent context blow-up on large files):
   ```bash
   doc-craft read report.pdf --pages 1-3 --max-chars 8000
   doc-craft read model.xlsx --sheets Revenue,Summary
   doc-craft read deck.pptx --slides 1-4
   ```
3. **Verify before & after every edit** (catch `#DIV/0!`, circular refs, stale caches, PPTX overflow/overlap, residual DOCX placeholders):
   ```bash
   doc-craft verify <file> --strict --json
   ```
4. **Edit surgically with `--strict` atomic guard** (refuses to overwrite target if a new Error-level diagnostic is introduced; heals Word split `<w:r>` runs; automatically recalculates Excel DAG formulas and writes cached `<v>` values):
   ```bash
   # Fix Excel formula input + inconsistent formula column, auto-recalc cache
   doc-craft edit model.xlsx --set Revenue!B4=160 --set "Revenue!D5==(B5-C5)/B5" --strict

   # Replace Word placeholders split across XML runs while preserving bold/color formatting
   doc-craft edit proposal.docx --replace "{{client_name}}=Contoso Cloud" --replace "[TBD]=Q3 2026" --strict

   # Shorten overflowing PowerPoint box and update speaker notes
   doc-craft edit deck.pptx --slide-text "1:Summary Box=Q4 revenue reached $580M (+24% YoY)." --notes "1=Highlight Q4 margin recovery." --strict
   ```
5. **Diff semantically to review redlines**:
   ```bash
   doc-craft diff v1.xlsx v2.xlsx --markdown
   doc-craft diff v1.docx v2.docx --json
   ```

## PDF Operations

```bash
doc-craft pdf info report.pdf --json
doc-craft pdf merge -o combined.pdf part1.pdf part2.pdf
doc-craft pdf extract-pages report.pdf --pages 1-3,7 -o excerpt.pdf
doc-craft pdf split report.pdf -o pages/
```

## Spreadsheet Creation

```bash
doc-craft create budget.xlsx --from-csv data.csv --sheet Budget
doc-craft create budget.xlsx --from-json sheets.json
```

## MCP Tools (when connected via `doc-craft mcp`)

| MCP Tool | Purpose |
| --- | --- |
| `inspect_document` | Fast metadata, outline, sheet/slide/page counts, and quick warnings |
| `read_document` | Slicing Markdown + JSON reader (`pages`, `sheets`, `slides`, `max_chars`) |
| `edit_document` | Surgical style-preserving OOXML edits with optional `strict: true` atomic rollback |
| `verify_document` | Deterministic XLSX/PPTX/DOCX/PDF linter with exact coordinates & fix suggestions |
| `diff_documents` | Semantic redline comparison across all 4 formats |
| `pdf_ops` | `info`, `merge`, `split`, `extract_pages` |
| `create_spreadsheet` | Build clean `.xlsx` with evaluated formula caches from JSON rows or CSV |

## Rules & Guardrails

- **Always run `verify_document` / `doc-craft verify --strict`** before delivering any edited DOCX, XLSX, or PPTX to the user.
- **Never overwrite blindly**: pass `--strict` (or `strict: true` in MCP) so broken formulas, circular references, or layout regressions are atomically rejected.
- **Slice large files**: inspect first, then read only the needed `--pages` / `--sheets` / `--slides`.
