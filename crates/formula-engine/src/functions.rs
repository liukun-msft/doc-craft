use crate::ast::Expr;
use crate::eval::EvalContext;
use crate::value::{format_number, CellValue, FormulaError};
use std::cmp::Ordering;

/// Evaluate a built-in Excel function call.
pub fn call_function(name: &str, args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    match name {
        // --- Math & Statistical (17) ---
        "SUM" => fn_sum(args, ctx),
        "AVERAGE" => fn_average(args, ctx),
        "COUNT" => fn_count(args, ctx),
        "COUNTA" => fn_counta(args, ctx),
        "COUNTBLANK" => fn_countblank(args, ctx),
        "MIN" => fn_min_max(args, ctx, true),
        "MAX" => fn_min_max(args, ctx, false),
        "MEDIAN" => fn_median(args, ctx),
        "PRODUCT" => fn_product(args, ctx),
        "ROUND" => fn_round(args, ctx, RoundMode::Nearest),
        "ROUNDUP" => fn_round(args, ctx, RoundMode::Up),
        "ROUNDDOWN" => fn_round(args, ctx, RoundMode::Down),
        "INT" => fn_unary_num(args, ctx, |n| Ok(n.floor())),
        "ABS" => fn_unary_num(args, ctx, |n| Ok(n.abs())),
        "SQRT" => fn_unary_num(args, ctx, |n| {
            if n < 0.0 {
                Err(FormulaError::Num)
            } else {
                Ok(n.sqrt())
            }
        }),
        "POWER" => fn_power(args, ctx),
        "MOD" => fn_mod(args, ctx),

        // --- Logical (9) ---
        "IF" => fn_if(args, ctx),
        "IFS" => fn_ifs(args, ctx),
        "IFERROR" => fn_iferror(args, ctx),
        "IFNA" => fn_ifna(args, ctx),
        "AND" => fn_and_or(args, ctx, true),
        "OR" => fn_and_or(args, ctx, false),
        "NOT" => fn_not(args, ctx),
        "TRUE" => CellValue::Bool(true),
        "FALSE" => CellValue::Bool(false),

        // --- Conditional Aggregation (5) ---
        "SUMIF" => fn_sumif(args, ctx),
        "SUMIFS" => fn_sumifs(args, ctx),
        "COUNTIF" => fn_countif(args, ctx),
        "COUNTIFS" => fn_countifs(args, ctx),
        "AVERAGEIF" => fn_averageif(args, ctx),

        // --- Lookup (5) ---
        "VLOOKUP" => fn_vlookup(args, ctx),
        "HLOOKUP" => fn_hlookup(args, ctx),
        "XLOOKUP" => fn_xlookup(args, ctx),
        "INDEX" => fn_index(args, ctx),
        "MATCH" => fn_match(args, ctx),

        // --- Text (11) ---
        "LEN" => fn_len(args, ctx),
        "LEFT" => fn_left_right(args, ctx, true),
        "RIGHT" => fn_left_right(args, ctx, false),
        "MID" => fn_mid(args, ctx),
        "UPPER" => fn_text_transform(args, ctx, |s| s.to_uppercase()),
        "LOWER" => fn_text_transform(args, ctx, |s| s.to_lowercase()),
        "TRIM" => fn_text_transform(args, ctx, |s| {
            s.split_whitespace().collect::<Vec<_>>().join(" ")
        }),
        "CONCAT" | "CONCATENATE" => fn_concat(args, ctx),
        "SUBSTITUTE" => fn_substitute(args, ctx),
        "TEXT" => fn_text(args, ctx),

        // --- Financial (4) ---
        "NPV" => fn_npv(args, ctx),
        "PMT" => fn_pmt(args, ctx),
        "FV" => fn_fv(args, ctx),
        "PV" => fn_pv(args, ctx),

        _ => CellValue::Error(FormulaError::Name),
    }
}

/// Collect numeric values across range/scalar arguments.
/// In Excel, ranges skip text/bool/empty (propagating errors), while direct scalar arguments coerce.
fn collect_numbers(args: &[Expr], ctx: &EvalContext<'_>) -> Result<Vec<f64>, FormulaError> {
    let mut nums = Vec::new();
    for arg in args {
        match arg {
            Expr::RangeRef(r) => {
                for v in ctx.eval_range_flat(r)? {
                    match v {
                        CellValue::Number(n) => nums.push(n),
                        CellValue::Error(e) => return Err(e),
                        _ => {}
                    }
                }
            }
            other => {
                let v = ctx.eval_expr(other);
                match v {
                    CellValue::Error(e) => return Err(e),
                    CellValue::Empty => {}
                    _ => nums.push(v.to_number()?),
                }
            }
        }
    }
    Ok(nums)
}

fn fn_sum(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    match collect_numbers(args, ctx) {
        Ok(nums) => CellValue::Number(nums.into_iter().sum()),
        Err(e) => CellValue::Error(e),
    }
}

fn fn_average(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    match collect_numbers(args, ctx) {
        Ok(nums) if nums.is_empty() => CellValue::Error(FormulaError::Div0),
        Ok(nums) => {
            let sum: f64 = nums.iter().sum();
            CellValue::Number(sum / nums.len() as f64)
        }
        Err(e) => CellValue::Error(e),
    }
}

fn fn_count(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    let mut count = 0usize;
    for arg in args {
        match arg {
            Expr::RangeRef(r) => match ctx.eval_range_flat(r) {
                Ok(vals) => {
                    count += vals
                        .into_iter()
                        .filter(|v| matches!(v, CellValue::Number(_)))
                        .count();
                }
                Err(e) => return CellValue::Error(e),
            },
            other => {
                let v = ctx.eval_expr(other);
                if matches!(v, CellValue::Number(_) | CellValue::Bool(_))
                    || matches!(&v, CellValue::Text(s) if s.trim().parse::<f64>().is_ok())
                {
                    count += 1;
                }
            }
        }
    }
    CellValue::Number(count as f64)
}

fn fn_counta(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    let mut count = 0usize;
    for arg in args {
        match arg {
            Expr::RangeRef(r) => match ctx.eval_range_flat(r) {
                Ok(vals) => {
                    count += vals.into_iter().filter(|v| !v.is_empty()).count();
                }
                Err(e) => return CellValue::Error(e),
            },
            other => {
                if !ctx.eval_expr(other).is_empty() {
                    count += 1;
                }
            }
        }
    }
    CellValue::Number(count as f64)
}

fn fn_countblank(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() != 1 {
        return CellValue::Error(FormulaError::Value);
    }
    match &args[0] {
        Expr::RangeRef(r) => match ctx.eval_range_flat(r) {
            Ok(vals) => {
                let count = vals
                    .into_iter()
                    .filter(|v| {
                        matches!(v, CellValue::Empty)
                            || matches!(v, CellValue::Text(s) if s.is_empty())
                    })
                    .count();
                CellValue::Number(count as f64)
            }
            Err(e) => CellValue::Error(e),
        },
        other => {
            let v = ctx.eval_expr(other);
            let blank =
                matches!(v, CellValue::Empty) || matches!(v, CellValue::Text(s) if s.is_empty());
            CellValue::Number(if blank { 1.0 } else { 0.0 })
        }
    }
}

fn fn_min_max(args: &[Expr], ctx: &EvalContext<'_>, is_min: bool) -> CellValue {
    match collect_numbers(args, ctx) {
        Ok(nums) if nums.is_empty() => CellValue::Number(0.0),
        Ok(nums) => {
            let init = nums[0];
            let res = nums
                .into_iter()
                .fold(init, |acc, x| if is_min { acc.min(x) } else { acc.max(x) });
            CellValue::Number(res)
        }
        Err(e) => CellValue::Error(e),
    }
}

fn fn_median(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    match collect_numbers(args, ctx) {
        Ok(mut nums) if !nums.is_empty() => {
            nums.sort_by(|a, b| a.total_cmp(b));
            let mid = nums.len() / 2;
            if nums.len() % 2 == 1 {
                CellValue::Number(nums[mid])
            } else {
                CellValue::Number((nums[mid - 1] + nums[mid]) / 2.0)
            }
        }
        Ok(_) => CellValue::Error(FormulaError::Num),
        Err(e) => CellValue::Error(e),
    }
}

fn fn_product(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    match collect_numbers(args, ctx) {
        Ok(nums) if nums.is_empty() => CellValue::Number(0.0),
        Ok(nums) => CellValue::Number(nums.into_iter().product()),
        Err(e) => CellValue::Error(e),
    }
}

enum RoundMode {
    Nearest,
    Up,
    Down,
}

fn fn_round(args: &[Expr], ctx: &EvalContext<'_>, mode: RoundMode) -> CellValue {
    if args.len() != 2 {
        return CellValue::Error(FormulaError::Value);
    }
    let num = match ctx.eval_expr(&args[0]).to_number() {
        Ok(n) => n,
        Err(e) => return CellValue::Error(e),
    };
    let digits = match ctx.eval_expr(&args[1]).to_number() {
        Ok(d) => d.trunc() as i32,
        Err(e) => return CellValue::Error(e),
    };
    let factor = 10_f64.powi(digits);
    if !factor.is_finite() || factor == 0.0 {
        return CellValue::Error(FormulaError::Num);
    }
    let scaled = num * factor;
    let rounded = match mode {
        RoundMode::Nearest => scaled.round(),
        RoundMode::Up => {
            if scaled >= 0.0 {
                scaled.ceil()
            } else {
                scaled.floor()
            }
        }
        RoundMode::Down => scaled.trunc(),
    };
    CellValue::Number(rounded / factor)
}

fn fn_unary_num(
    args: &[Expr],
    ctx: &EvalContext<'_>,
    op: impl FnOnce(f64) -> Result<f64, FormulaError>,
) -> CellValue {
    if args.len() != 1 {
        return CellValue::Error(FormulaError::Value);
    }
    match ctx.eval_expr(&args[0]).to_number().and_then(op) {
        Ok(v) if v.is_finite() => CellValue::Number(v),
        Ok(_) => CellValue::Error(FormulaError::Num),
        Err(e) => CellValue::Error(e),
    }
}

fn fn_power(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() != 2 {
        return CellValue::Error(FormulaError::Value);
    }
    let base = match ctx.eval_expr(&args[0]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let exp = match ctx.eval_expr(&args[1]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let res = base.powf(exp);
    if res.is_finite() {
        CellValue::Number(res)
    } else {
        CellValue::Error(FormulaError::Num)
    }
}

fn fn_mod(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() != 2 {
        return CellValue::Error(FormulaError::Value);
    }
    let n = match ctx.eval_expr(&args[0]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let d = match ctx.eval_expr(&args[1]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    if d == 0.0 {
        return CellValue::Error(FormulaError::Div0);
    }
    // Excel MOD matches sign of divisor: n - d * floor(n / d)
    CellValue::Number(n - d * (n / d).floor())
}

fn fn_if(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 2 || args.len() > 3 {
        return CellValue::Error(FormulaError::Value);
    }
    match ctx.eval_expr(&args[0]).to_bool() {
        Ok(true) => ctx.eval_expr(&args[1]),
        Ok(false) => {
            if args.len() == 3 {
                ctx.eval_expr(&args[2])
            } else {
                CellValue::Bool(false)
            }
        }
        Err(e) => CellValue::Error(e),
    }
}

fn fn_ifs(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 2 || args.len() % 2 != 0 {
        return CellValue::Error(FormulaError::Value);
    }
    for pair in args.chunks_exact(2) {
        match ctx.eval_expr(&pair[0]).to_bool() {
            Ok(true) => return ctx.eval_expr(&pair[1]),
            Ok(false) => {}
            Err(e) => return CellValue::Error(e),
        }
    }
    CellValue::Error(FormulaError::Na)
}

fn fn_iferror(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() != 2 {
        return CellValue::Error(FormulaError::Value);
    }
    let val = ctx.eval_expr(&args[0]);
    if val.is_error() {
        ctx.eval_expr(&args[1])
    } else {
        val
    }
}

fn fn_ifna(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() != 2 {
        return CellValue::Error(FormulaError::Value);
    }
    let val = ctx.eval_expr(&args[0]);
    if matches!(val, CellValue::Error(FormulaError::Na)) {
        ctx.eval_expr(&args[1])
    } else {
        val
    }
}

fn fn_and_or(args: &[Expr], ctx: &EvalContext<'_>, is_and: bool) -> CellValue {
    if args.is_empty() {
        return CellValue::Error(FormulaError::Value);
    }
    let mut found_bool = false;
    let mut acc = is_and;
    for arg in args {
        match arg {
            Expr::RangeRef(r) => match ctx.eval_range_flat(r) {
                Ok(vals) => {
                    for v in vals {
                        match v {
                            CellValue::Error(e) => return CellValue::Error(e),
                            CellValue::Bool(b) => {
                                found_bool = true;
                                acc = if is_and { acc && b } else { acc || b };
                            }
                            CellValue::Number(n) => {
                                found_bool = true;
                                let b = n != 0.0;
                                acc = if is_and { acc && b } else { acc || b };
                            }
                            _ => {}
                        }
                    }
                }
                Err(e) => return CellValue::Error(e),
            },
            other => match ctx.eval_expr(other).to_bool() {
                Ok(b) => {
                    found_bool = true;
                    acc = if is_and { acc && b } else { acc || b };
                }
                Err(e) => return CellValue::Error(e),
            },
        }
    }
    if !found_bool {
        CellValue::Error(FormulaError::Value)
    } else {
        CellValue::Bool(acc)
    }
}

fn fn_not(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() != 1 {
        return CellValue::Error(FormulaError::Value);
    }
    match ctx.eval_expr(&args[0]).to_bool() {
        Ok(b) => CellValue::Bool(!b),
        Err(e) => CellValue::Error(e),
    }
}

// --- Criteria matching for SUMIF/COUNTIF/AVERAGEIF/SUMIFS/COUNTIFS ---

enum Criteria {
    Cmp(CmpOp, CellValue),
    Wildcard(String),
}

#[derive(Clone, Copy)]
enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

fn parse_criteria(val: &CellValue) -> Result<Criteria, FormulaError> {
    match val {
        CellValue::Error(e) => Err(*e),
        CellValue::Text(s) => {
            let (op, rest) = if let Some(r) = s.strip_prefix(">=") {
                (CmpOp::Ge, r)
            } else if let Some(r) = s.strip_prefix("<=") {
                (CmpOp::Le, r)
            } else if let Some(r) = s.strip_prefix("<>") {
                (CmpOp::Ne, r)
            } else if let Some(r) = s.strip_prefix('>') {
                (CmpOp::Gt, r)
            } else if let Some(r) = s.strip_prefix('<') {
                (CmpOp::Lt, r)
            } else if let Some(r) = s.strip_prefix('=') {
                (CmpOp::Eq, r)
            } else if s.contains('*') || s.contains('?') {
                return Ok(Criteria::Wildcard(s.to_ascii_lowercase()));
            } else {
                (CmpOp::Eq, s.as_str())
            };

            let target = if let Ok(n) = rest.trim().parse::<f64>() {
                CellValue::Number(n)
            } else if rest.eq_ignore_ascii_case("TRUE") {
                CellValue::Bool(true)
            } else if rest.eq_ignore_ascii_case("FALSE") {
                CellValue::Bool(false)
            } else if rest.is_empty() {
                CellValue::Empty
            } else {
                CellValue::Text(rest.to_string())
            };
            Ok(Criteria::Cmp(op, target))
        }
        other => Ok(Criteria::Cmp(CmpOp::Eq, other.clone())),
    }
}

fn matches_criteria(cell: &CellValue, crit: &Criteria) -> bool {
    if cell.is_error() {
        return false;
    }
    match crit {
        Criteria::Wildcard(pat) => {
            let text = cell.to_display_string().to_ascii_lowercase();
            wildcard_match(pat, &text)
        }
        Criteria::Cmp(op, target) => {
            // Only compare compatible types for ordering inequalities
            match (op, cell, target) {
                (
                    CmpOp::Gt | CmpOp::Ge | CmpOp::Lt | CmpOp::Le,
                    CellValue::Number(a),
                    CellValue::Number(b),
                ) => match op {
                    CmpOp::Gt => a > b,
                    CmpOp::Ge => a >= b,
                    CmpOp::Lt => a < b,
                    CmpOp::Le => a <= b,
                    _ => false,
                },
                (CmpOp::Gt | CmpOp::Ge | CmpOp::Lt | CmpOp::Le, _, CellValue::Number(_)) => false,
                _ => match cell.excel_cmp(target) {
                    Ok(ord) => match op {
                        CmpOp::Eq => ord == Ordering::Equal,
                        CmpOp::Ne => ord != Ordering::Equal,
                        CmpOp::Lt => ord == Ordering::Less,
                        CmpOp::Le => ord != Ordering::Greater,
                        CmpOp::Gt => ord == Ordering::Greater,
                        CmpOp::Ge => ord != Ordering::Less,
                    },
                    Err(_) => false,
                },
            }
        }
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star_idx, mut match_idx) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn eval_as_vec(expr: &Expr, ctx: &EvalContext<'_>) -> Result<Vec<CellValue>, FormulaError> {
    match expr {
        Expr::RangeRef(r) => ctx.eval_range_flat(r),
        other => Ok(vec![ctx.eval_expr(other)]),
    }
}

fn fn_sumif(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 2 || args.len() > 3 {
        return CellValue::Error(FormulaError::Value);
    }
    let crit_range = match eval_as_vec(&args[0], ctx) {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let crit_val = ctx.eval_expr(&args[1]);
    let crit = match parse_criteria(&crit_val) {
        Ok(c) => c,
        Err(e) => return CellValue::Error(e),
    };
    let sum_range = if args.len() == 3 {
        match eval_as_vec(&args[2], ctx) {
            Ok(v) => v,
            Err(e) => return CellValue::Error(e),
        }
    } else {
        crit_range.clone()
    };

    let mut total = 0.0;
    for (i, c) in crit_range.iter().enumerate() {
        if matches_criteria(c, &crit) {
            if let Some(CellValue::Number(n)) = sum_range.get(i) {
                total += n;
            }
        }
    }
    CellValue::Number(total)
}

fn fn_sumifs(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 3 || args.len() % 2 == 0 {
        return CellValue::Error(FormulaError::Value);
    }
    let sum_range = match eval_as_vec(&args[0], ctx) {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let mut pairs = Vec::new();
    for pair in args[1..].chunks_exact(2) {
        let r = match eval_as_vec(&pair[0], ctx) {
            Ok(v) => v,
            Err(e) => return CellValue::Error(e),
        };
        if r.len() != sum_range.len() {
            return CellValue::Error(FormulaError::Value);
        }
        let cv = ctx.eval_expr(&pair[1]);
        let crit = match parse_criteria(&cv) {
            Ok(c) => c,
            Err(e) => return CellValue::Error(e),
        };
        pairs.push((r, crit));
    }

    let mut total = 0.0;
    for (i, sv) in sum_range.iter().enumerate() {
        if pairs.iter().all(|(r, crit)| matches_criteria(&r[i], crit)) {
            if let CellValue::Number(n) = sv {
                total += n;
            }
        }
    }
    CellValue::Number(total)
}

fn fn_countif(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() != 2 {
        return CellValue::Error(FormulaError::Value);
    }
    let range = match eval_as_vec(&args[0], ctx) {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let cv = ctx.eval_expr(&args[1]);
    let crit = match parse_criteria(&cv) {
        Ok(c) => c,
        Err(e) => return CellValue::Error(e),
    };
    let count = range.iter().filter(|c| matches_criteria(c, &crit)).count();
    CellValue::Number(count as f64)
}

fn fn_countifs(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 2 || args.len() % 2 != 0 {
        return CellValue::Error(FormulaError::Value);
    }
    let mut pairs = Vec::new();
    let mut expected_len = None;
    for pair in args.chunks_exact(2) {
        let r = match eval_as_vec(&pair[0], ctx) {
            Ok(v) => v,
            Err(e) => return CellValue::Error(e),
        };
        if let Some(len) = expected_len {
            if r.len() != len {
                return CellValue::Error(FormulaError::Value);
            }
        } else {
            expected_len = Some(r.len());
        }
        let cv = ctx.eval_expr(&pair[1]);
        let crit = match parse_criteria(&cv) {
            Ok(c) => c,
            Err(e) => return CellValue::Error(e),
        };
        pairs.push((r, crit));
    }

    let len = expected_len.unwrap_or(0);
    let mut count = 0usize;
    for i in 0..len {
        if pairs.iter().all(|(r, crit)| matches_criteria(&r[i], crit)) {
            count += 1;
        }
    }
    CellValue::Number(count as f64)
}

fn fn_averageif(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 2 || args.len() > 3 {
        return CellValue::Error(FormulaError::Value);
    }
    let crit_range = match eval_as_vec(&args[0], ctx) {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let cv = ctx.eval_expr(&args[1]);
    let crit = match parse_criteria(&cv) {
        Ok(c) => c,
        Err(e) => return CellValue::Error(e),
    };
    let avg_range = if args.len() == 3 {
        match eval_as_vec(&args[2], ctx) {
            Ok(v) => v,
            Err(e) => return CellValue::Error(e),
        }
    } else {
        crit_range.clone()
    };

    let mut total = 0.0;
    let mut count = 0usize;
    for (i, c) in crit_range.iter().enumerate() {
        if matches_criteria(c, &crit) {
            if let Some(CellValue::Number(n)) = avg_range.get(i) {
                total += n;
                count += 1;
            }
        }
    }
    if count == 0 {
        CellValue::Error(FormulaError::Div0)
    } else {
        CellValue::Number(total / count as f64)
    }
}

// --- Lookup Functions ---

fn fn_vlookup(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 3 || args.len() > 4 {
        return CellValue::Error(FormulaError::Value);
    }
    let needle = ctx.eval_expr(&args[0]);
    if needle.is_error() {
        return needle;
    }
    let matrix = match &args[1] {
        Expr::RangeRef(r) => match ctx.eval_range_2d(r) {
            Ok(m) => m,
            Err(e) => return CellValue::Error(e),
        },
        _ => return CellValue::Error(FormulaError::Value),
    };
    let col_idx = match ctx.eval_expr(&args[2]).to_number() {
        Ok(n) if n >= 1.0 => n.trunc() as usize,
        Ok(_) => return CellValue::Error(FormulaError::Value),
        Err(e) => return CellValue::Error(e),
    };
    let approx = if args.len() == 4 {
        match ctx.eval_expr(&args[3]).to_bool() {
            Ok(b) => b,
            Err(e) => return CellValue::Error(e),
        }
    } else {
        true
    };
    if matrix.is_empty() || col_idx > matrix[0].len() {
        return CellValue::Error(FormulaError::Ref);
    }

    if !approx {
        for row in &matrix {
            if values_match_exact(&row[0], &needle) {
                return row[col_idx - 1].clone();
            }
        }
        CellValue::Error(FormulaError::Na)
    } else {
        let mut best: Option<usize> = None;
        for (i, row) in matrix.iter().enumerate() {
            if let Ok(ord) = row[0].excel_cmp(&needle) {
                if ord != Ordering::Greater {
                    best = Some(i);
                } else {
                    break;
                }
            }
        }
        match best {
            Some(i) => matrix[i][col_idx - 1].clone(),
            None => CellValue::Error(FormulaError::Na),
        }
    }
}

fn fn_hlookup(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 3 || args.len() > 4 {
        return CellValue::Error(FormulaError::Value);
    }
    let needle = ctx.eval_expr(&args[0]);
    if needle.is_error() {
        return needle;
    }
    let matrix = match &args[1] {
        Expr::RangeRef(r) => match ctx.eval_range_2d(r) {
            Ok(m) => m,
            Err(e) => return CellValue::Error(e),
        },
        _ => return CellValue::Error(FormulaError::Value),
    };
    let row_idx = match ctx.eval_expr(&args[2]).to_number() {
        Ok(n) if n >= 1.0 => n.trunc() as usize,
        Ok(_) => return CellValue::Error(FormulaError::Value),
        Err(e) => return CellValue::Error(e),
    };
    let approx = if args.len() == 4 {
        match ctx.eval_expr(&args[3]).to_bool() {
            Ok(b) => b,
            Err(e) => return CellValue::Error(e),
        }
    } else {
        true
    };
    if row_idx > matrix.len() || matrix.is_empty() {
        return CellValue::Error(FormulaError::Ref);
    }

    if !approx {
        for (c, cell) in matrix[0].iter().enumerate() {
            if values_match_exact(cell, &needle) {
                return matrix[row_idx - 1][c].clone();
            }
        }
        CellValue::Error(FormulaError::Na)
    } else {
        let mut best: Option<usize> = None;
        for (c, cell) in matrix[0].iter().enumerate() {
            if let Ok(ord) = cell.excel_cmp(&needle) {
                if ord != Ordering::Greater {
                    best = Some(c);
                } else {
                    break;
                }
            }
        }
        match best {
            Some(c) => matrix[row_idx - 1][c].clone(),
            None => CellValue::Error(FormulaError::Na),
        }
    }
}

fn fn_xlookup(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 3 || args.len() > 6 {
        return CellValue::Error(FormulaError::Value);
    }
    let needle = ctx.eval_expr(&args[0]);
    if needle.is_error() {
        return needle;
    }
    let lookup_arr = match eval_as_vec(&args[1], ctx) {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let return_arr = match eval_as_vec(&args[2], ctx) {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    if lookup_arr.len() != return_arr.len() {
        return CellValue::Error(FormulaError::Value);
    }
    let match_mode = if args.len() >= 5 {
        match ctx.eval_expr(&args[4]).to_number() {
            Ok(n) => n.trunc() as i32,
            Err(e) => return CellValue::Error(e),
        }
    } else {
        0
    };
    let search_mode = if args.len() >= 6 {
        match ctx.eval_expr(&args[5]).to_number() {
            Ok(n) => n.trunc() as i32,
            Err(e) => return CellValue::Error(e),
        }
    } else {
        1
    };

    let indices: Vec<usize> = if search_mode == -1 {
        (0..lookup_arr.len()).rev().collect()
    } else {
        (0..lookup_arr.len()).collect()
    };

    let found = match match_mode {
        0 => indices
            .into_iter()
            .find(|&i| values_match_exact(&lookup_arr[i], &needle)),
        2 => {
            let pat = needle.to_display_string().to_ascii_lowercase();
            indices.into_iter().find(|&i| {
                wildcard_match(
                    &pat,
                    &lookup_arr[i].to_display_string().to_ascii_lowercase(),
                )
            })
        }
        -1 => {
            // Exact or next smaller
            let mut best: Option<usize> = None;
            for i in indices {
                if let Ok(ord) = lookup_arr[i].excel_cmp(&needle) {
                    if ord == Ordering::Equal {
                        best = Some(i);
                        break;
                    }
                    if ord == Ordering::Less {
                        let better = match best {
                            None => true,
                            Some(b) => {
                                lookup_arr[i].excel_cmp(&lookup_arr[b]).ok()
                                    == Some(Ordering::Greater)
                            }
                        };
                        if better {
                            best = Some(i);
                        }
                    }
                }
            }
            best
        }
        1 => {
            // Exact or next larger
            let mut best: Option<usize> = None;
            for i in indices {
                if let Ok(ord) = lookup_arr[i].excel_cmp(&needle) {
                    if ord == Ordering::Equal {
                        best = Some(i);
                        break;
                    }
                    if ord == Ordering::Greater {
                        let better = match best {
                            None => true,
                            Some(b) => {
                                lookup_arr[i].excel_cmp(&lookup_arr[b]).ok() == Some(Ordering::Less)
                            }
                        };
                        if better {
                            best = Some(i);
                        }
                    }
                }
            }
            best
        }
        _ => return CellValue::Error(FormulaError::Value),
    };

    match found {
        Some(i) => return_arr[i].clone(),
        None => {
            if args.len() >= 4 {
                ctx.eval_expr(&args[3])
            } else {
                CellValue::Error(FormulaError::Na)
            }
        }
    }
}

fn fn_index(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 2 || args.len() > 3 {
        return CellValue::Error(FormulaError::Value);
    }
    let matrix = match &args[0] {
        Expr::RangeRef(r) => match ctx.eval_range_2d(r) {
            Ok(m) => m,
            Err(e) => return CellValue::Error(e),
        },
        other => vec![vec![ctx.eval_expr(other)]],
    };
    let row_num = match ctx.eval_expr(&args[1]).to_number() {
        Ok(n) if n >= 1.0 => n.trunc() as usize,
        Ok(_) => return CellValue::Error(FormulaError::Value),
        Err(e) => return CellValue::Error(e),
    };
    let col_num = if args.len() == 3 {
        match ctx.eval_expr(&args[2]).to_number() {
            Ok(n) if n >= 1.0 => n.trunc() as usize,
            Ok(_) => return CellValue::Error(FormulaError::Value),
            Err(e) => return CellValue::Error(e),
        }
    } else if matrix.len() == 1 && row_num > 1 {
        // 1-row horizontal vector: INDEX(A1:E1, 3) => col 3
        return matrix[0]
            .get(row_num - 1)
            .cloned()
            .unwrap_or(CellValue::Error(FormulaError::Ref));
    } else {
        1
    };

    matrix
        .get(row_num - 1)
        .and_then(|r| r.get(col_num - 1))
        .cloned()
        .unwrap_or(CellValue::Error(FormulaError::Ref))
}

fn fn_match(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 2 || args.len() > 3 {
        return CellValue::Error(FormulaError::Value);
    }
    let needle = ctx.eval_expr(&args[0]);
    if needle.is_error() {
        return needle;
    }
    let arr = match eval_as_vec(&args[1], ctx) {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let match_type = if args.len() == 3 {
        match ctx.eval_expr(&args[2]).to_number() {
            Ok(n) => n.trunc() as i32,
            Err(e) => return CellValue::Error(e),
        }
    } else {
        1
    };

    match match_type {
        0 => {
            for (i, item) in arr.iter().enumerate() {
                if values_match_exact(item, &needle) {
                    return CellValue::Number((i + 1) as f64);
                }
            }
            CellValue::Error(FormulaError::Na)
        }
        1 => {
            let mut best: Option<usize> = None;
            for (i, item) in arr.iter().enumerate() {
                if let Ok(ord) = item.excel_cmp(&needle) {
                    if ord != Ordering::Greater {
                        best = Some(i);
                    } else {
                        break;
                    }
                }
            }
            match best {
                Some(i) => CellValue::Number((i + 1) as f64),
                None => CellValue::Error(FormulaError::Na),
            }
        }
        -1 => {
            let mut best: Option<usize> = None;
            for (i, item) in arr.iter().enumerate() {
                if let Ok(ord) = item.excel_cmp(&needle) {
                    if ord != Ordering::Less {
                        best = Some(i);
                    } else {
                        break;
                    }
                }
            }
            match best {
                Some(i) => CellValue::Number((i + 1) as f64),
                None => CellValue::Error(FormulaError::Na),
            }
        }
        _ => CellValue::Error(FormulaError::Value),
    }
}

fn values_match_exact(cell: &CellValue, needle: &CellValue) -> bool {
    if let (CellValue::Text(c), CellValue::Text(n)) = (cell, needle) {
        if n.contains('*') || n.contains('?') {
            return wildcard_match(&n.to_ascii_lowercase(), &c.to_ascii_lowercase());
        }
        return c.eq_ignore_ascii_case(n);
    }
    matches!(cell.excel_cmp(needle), Ok(Ordering::Equal))
}

// --- Text Functions ---

fn fn_len(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() != 1 {
        return CellValue::Error(FormulaError::Value);
    }
    match ctx.eval_expr(&args[0]).to_text() {
        Ok(s) => CellValue::Number(s.chars().count() as f64),
        Err(e) => CellValue::Error(e),
    }
}

fn fn_left_right(args: &[Expr], ctx: &EvalContext<'_>, is_left: bool) -> CellValue {
    if args.is_empty() || args.len() > 2 {
        return CellValue::Error(FormulaError::Value);
    }
    let text = match ctx.eval_expr(&args[0]).to_text() {
        Ok(s) => s,
        Err(e) => return CellValue::Error(e),
    };
    let n = if args.len() == 2 {
        match ctx.eval_expr(&args[1]).to_number() {
            Ok(v) if v >= 0.0 => v.trunc() as usize,
            Ok(_) => return CellValue::Error(FormulaError::Value),
            Err(e) => return CellValue::Error(e),
        }
    } else {
        1
    };
    let chars: Vec<char> = text.chars().collect();
    let res: String = if is_left {
        chars.into_iter().take(n).collect()
    } else {
        let skip = chars.len().saturating_sub(n);
        chars.into_iter().skip(skip).collect()
    };
    CellValue::Text(res)
}

fn fn_mid(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() != 3 {
        return CellValue::Error(FormulaError::Value);
    }
    let text = match ctx.eval_expr(&args[0]).to_text() {
        Ok(s) => s,
        Err(e) => return CellValue::Error(e),
    };
    let start = match ctx.eval_expr(&args[1]).to_number() {
        Ok(v) if v >= 1.0 => v.trunc() as usize,
        Ok(_) => return CellValue::Error(FormulaError::Value),
        Err(e) => return CellValue::Error(e),
    };
    let count = match ctx.eval_expr(&args[2]).to_number() {
        Ok(v) if v >= 0.0 => v.trunc() as usize,
        Ok(_) => return CellValue::Error(FormulaError::Value),
        Err(e) => return CellValue::Error(e),
    };
    let res: String = text.chars().skip(start - 1).take(count).collect();
    CellValue::Text(res)
}

fn fn_text_transform(
    args: &[Expr],
    ctx: &EvalContext<'_>,
    op: impl FnOnce(&str) -> String,
) -> CellValue {
    if args.len() != 1 {
        return CellValue::Error(FormulaError::Value);
    }
    match ctx.eval_expr(&args[0]).to_text() {
        Ok(s) => CellValue::Text(op(&s)),
        Err(e) => CellValue::Error(e),
    }
}

fn fn_concat(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    let mut out = String::new();
    for arg in args {
        match arg {
            Expr::RangeRef(r) => match ctx.eval_range_flat(r) {
                Ok(vals) => {
                    for v in vals {
                        match v.to_text() {
                            Ok(s) => out.push_str(&s),
                            Err(e) => return CellValue::Error(e),
                        }
                    }
                }
                Err(e) => return CellValue::Error(e),
            },
            other => match ctx.eval_expr(other).to_text() {
                Ok(s) => out.push_str(&s),
                Err(e) => return CellValue::Error(e),
            },
        }
    }
    CellValue::Text(out)
}

fn fn_substitute(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 3 || args.len() > 4 {
        return CellValue::Error(FormulaError::Value);
    }
    let text = match ctx.eval_expr(&args[0]).to_text() {
        Ok(s) => s,
        Err(e) => return CellValue::Error(e),
    };
    let old = match ctx.eval_expr(&args[1]).to_text() {
        Ok(s) => s,
        Err(e) => return CellValue::Error(e),
    };
    let new = match ctx.eval_expr(&args[2]).to_text() {
        Ok(s) => s,
        Err(e) => return CellValue::Error(e),
    };
    if old.is_empty() {
        return CellValue::Text(text);
    }
    if args.len() == 4 {
        let instance = match ctx.eval_expr(&args[3]).to_number() {
            Ok(v) if v >= 1.0 => v.trunc() as usize,
            Ok(_) => return CellValue::Error(FormulaError::Value),
            Err(e) => return CellValue::Error(e),
        };
        let mut count = 0usize;
        let mut search_from = 0usize;
        while let Some(rel) = text[search_from..].find(&old) {
            count += 1;
            let abs = search_from + rel;
            if count == instance {
                let mut out = String::with_capacity(text.len() + new.len());
                out.push_str(&text[..abs]);
                out.push_str(&new);
                out.push_str(&text[abs + old.len()..]);
                return CellValue::Text(out);
            }
            search_from = abs + old.len();
        }
        CellValue::Text(text)
    } else {
        CellValue::Text(text.replace(&old, &new))
    }
}

fn fn_text(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() != 2 {
        return CellValue::Error(FormulaError::Value);
    }
    let val = ctx.eval_expr(&args[0]);
    if val.is_error() {
        return val;
    }
    let fmt = match ctx.eval_expr(&args[1]).to_text() {
        Ok(s) => s,
        Err(e) => return CellValue::Error(e),
    };
    let Ok(mut num) = val.to_number() else {
        return CellValue::Text(val.to_display_string());
    };

    let is_percent = fmt.contains('%');
    if is_percent {
        num *= 100.0;
    }
    let prefix = if fmt.starts_with('$') { "$" } else { "" };
    let use_commas = fmt.contains(',');
    let decimals = fmt
        .find('.')
        .map(|dot| {
            fmt[dot + 1..]
                .chars()
                .take_while(|c| *c == '0' || *c == '#')
                .count()
        })
        .unwrap_or(0);

    let formatted = format!("{:.*}", decimals, num.abs());
    let formatted = if use_commas {
        add_thousands_commas(&formatted)
    } else {
        formatted
    };
    let sign = if num < 0.0 { "-" } else { "" };
    let suffix = if is_percent { "%" } else { "" };
    if fmt.is_empty() {
        CellValue::Text(format_number(num))
    } else {
        CellValue::Text(format!("{sign}{prefix}{formatted}{suffix}"))
    }
}

fn add_thousands_commas(num_str: &str) -> String {
    let (int_part, frac_part) = match num_str.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (num_str, None),
    };
    let bytes = int_part.as_bytes();
    let mut out = String::with_capacity(num_str.len() + bytes.len() / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    if let Some(frac) = frac_part {
        out.push('.');
        out.push_str(frac);
    }
    out
}

// --- Financial Functions ---

fn fn_npv(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 2 {
        return CellValue::Error(FormulaError::Value);
    }
    let rate = match ctx.eval_expr(&args[0]).to_number() {
        Ok(r) => r,
        Err(e) => return CellValue::Error(e),
    };
    if rate <= -1.0 {
        return CellValue::Error(FormulaError::Div0);
    }
    let flows = match collect_numbers(&args[1..], ctx) {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let mut total = 0.0;
    for (idx, cf) in flows.into_iter().enumerate() {
        let t = (idx + 1) as i32;
        total += cf / (1.0 + rate).powi(t);
    }
    CellValue::Number(total)
}

fn fn_pmt(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 3 || args.len() > 5 {
        return CellValue::Error(FormulaError::Value);
    }
    let rate = match ctx.eval_expr(&args[0]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let nper = match ctx.eval_expr(&args[1]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let pv = match ctx.eval_expr(&args[2]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let fv = if args.len() >= 4 {
        match ctx.eval_expr(&args[3]).to_number() {
            Ok(v) => v,
            Err(e) => return CellValue::Error(e),
        }
    } else {
        0.0
    };
    let pay_type = if args.len() == 5 {
        match ctx.eval_expr(&args[4]).to_number() {
            Ok(v) => {
                if v != 0.0 {
                    1.0
                } else {
                    0.0
                }
            }
            Err(e) => return CellValue::Error(e),
        }
    } else {
        0.0
    };
    if nper == 0.0 {
        return CellValue::Error(FormulaError::Num);
    }
    let res = if rate.abs() < 1e-12 {
        -(pv + fv) / nper
    } else {
        let pvif = (1.0 + rate).powf(nper);
        let pmt = rate * (pv * pvif + fv) / ((1.0 + rate * pay_type) * (pvif - 1.0));
        -pmt
    };
    if res.is_finite() {
        CellValue::Number(res)
    } else {
        CellValue::Error(FormulaError::Num)
    }
}

fn fn_fv(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 3 || args.len() > 5 {
        return CellValue::Error(FormulaError::Value);
    }
    let rate = match ctx.eval_expr(&args[0]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let nper = match ctx.eval_expr(&args[1]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let pmt = match ctx.eval_expr(&args[2]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let pv = if args.len() >= 4 {
        match ctx.eval_expr(&args[3]).to_number() {
            Ok(v) => v,
            Err(e) => return CellValue::Error(e),
        }
    } else {
        0.0
    };
    let pay_type = if args.len() == 5 {
        match ctx.eval_expr(&args[4]).to_number() {
            Ok(v) => {
                if v != 0.0 {
                    1.0
                } else {
                    0.0
                }
            }
            Err(e) => return CellValue::Error(e),
        }
    } else {
        0.0
    };

    let res = if rate.abs() < 1e-12 {
        -(pv + pmt * nper)
    } else {
        let factor = (1.0 + rate).powf(nper);
        -(pv * factor + pmt * (1.0 + rate * pay_type) * (factor - 1.0) / rate)
    };
    if res.is_finite() {
        CellValue::Number(res)
    } else {
        CellValue::Error(FormulaError::Num)
    }
}

fn fn_pv(args: &[Expr], ctx: &EvalContext<'_>) -> CellValue {
    if args.len() < 3 || args.len() > 5 {
        return CellValue::Error(FormulaError::Value);
    }
    let rate = match ctx.eval_expr(&args[0]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let nper = match ctx.eval_expr(&args[1]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let pmt = match ctx.eval_expr(&args[2]).to_number() {
        Ok(v) => v,
        Err(e) => return CellValue::Error(e),
    };
    let fv = if args.len() >= 4 {
        match ctx.eval_expr(&args[3]).to_number() {
            Ok(v) => v,
            Err(e) => return CellValue::Error(e),
        }
    } else {
        0.0
    };
    let pay_type = if args.len() == 5 {
        match ctx.eval_expr(&args[4]).to_number() {
            Ok(v) => {
                if v != 0.0 {
                    1.0
                } else {
                    0.0
                }
            }
            Err(e) => return CellValue::Error(e),
        }
    } else {
        0.0
    };

    let res = if rate.abs() < 1e-12 {
        -(fv + pmt * nper)
    } else {
        let factor = (1.0 + rate).powf(nper);
        -(fv + pmt * (1.0 + rate * pay_type) * (factor - 1.0) / rate) / factor
    };
    if res.is_finite() {
        CellValue::Number(res)
    } else {
        CellValue::Error(FormulaError::Num)
    }
}
