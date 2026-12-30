use crate::addr::{CellAddr, RangeRef, SheetCellAddr};
use crate::ast::{BinOp, Expr, FormulaDeps, UnaryOp};
use crate::functions::call_function;
use crate::parser::parse_formula;
use crate::value::{CellValue, FormulaError};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

const MAX_RANGE_CELLS: usize = 50_000;

/// Cell entry inside a `WorkbookModel` sheet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SheetCell {
    pub value: CellValue,
    pub formula: Option<String>,
}

/// In-memory workbook representation for formula evaluation and dependency analysis.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkbookModel {
    pub sheet_order: Vec<String>,
    pub sheets: HashMap<String, BTreeMap<CellAddr, SheetCell>>,
}

impl WorkbookModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ensure_sheet(&mut self, name: &str) {
        if !self.sheets.contains_key(name) {
            self.sheet_order.push(name.to_string());
            self.sheets.insert(name.to_string(), BTreeMap::new());
        }
    }

    pub fn set_value(&mut self, sheet: &str, addr: CellAddr, value: CellValue) {
        self.ensure_sheet(sheet);
        if let Some(map) = self.sheets.get_mut(sheet) {
            map.insert(
                addr,
                SheetCell {
                    value,
                    formula: None,
                },
            );
        }
    }

    pub fn set_formula(
        &mut self,
        sheet: &str,
        addr: CellAddr,
        formula: impl Into<String>,
        cached: CellValue,
    ) {
        self.ensure_sheet(sheet);
        let raw = formula.into();
        let normalized = raw.strip_prefix('=').unwrap_or(&raw).to_string();
        if let Some(map) = self.sheets.get_mut(sheet) {
            map.insert(
                addr,
                SheetCell {
                    value: cached,
                    formula: Some(normalized),
                },
            );
        }
    }

    pub fn get_cell(&self, sheet: &str, addr: CellAddr) -> Option<&SheetCell> {
        self.sheets.get(sheet).and_then(|m| m.get(&addr))
    }

    pub fn resolve_sheet_name(&self, name: &str) -> Option<&str> {
        if self.sheets.contains_key(name) {
            return Some(
                self.sheet_order
                    .iter()
                    .find(|s| s.as_str() == name)?
                    .as_str(),
            );
        }
        // Excel sheet names are case-insensitive
        self.sheet_order
            .iter()
            .find(|s| s.eq_ignore_ascii_case(name))
            .map(|s| s.as_str())
    }

    pub fn sheet_bounds(&self, sheet: &str) -> (u32, u32) {
        let Some(map) = self.sheets.get(sheet) else {
            return (0, 0);
        };
        let mut max_col = 0;
        let mut max_row = 0;
        for addr in map.keys() {
            max_col = max_col.max(addr.col);
            max_row = max_row.max(addr.row);
        }
        (max_col, max_row)
    }

    /// Evaluate all formulas in dependency order, detect cycles (`#CYCLE!`),
    /// update cached values in-place if desired via `evaluate()`, and return a detailed report.
    pub fn evaluate(&mut self) -> EvalReport {
        let mut parsed: HashMap<SheetCellAddr, Result<Expr, FormulaError>> = HashMap::new();
        let mut formula_nodes: Vec<SheetCellAddr> = Vec::new();
        let mut cached_before: HashMap<SheetCellAddr, CellValue> = HashMap::new();

        for sheet in &self.sheet_order {
            if let Some(cells) = self.sheets.get(sheet) {
                for (&addr, cell) in cells {
                    if let Some(formula) = &cell.formula {
                        let key = SheetCellAddr {
                            sheet: sheet.clone(),
                            addr,
                        };
                        cached_before.insert(key.clone(), cell.value.clone());
                        formula_nodes.push(key.clone());
                        let ast = parse_formula(formula).map_err(|_| FormulaError::Value);
                        parsed.insert(key, ast);
                    }
                }
            }
        }

        let formula_set: HashSet<SheetCellAddr> = formula_nodes.iter().cloned().collect();

        // Build DAG: dep -> dependents, indegree for each formula node
        let mut dependents: HashMap<SheetCellAddr, Vec<SheetCellAddr>> = HashMap::new();
        let mut indegree: HashMap<SheetCellAddr, usize> = HashMap::new();
        for node in &formula_nodes {
            indegree.insert(node.clone(), 0);
        }

        for node in &formula_nodes {
            let Some(Ok(expr)) = parsed.get(node) else {
                continue;
            };
            let mut deps = FormulaDeps::default();
            expr.collect_deps(&mut deps);
            let mut unique_deps: HashSet<SheetCellAddr> = HashSet::new();

            for c in deps.cells {
                let target_sheet = match &c.sheet {
                    Some(s) => self.resolve_sheet_name(s).map(str::to_string),
                    None => Some(node.sheet.clone()),
                };
                if let Some(ts) = target_sheet {
                    let dep_addr = SheetCellAddr {
                        sheet: ts,
                        addr: c.addr,
                    };
                    if formula_set.contains(&dep_addr) {
                        unique_deps.insert(dep_addr);
                    }
                }
            }

            for r in deps.ranges {
                let target_sheet = match &r.sheet {
                    Some(s) => self.resolve_sheet_name(s).map(str::to_string),
                    None => Some(node.sheet.clone()),
                };
                if let Some(ts) = target_sheet {
                    let (start, end) = r.normalized();
                    // Clip huge ranges to existing formula cells in that sheet
                    if let Some(sheet_map) = self.sheets.get(&ts) {
                        for (&addr, cell) in sheet_map {
                            if cell.formula.is_some()
                                && addr.col >= start.col
                                && addr.col <= end.col
                                && addr.row >= start.row
                                && addr.row <= end.row
                            {
                                unique_deps.insert(SheetCellAddr {
                                    sheet: ts.clone(),
                                    addr,
                                });
                            }
                        }
                    }
                }
            }

            for dep in unique_deps {
                dependents.entry(dep).or_default().push(node.clone());
                *indegree.entry(node.clone()).or_insert(0) += 1;
            }
        }

        // Kahn's topological sort
        let mut queue: VecDeque<SheetCellAddr> = indegree
            .iter()
            .filter_map(|(k, &deg)| if deg == 0 { Some(k.clone()) } else { None })
            .collect();
        let mut topo_order = Vec::with_capacity(formula_nodes.len());

        while let Some(node) = queue.pop_front() {
            topo_order.push(node.clone());
            if let Some(children) = dependents.get(&node) {
                for child in children {
                    if let Some(deg) = indegree.get_mut(child) {
                        *deg -= 1;
                        if *deg == 0 {
                            queue.push_back(child.clone());
                        }
                    }
                }
            }
        }

        let resolved_set: HashSet<SheetCellAddr> = topo_order.iter().cloned().collect();
        let mut cycle_nodes: Vec<SheetCellAddr> = formula_nodes
            .iter()
            .filter(|n| !resolved_set.contains(*n))
            .cloned()
            .collect();
        cycle_nodes.sort();

        // Start computed map with all non-formula values
        let mut computed_values: HashMap<SheetCellAddr, CellValue> = HashMap::new();
        for sheet in &self.sheet_order {
            if let Some(cells) = self.sheets.get(sheet) {
                for (&addr, cell) in cells {
                    if cell.formula.is_none() {
                        computed_values.insert(
                            SheetCellAddr {
                                sheet: sheet.clone(),
                                addr,
                            },
                            cell.value.clone(),
                        );
                    }
                }
            }
        }

        // Mark all cyclic / cycle-dependent nodes as #CYCLE!
        for cnode in &cycle_nodes {
            computed_values.insert(cnode.clone(), CellValue::Error(FormulaError::Cycle));
        }

        // Evaluate non-cyclic formula nodes in topological order
        for node in &topo_order {
            let val = match parsed.get(node) {
                Some(Ok(expr)) => {
                    let ctx = EvalContext {
                        workbook: self,
                        current_sheet: &node.sheet,
                        values: &computed_values,
                    };
                    ctx.eval_expr(expr)
                }
                Some(Err(e)) => CellValue::Error(*e),
                None => CellValue::Empty,
            };
            computed_values.insert(node.clone(), val);
        }

        // Build report and write computed values back into the model
        let mut computed_formulas = BTreeMap::new();
        let mut drifts = Vec::new();
        let mut errors = Vec::new();

        for node in &formula_nodes {
            let computed = computed_values
                .get(node)
                .cloned()
                .unwrap_or(CellValue::Empty);
            let cached = cached_before.get(node).cloned().unwrap_or(CellValue::Empty);

            if let Some(cell) = self
                .sheets
                .get_mut(&node.sheet)
                .and_then(|m| m.get_mut(&node.addr))
            {
                cell.value = computed.clone();
            }

            if let CellValue::Error(err) = computed {
                errors.push(CellErrorEntry {
                    cell: node.clone(),
                    error: err,
                    formula: self
                        .get_cell(&node.sheet, node.addr)
                        .and_then(|c| c.formula.clone())
                        .unwrap_or_default(),
                });
            }

            if !cached.approx_eq(&computed, 1e-6) {
                drifts.push(CacheDrift {
                    cell: node.clone(),
                    cached,
                    computed: computed.clone(),
                    formula: self
                        .get_cell(&node.sheet, node.addr)
                        .and_then(|c| c.formula.clone())
                        .unwrap_or_default(),
                });
            }

            computed_formulas.insert(node.clone(), computed);
        }

        EvalReport {
            formula_count: formula_nodes.len(),
            computed: computed_formulas,
            cycles: cycle_nodes,
            errors,
            drifts,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheDrift {
    pub cell: SheetCellAddr,
    pub cached: CellValue,
    pub computed: CellValue,
    pub formula: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CellErrorEntry {
    pub cell: SheetCellAddr,
    pub error: FormulaError,
    pub formula: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalReport {
    pub formula_count: usize,
    pub computed: BTreeMap<SheetCellAddr, CellValue>,
    pub cycles: Vec<SheetCellAddr>,
    pub errors: Vec<CellErrorEntry>,
    pub drifts: Vec<CacheDrift>,
}

/// Evaluation context for a single formula cell.
pub struct EvalContext<'a> {
    pub workbook: &'a WorkbookModel,
    pub current_sheet: &'a str,
    pub values: &'a HashMap<SheetCellAddr, CellValue>,
}

impl<'a> EvalContext<'a> {
    pub fn get_cell_value(&self, sheet: Option<&str>, addr: CellAddr) -> CellValue {
        let resolved = match sheet {
            Some(s) => match self.workbook.resolve_sheet_name(s) {
                Some(name) => name,
                None => return CellValue::Error(FormulaError::Ref),
            },
            None => self.current_sheet,
        };
        let key = SheetCellAddr {
            sheet: resolved.to_string(),
            addr,
        };
        self.values.get(&key).cloned().unwrap_or(CellValue::Empty)
    }

    pub fn eval_range_2d(&self, range: &RangeRef) -> Result<Vec<Vec<CellValue>>, FormulaError> {
        let resolved = match &range.sheet {
            Some(s) => self
                .workbook
                .resolve_sheet_name(s)
                .ok_or(FormulaError::Ref)?,
            None => self.current_sheet,
        };
        let (start, mut end) = range.normalized();
        let rows = (end.row - start.row + 1) as usize;
        let cols = (end.col - start.col + 1) as usize;
        if rows.saturating_mul(cols) > MAX_RANGE_CELLS {
            // Clip oversized full-column ranges to the sheet's used bounds
            let (max_col, max_row) = self.workbook.sheet_bounds(resolved);
            end.col = end.col.min(max_col.max(start.col));
            end.row = end.row.min(max_row.max(start.row));
            let clipped_rows = (end.row - start.row + 1) as usize;
            let clipped_cols = (end.col - start.col + 1) as usize;
            if clipped_rows.saturating_mul(clipped_cols) > MAX_RANGE_CELLS {
                return Err(FormulaError::Ref);
            }
        }

        let mut matrix = Vec::with_capacity((end.row - start.row + 1) as usize);
        for r in start.row..=end.row {
            let mut row_vec = Vec::with_capacity((end.col - start.col + 1) as usize);
            for c in start.col..=end.col {
                row_vec.push(self.get_cell_value(Some(resolved), CellAddr::new(c, r)));
            }
            matrix.push(row_vec);
        }
        Ok(matrix)
    }

    pub fn eval_range_flat(&self, range: &RangeRef) -> Result<Vec<CellValue>, FormulaError> {
        let mat = self.eval_range_2d(range)?;
        Ok(mat.into_iter().flatten().collect())
    }

    pub fn eval_expr(&self, expr: &Expr) -> CellValue {
        match expr {
            Expr::Number(n) => {
                if n.is_finite() {
                    CellValue::Number(*n)
                } else {
                    CellValue::Error(FormulaError::Num)
                }
            }
            Expr::String(s) => CellValue::Text(s.clone()),
            Expr::Bool(b) => CellValue::Bool(*b),
            Expr::Error(e) => CellValue::Error(*e),
            Expr::CellRef(c) => self.get_cell_value(c.sheet.as_deref(), c.addr),
            Expr::RangeRef(_) => CellValue::Error(FormulaError::Value),
            Expr::Percent(inner) => match self.eval_expr(inner).to_number() {
                Ok(n) => CellValue::Number(n / 100.0),
                Err(e) => CellValue::Error(e),
            },
            Expr::Unary { op, expr } => match self.eval_expr(expr).to_number() {
                Ok(n) => match op {
                    UnaryOp::Plus => CellValue::Number(n),
                    UnaryOp::Neg => CellValue::Number(-n),
                },
                Err(e) => CellValue::Error(e),
            },
            Expr::Binary { op, left, right } => self.eval_binary(*op, left, right),
            Expr::FuncCall { name, args } => call_function(name, args, self),
        }
    }

    fn eval_binary(&self, op: BinOp, left: &Expr, right: &Expr) -> CellValue {
        let l = self.eval_expr(left);
        if l.is_error() {
            return l;
        }
        let r = self.eval_expr(right);
        if r.is_error() {
            return r;
        }

        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Pow => {
                let a = match l.to_number() {
                    Ok(v) => v,
                    Err(e) => return CellValue::Error(e),
                };
                let b = match r.to_number() {
                    Ok(v) => v,
                    Err(e) => return CellValue::Error(e),
                };
                let res = match op {
                    BinOp::Add => a + b,
                    BinOp::Sub => a - b,
                    BinOp::Mul => a * b,
                    BinOp::Div => {
                        if b == 0.0 {
                            return CellValue::Error(FormulaError::Div0);
                        }
                        a / b
                    }
                    BinOp::Pow => a.powf(b),
                    _ => unreachable!(),
                };
                if res.is_finite() {
                    CellValue::Number(res)
                } else {
                    CellValue::Error(FormulaError::Num)
                }
            }
            BinOp::Concat => {
                let a = match l.to_text() {
                    Ok(v) => v,
                    Err(e) => return CellValue::Error(e),
                };
                let b = match r.to_text() {
                    Ok(v) => v,
                    Err(e) => return CellValue::Error(e),
                };
                CellValue::Text(format!("{a}{b}"))
            }
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                match l.excel_cmp(&r) {
                    Ok(ord) => {
                        let b = match op {
                            BinOp::Eq => ord == Ordering::Equal,
                            BinOp::Ne => ord != Ordering::Equal,
                            BinOp::Lt => ord == Ordering::Less,
                            BinOp::Le => ord != Ordering::Greater,
                            BinOp::Gt => ord == Ordering::Greater,
                            BinOp::Ge => ord != Ordering::Less,
                            _ => unreachable!(),
                        };
                        CellValue::Bool(b)
                    }
                    Err(e) => CellValue::Error(e),
                }
            }
        }
    }
}

/// Evaluate a standalone formula expression against an empty workbook.
pub fn eval_standalone(formula: &str) -> CellValue {
    let mut wb = WorkbookModel::new();
    wb.set_formula("Sheet1", CellAddr::new(0, 0), formula, CellValue::Empty);
    wb.evaluate();
    wb.get_cell("Sheet1", CellAddr::new(0, 0))
        .map(|c| c.value.clone())
        .unwrap_or(CellValue::Empty)
}
