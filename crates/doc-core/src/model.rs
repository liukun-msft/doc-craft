use crate::error::{DocError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocFormat {
    Docx,
    Xlsx,
    Pptx,
    Pdf,
}

impl DocFormat {
    pub fn from_path(path: &Path) -> Result<Self> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "docx" => Ok(DocFormat::Docx),
            "xlsx" | "xlsm" => Ok(DocFormat::Xlsx),
            "pptx" => Ok(DocFormat::Pptx),
            "pdf" => Ok(DocFormat::Pdf),
            _ => Err(DocError::UnsupportedFormat(path.display().to_string())),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            DocFormat::Docx => "docx",
            DocFormat::Xlsx => "xlsx",
            DocFormat::Pptx => "pptx",
            DocFormat::Pdf => "pdf",
        }
    }
}

/// Unified inspection metadata returned by `inspect`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectResult {
    pub path: String,
    pub format: DocFormat,
    pub file_bytes: u64,
    pub summary: BTreeMap<String, serde_json::Value>,
    pub outline: Vec<String>,
    pub warnings: Vec<String>,
}

/// Slicing and output controls for `read` to keep Agent context small.
#[derive(Debug, Clone, Default)]
pub struct ReadOptions {
    pub pages: Option<String>,
    pub sheets: Option<String>,
    pub slides: Option<String>,
    pub max_chars: Option<usize>,
}

/// Unified document reading payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadResult {
    pub path: String,
    pub format: DocFormat,
    pub markdown: String,
    pub truncated: bool,
    pub total_chars: usize,
    pub data: serde_json::Value,
}

/// Parse a 1-based range filter like `"1-3,5"` into a sorted list of 1-based indices within `1..=max`.
pub fn parse_index_filter(spec: &str, max: usize) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((a, b)) = part.split_once('-') {
            let start: usize = a
                .trim()
                .parse()
                .map_err(|_| DocError::InvalidArgument(format!("invalid range start '{a}'")))?;
            let end: usize = b
                .trim()
                .parse()
                .map_err(|_| DocError::InvalidArgument(format!("invalid range end '{b}'")))?;
            if start == 0 || end == 0 || start > end {
                return Err(DocError::InvalidArgument(format!(
                    "invalid range '{part}' (expected 1-based start <= end)"
                )));
            }
            for idx in start..=end.min(max) {
                if !out.contains(&idx) {
                    out.push(idx);
                }
            }
        } else {
            let idx: usize = part
                .parse()
                .map_err(|_| DocError::InvalidArgument(format!("invalid index '{part}'")))?;
            if idx == 0 {
                return Err(DocError::InvalidArgument(
                    "indices are 1-based (must be >= 1)".into(),
                ));
            }
            if idx <= max && !out.contains(&idx) {
                out.push(idx);
            }
        }
    }
    Ok(out)
}

/// Parse a comma-separated list of sheet names.
pub fn parse_name_filter(spec: &str) -> Vec<String> {
    spec.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Truncate text cleanly at a UTF-8 char boundary when `max_chars` is set.
pub fn truncate_markdown(text: String, max_chars: Option<usize>) -> (String, bool, usize) {
    let total_chars = text.chars().count();
    let Some(limit) = max_chars else {
        return (text, false, total_chars);
    };
    if total_chars <= limit {
        return (text, false, total_chars);
    }
    let mut clipped: String = text.chars().take(limit).collect();
    clipped.push_str(&format!(
        "\n\n... [truncated {total_chars} -> {limit} chars; use --pages/--sheets/--slides to slice]"
    ));
    (clipped, true, total_chars)
}

/// Result returned by surgical edit commands.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditReport {
    pub path: String,
    pub output_path: String,
    pub format: DocFormat,
    pub dry_run: bool,
    pub changes: Vec<String>,
    pub formulas_recalculated: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<crate::verify::VerifyReport>,
}
