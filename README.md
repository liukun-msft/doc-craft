# doc-craft

**A tiny pure-Rust Office & PDF engine for AI agents — read, surgically edit, evaluate Excel formulas, diff, and lint DOCX / XLSX / PPTX / PDF. Zero LibreOffice, zero Python, zero cloud. CLI + MCP Server + Skill.**

[![CI](https://github.com/liukun-msft/doc-craft/actions/workflows/ci.yml/badge.svg)](https://github.com/liukun-msft/doc-craft/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/liukun-msft/doc-craft)](https://github.com/liukun-msft/doc-craft/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-100%25%20Pure%20Sync-orange.svg)](#architecture)

![doc-craft demo](docs/demo.gif)

---

## Why `doc-craft`?

AI coding agents (Claude Code, GitHub Copilot CLI, Codex, Cursor) constantly break Office documents:
- **Word templates fail silently** when `{{client_name}}` is split across multiple `<w:r><w:t>` XML runs.
- **Excel edits leave stale `<v>` caches**, `#DIV/0!`, circular refs, or hardcoded overrides inside formula columns because Python scripts don't evaluate formulas without LibreOffice.
- **PowerPoint slides visually collide or overflow** because agents paste paragraphs without checking EMU bounding boxes.
- **Heavy runtime stacks** (`Python + openpyxl + python-docx + pypdf + Poppler + LibreOffice`) weigh **~800 MB+** and take seconds just to boot.

`doc-craft` replaces the entire stack with a **single 2.01 MiB synchronous pure-Rust binary** — zero `tokio`, zero C libraries, zero LibreOffice, zero Python, zero cloud calls.

### Real Benchmarks (Reproducible via `doc-craft bench`)

Measured locally on Windows x64 (`doc-craft v1.0.0`, `--release`, 50 iterations):

| Metric | Python + LibreOffice + Poppler | `doc-craft` (Pure Rust) |
| --- | --- | --- |
| **Install Footprint** | ~800 MB – 1.2 GB | **2.01 MiB** single binary |
| **Runtime Dependencies** | Python, pip packages, JVM/LibreOffice, Poppler | **Zero** |
| **Cold Start (`--version`)** | ~150–400 ms (Python) / ~2–4 s (LibreOffice) | **22.6 ms** |
| **XLSX Inspect / Verify (DAG Formula Eval)** | ~1,500–3,000 ms (headless Calc) | **0.50 ms / 0.45 ms** |
| **XLSX Surgical Edit + Formula Recalc** | ~1,800–3,500 ms | **1.19 ms** |
| **DOCX Split-Run Edit / Verify** | ~80–250 ms | **0.55 ms / 0.35 ms** |
| **PPTX EMU Layout Lint (Overflow + Overlap)** | Requires rendering to PDF/PNG + Vision LLM | **0.42 ms** (deterministic!) |
| **PDF Inspect / Semantic Diff** | ~120–400 ms | **0.33 ms / 0.63 ms** |

> Run `doc-craft bench -n 50` on your own machine to reproduce every number above.

---

## 10-Second Quick Start

### Install Pre-built Binary

Download the latest archive for Linux x64, macOS (Apple Silicon / Intel), or Windows x64 from [GitHub Releases](https://github.com/liukun-msft/doc-craft/releases/latest) (verified with `SHA256SUMS.txt`), or build from source:

```bash
git clone https://github.com/liukun-msft/doc-craft.git
cd doc-craft
cargo install --path crates/cli
```

### Try It Immediately

```bash
# 1. Inspect structure & quick warnings (low token cost)
doc-craft inspect q4-model.xlsx --json

# 2. Slice large documents so you never blow up agent context
doc-craft read report.pdf --pages 1-3 --max-chars 8000
doc-craft read q4-model.xlsx --sheets Revenue,Summary

# 3. Deterministic verify / lint (CI & agent self-check gate: exits 2 on errors under --strict)
doc-craft verify q4-model.xlsx --strict
doc-craft verify board-deck.pptx --strict

# 4. Surgical edit with --strict atomic rollback protection
doc-craft edit q4-model.xlsx --set Revenue!B4=160 --set "Revenue!D5==(B5-C5)/B5" --strict
doc-craft edit proposal.docx --replace "{{client_name}}=Contoso Cloud" --strict

# 5. Semantic redline diff (terminal color, --markdown, or --json)
doc-craft diff q4-model-v1.xlsx q4-model-v2.xlsx --markdown
```

---

## 4 Core Capabilities

### 1. Deterministic Verification (`verify` / `lint`)

Catch silent spreadsheet, deck, document, and PDF bugs **before** handing files back to users:

```text
FAIL q4-model.xlsx [XLSX] — 1 error(s), 3 warning(s), 0 info
  [WARN]  Revenue!D5 (xlsx/formula-inconsistency): Hardcoded number (0.4) inside a formula column (3 formula rows in column D)
          fix: Replace hardcoded override with the column's formula pattern to avoid silent calculation drift.
  [ERROR] Revenue!D4 (xlsx/formula-error): Formula `=(B4-C4)/B4` evaluates to #DIV/0!
          fix: Ensure denominator is non-zero or guard with IFERROR(..., 0).
  [WARN]  Summary!B2 (xlsx/cache-drift): Cached value (99999) disagrees with recomputed value (420) for `=SUM(Revenue!B2:B5)`
          fix: Recalculate and refresh cached <v> values using `doc-craft edit`.
```

```text
FAIL board-deck.pptx [PPTX] — 2 error(s), 3 warning(s), 0 info
  [ERROR] Slide 1 / Summary Box (pptx/text-overflow): Text in 'Summary Box' (28pt, 287 chars) likely overflows box (~15 lines needed, ~1 fit)
          fix: Shorten text, reduce font size, or enlarge the text box height/width.
  [ERROR] Slide 2 / Left KPI Card & Right KPI Card (pptx/shape-overlap): Shapes 'Left KPI Card' and 'Right KPI Card' overlap by 61% of smaller shape area
          fix: Adjust x/y coordinates or widths so shapes do not collide visually.
```

- **XLSX**: Full 51-function DAG evaluator detecting `#DIV/0!`, `#REF!`, `#VALUE!`, `#NAME?`, `#N/A`, `#NUM!`, `#CYCLE!`, cached-vs-computed drift, hardcoded numbers inside formula columns, and empty sheets.
- **PPTX**: EMU geometry (`a:xfrm` `off`/`ext`) text-overflow estimation, non-background bounding-box intersection detection, out-of-bounds shapes, empty/residual placeholders, and broken OOXML relationships.
- **DOCX**: Unreplaced `{{...}}` / `[TBD]` / `[TODO]` placeholders across body/tables/headers/footers, heading hierarchy jumps (`H1 -> H3`), empty table cells, and dangling relationships.
- **PDF**: Corrupt xref/objects, encryption flags, image-only/scanned page detection (`0` text layer), and large embedded streams.

### 2. Style-Preserving Surgical Editing + Atomic `--strict` Guard (`edit`)

- **DOCX Split-Run Healing**: Automatically merges matches spanning fragmented `<w:r><w:t>` runs (e.g., `{{` + `client_name` + `}}`), writing the replacement into the first run so its `<w:rPr>` bold/font/color formatting stays untouched byte-for-byte.
- **XLSX Auto-Recalculation**: Updates cell values/formulas, appends rows, or adds sheets, evaluates the full cross-sheet dependency DAG with `formula-engine`, and patches refreshed `<v>` caches back into worksheet XML while preserving styles (`s="..."`).
- **Atomic `--strict` Rollback**: Validates the patched document in memory before writing; if any **new** Error-level diagnostic is introduced, `doc-craft` aborts and leaves the target file untouched.
- **Security Built In**: Zip-bomb protection (per-entry, total size, entry count, compression ratio limits), XML nesting depth cap, and sibling-temp atomic rename.

### 3. Semantic Redline Diff (`diff`)

Compare two versions of any Office or PDF document at the semantic level (values, formulas, paragraphs, table cells, slides, speaker notes, pages) in ANSI terminal color, `--markdown`, or `--json`:

```text
DIFF q4-model.xlsx -> q4-model-fixed.xlsx [XLSX] (+0 / -0 / ~4)
  Revenue!B4 (value changed)
    - 0
    + 160
  Revenue!D4 (value changed)
    - #DIV/0! [=(B4-C4)/B4]
    + 0.375 [=(B4-C4)/B4]
  Revenue!D5 (formula changed)
    - 0.4
    + 0.4 [=(B5-C5)/B5]
  Summary!B2 (value changed)
    - 99999 [=SUM(Revenue!B2:B5)]
    + 580 [=SUM(Revenue!B2:B5)]
```

### 4. Spreadsheet Creation & Pure-Rust PDF Toolkit (`create`, `pdf`)

```bash
doc-craft create forecast.xlsx --from-csv data.csv --sheet Forecast
doc-craft create forecast.xlsx --from-json sheets.json
doc-craft pdf info report.pdf --json
doc-craft pdf merge -o binder.pdf cover.pdf financials.pdf appendix.pdf
doc-craft pdf extract-pages binder.pdf --pages 1-2,5 -o summary.pdf
doc-craft pdf split binder.pdf -o pages/
```

---

## Agent & MCP Integration (Zero-Config)

`doc-craft` ships with a built-in pure-Rust **JSON-RPC 2.0 stdio MCP Server** (`doc-craft mcp`) exposing 7 typed tools:
`inspect_document`, `read_document`, `edit_document`, `verify_document`, `diff_documents`, `pdf_ops`, `create_spreadsheet`.

### One-Line MCP Config

```bash
# Claude Code / GitHub Copilot CLI / Cursor (JSON)
doc-craft mcp-config --client claude
doc-craft mcp-config --client copilot
doc-craft mcp-config --client cursor

# OpenAI Codex (TOML)
doc-craft mcp-config --client codex
```

<details>
<summary>MCP configuration snippets (Claude Code, Copilot CLI, Cursor, Codex)</summary>

**Claude Code / GitHub Copilot CLI / Cursor (`mcpServers`):**
```json
{
  "mcpServers": {
    "doc-craft": {
      "command": "doc-craft",
      "args": ["mcp"]
    }
  }
}
```

**OpenAI Codex (`~/.codex/config.toml`):**
```toml
[mcp_servers.doc-craft]
command = "doc-craft"
args = ["mcp"]
```

</details>

### Agent Skill (`SKILL.md`)

This repository includes a standard [`SKILL.md`](SKILL.md) ready for Claude Code, Copilot CLI, Codex, and Cursor. Print it from any installed binary via:

```bash
doc-craft skill print > ~/.claude/skills/doc-craft/SKILL.md
```

---

## Architecture

```mermaid
flowchart LR
    Agent["AI Agent / User<br/>(Claude Code · Copilot CLI · Codex · Cursor)"]
    CLI["crates/cli (doc-craft)<br/>CLI · stdio MCP Server · bench · SKILL.md"]
    Core["crates/doc-core<br/>Zip/XML Security · Atomic Writer<br/>DOCX · XLSX · PPTX · PDF<br/>4 Linters (verify) · Semantic Diff"]
    Formula["crates/formula-engine<br/>Lexer · AST Parser · DAG Toposort<br/>#CYCLE! Detection · 51 Excel Functions"]

    Agent -->|CLI / JSON-RPC 2.0 stdio| CLI
    CLI --> Core
    Core --> Formula
```

- **`crates/formula-engine`**: Pure-Rust Excel formula engine (`SUM`, `AVERAGE`, `COUNT`, `COUNTA`, `COUNTBLANK`, `MIN`, `MAX`, `MEDIAN`, `PRODUCT`, `ROUND`/`ROUNDUP`/`ROUNDDOWN`, `INT`, `ABS`, `SQRT`, `POWER`, `MOD`, `IF`/`IFS`/`IFERROR`/`IFNA`, `AND`/`OR`/`NOT`/`TRUE`/`FALSE`, `SUMIF`/`SUMIFS`/`COUNTIF`/`COUNTIFS`/`AVERAGEIF`, `VLOOKUP`/`HLOOKUP`/`XLOOKUP`/`INDEX`/`MATCH`, `LEN`/`LEFT`/`RIGHT`/`MID`/`UPPER`/`LOWER`/`TRIM`/`CONCAT`/`CONCATENATE`/`SUBSTITUTE`/`TEXT`, `NPV`/`PMT`/`FV`/`PV`).
- **`crates/doc-core`**: Unified IR, zip-bomb & XML-depth guards, atomic file writer, surgical OOXML XML patcher, DOCX/XLSX/PPTX/PDF readers/editors, 4 deterministic linters, and semantic diff engine.
- **`crates/cli`**: Single 2.01 MiB binary providing CLI, stdio MCP Server, `bench`, `mcp-config`, and embedded `SKILL.md`.

---

## Sister Projects by [@liukun-msft](https://github.com/liukun-msft)

- [**pg-tap**](https://github.com/liukun-msft/pg-tap) — Zero-intrusion PostgreSQL wire-protocol debugging proxy in Rust with real-time TUI, slow-query & N+1 detection, and fault injection.
- [**amqp-in-rust**](https://github.com/liukun-msft/amqp-in-rust) — Clean, lightweight AMQP 1.0 broker & protocol implementation in pure Rust.
- [**mqtt-in-rust**](https://github.com/liukun-msft/mqtt-in-rust) — Pure-Rust MQTT 3.1.1 & 5.0 dev broker with real-time traffic inspection and TUI.
- [**awesome-ai-landscape**](https://github.com/liukun-msft/awesome-ai-landscape) — Curated landscape of AI agents, MCP servers, and developer tooling.

## License

MIT © 2026 [Kun Liu](LICENSE)
