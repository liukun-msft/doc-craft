# Changelog

All notable changes to `doc-craft` will be documented in this file.

## [1.0.0] - 2026-12-30

### Added
- **Pure-Rust Formula Engine (`crates/formula-engine`)**:
  - Lexer, recursive-descent AST parser, DAG topological evaluation, circular reference detection (`#CYCLE!`), and 51 commercial/financial/statistical/logical/lookup/text Excel functions.
  - Standard Excel error types and propagation (`#DIV/0!`, `#REF!`, `#VALUE!`, `#NAME?`, `#N/A`, `#NUM!`, `#CYCLE!`) verified with `proptest`.
- **Deterministic Document Engine (`crates/doc-core`)**:
  - Unified `inspect` and slicing `read` (`--pages`, `--sheets`, `--slides`, `--max-chars`) for DOCX, XLSX, PPTX, and PDF.
  - Surgical OOXML editing (`edit`): heals Word split `<w:r>` XML runs while preserving `<w:rPr>` formatting; recalculates Excel DAG formulas and writes refreshed `<v>` caches; updates PPTX slide shapes and speaker notes.
  - Security hardening: zip-bomb guards (entry/total/count/ratio limits), XML nesting depth cap, and atomic file replacement with `--dry-run`.
  - Pure-Rust `create` for XLSX from JSON/CSV and PDF `info` / `merge` / `split` / `extract-pages`.
  - **Deterministic Verification (`verify` / `lint`)**:
    - XLSX: formula errors, circular refs, cached-vs-computed drift, hardcoded overrides in formula columns, empty sheets.
    - PPTX: EMU text-overflow estimation, non-background shape overlap detection, out-of-bounds shapes, empty/residual placeholders, broken OOXML relationships.
    - DOCX: residual placeholders (`{{...}}`, `[TBD]`, `[TODO]`), heading-level jumps, empty table cells, broken relationships.
    - PDF: corrupt structure, encryption, scanned/image-only page detection, large embedded streams.
    - Atomic `edit --strict`: refuses to overwrite the target file if any new Error-level diagnostic is introduced.
  - **Semantic Redline Diff (`diff`)** for DOCX, XLSX, PPTX, and PDF with ANSI terminal, `--json`, and `--markdown` outputs.
- **CLI, Native MCP Server & Agent Ecosystem (`crates/cli`)**:
  - Built-in pure-Rust stdio JSON-RPC 2.0 MCP Server (`doc-craft mcp`) exposing 7 typed tools (`inspect_document`, `read_document`, `edit_document`, `verify_document`, `diff_documents`, `pdf_ops`, `create_spreadsheet`).
  - Plug-and-play `SKILL.md` (`doc-craft skill print`), one-line `doc-craft mcp-config`, and reproducible `doc-craft bench`.
  - Cross-platform CI, 4-platform GitHub Release automation (`SHA256SUMS.txt`), and automated VHS demo GIF workflow.
