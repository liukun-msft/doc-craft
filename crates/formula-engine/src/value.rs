use serde::{Deserialize, Serialize};
use std::fmt;

/// Standard Excel formula errors plus `#CYCLE!` for circular references.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FormulaError {
    Div0,
    Ref,
    Value,
    Name,
    Na,
    Num,
    Cycle,
}

impl FormulaError {
    pub fn as_str(&self) -> &'static str {
        match self {
            FormulaError::Div0 => "#DIV/0!",
            FormulaError::Ref => "#REF!",
            FormulaError::Value => "#VALUE!",
            FormulaError::Name => "#NAME?",
            FormulaError::Na => "#N/A",
            FormulaError::Num => "#NUM!",
            FormulaError::Cycle => "#CYCLE!",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_uppercase().as_str() {
            "#DIV/0!" => Some(FormulaError::Div0),
            "#REF!" => Some(FormulaError::Ref),
            "#VALUE!" => Some(FormulaError::Value),
            "#NAME?" => Some(FormulaError::Name),
            "#N/A" => Some(FormulaError::Na),
            "#NUM!" => Some(FormulaError::Num),
            "#CYCLE!" => Some(FormulaError::Cycle),
            _ => None,
        }
    }
}

impl fmt::Display for FormulaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Runtime value of an Excel cell or evaluated expression.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
pub enum CellValue {
    Empty,
    Number(f64),
    Text(String),
    Bool(bool),
    Error(FormulaError),
}

impl CellValue {
    pub fn is_empty(&self) -> bool {
        matches!(self, CellValue::Empty)
    }

    pub fn is_error(&self) -> bool {
        matches!(self, CellValue::Error(_))
    }

    pub fn as_error(&self) -> Option<FormulaError> {
        match self {
            CellValue::Error(e) => Some(*e),
            _ => None,
        }
    }

    /// Excel scalar numeric coercion (used by arithmetic operators and numeric arguments).
    pub fn to_number(&self) -> Result<f64, FormulaError> {
        match self {
            CellValue::Empty => Ok(0.0),
            CellValue::Number(n) => {
                if n.is_finite() {
                    Ok(*n)
                } else {
                    Err(FormulaError::Num)
                }
            }
            CellValue::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            CellValue::Text(s) => {
                let t = s.trim();
                if t.is_empty() {
                    Err(FormulaError::Value)
                } else {
                    t.parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .ok_or(FormulaError::Value)
                }
            }
            CellValue::Error(e) => Err(*e),
        }
    }

    /// Excel boolean coercion.
    pub fn to_bool(&self) -> Result<bool, FormulaError> {
        match self {
            CellValue::Empty => Ok(false),
            CellValue::Bool(b) => Ok(*b),
            CellValue::Number(n) => Ok(*n != 0.0),
            CellValue::Text(s) => match s.trim().to_ascii_uppercase().as_str() {
                "TRUE" => Ok(true),
                "FALSE" => Ok(false),
                _ => Err(FormulaError::Value),
            },
            CellValue::Error(e) => Err(*e),
        }
    }

    /// Excel string coercion (used by `&` and text functions).
    pub fn to_text(&self) -> Result<String, FormulaError> {
        match self {
            CellValue::Empty => Ok(String::new()),
            CellValue::Number(n) => Ok(format_number(*n)),
            CellValue::Text(s) => Ok(s.clone()),
            CellValue::Bool(b) => Ok(if *b {
                "TRUE".to_string()
            } else {
                "FALSE".to_string()
            }),
            CellValue::Error(e) => Err(*e),
        }
    }

    /// Render a value for display / cached XML text.
    pub fn to_display_string(&self) -> String {
        match self {
            CellValue::Empty => String::new(),
            CellValue::Number(n) => format_number(*n),
            CellValue::Text(s) => s.clone(),
            CellValue::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
            CellValue::Error(e) => e.as_str().to_string(),
        }
    }

    /// Check approximate equality for comparing cached vs computed values.
    pub fn approx_eq(&self, other: &CellValue, eps: f64) -> bool {
        match (self, other) {
            (CellValue::Empty, CellValue::Empty) => true,
            (CellValue::Empty, CellValue::Number(n)) | (CellValue::Number(n), CellValue::Empty) => {
                n.abs() <= eps
            }
            (CellValue::Empty, CellValue::Text(s)) | (CellValue::Text(s), CellValue::Empty) => {
                s.is_empty()
            }
            (CellValue::Number(a), CellValue::Number(b)) => {
                let diff = (a - b).abs();
                diff <= eps || diff <= eps * a.abs().max(b.abs())
            }
            (CellValue::Text(a), CellValue::Text(b)) => a == b,
            (CellValue::Bool(a), CellValue::Bool(b)) => a == b,
            (CellValue::Error(a), CellValue::Error(b)) => a == b,
            _ => false,
        }
    }

    /// Excel comparison ordering (case-insensitive for strings, Number < Text < Bool).
    pub fn excel_cmp(&self, other: &CellValue) -> Result<std::cmp::Ordering, FormulaError> {
        use std::cmp::Ordering;
        if let CellValue::Error(e) = self {
            return Err(*e);
        }
        if let CellValue::Error(e) = other {
            return Err(*e);
        }
        match (self, other) {
            (CellValue::Empty, CellValue::Empty) => Ok(Ordering::Equal),
            (CellValue::Empty, CellValue::Number(b)) => Ok(0.0_f64.total_cmp(b)),
            (CellValue::Number(a), CellValue::Empty) => Ok(a.total_cmp(&0.0)),
            (CellValue::Empty, CellValue::Text(b)) => Ok("".cmp(b.as_str())),
            (CellValue::Text(a), CellValue::Empty) => Ok(a.as_str().cmp("")),
            (CellValue::Empty, CellValue::Bool(b)) => Ok(false.cmp(b)),
            (CellValue::Bool(a), CellValue::Empty) => Ok(a.cmp(&false)),
            (CellValue::Number(a), CellValue::Number(b)) => {
                if (a - b).abs() <= 1e-12 * a.abs().max(b.abs()).max(1.0) {
                    Ok(Ordering::Equal)
                } else {
                    Ok(a.total_cmp(b))
                }
            }
            (CellValue::Text(a), CellValue::Text(b)) => {
                Ok(a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()))
            }
            (CellValue::Bool(a), CellValue::Bool(b)) => Ok(a.cmp(b)),
            (CellValue::Number(_), CellValue::Text(_)) => Ok(Ordering::Less),
            (CellValue::Text(_), CellValue::Number(_)) => Ok(Ordering::Greater),
            (CellValue::Number(_), CellValue::Bool(_)) => Ok(Ordering::Less),
            (CellValue::Bool(_), CellValue::Number(_)) => Ok(Ordering::Greater),
            (CellValue::Text(_), CellValue::Bool(_)) => Ok(Ordering::Less),
            (CellValue::Bool(_), CellValue::Text(_)) => Ok(Ordering::Greater),
            (CellValue::Error(_), _) | (_, CellValue::Error(_)) => unreachable!(),
        }
    }
}

impl fmt::Display for CellValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_display_string())
    }
}

pub fn format_number(n: f64) -> String {
    if !n.is_finite() {
        return "#NUM!".to_string();
    }
    let clean = if n == 0.0 { 0.0 } else { n };
    if clean.fract().abs() < 1e-12 && clean.abs() < 1e15 {
        format!("{}", clean.round() as i64)
    } else {
        // Trim floating-point noise like 0.30000000000000004
        let s = format!("{clean:.10}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        if s == "-0" {
            "0".to_string()
        } else {
            s.to_string()
        }
    }
}
