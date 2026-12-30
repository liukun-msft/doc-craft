use crate::addr::{CellRef, RangeRef};
use crate::value::FormulaError;

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Number(f64),
    String(String),
    Bool(bool),
    Error(FormulaError),
    CellRef(CellRef),
    RangeRef(RangeRef),
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Percent(Box<Expr>),
    FuncCall {
        name: String,
        args: Vec<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Plus,
    Neg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
    Concat,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// References discovered in a parsed formula AST.
#[derive(Debug, Clone, Default)]
pub struct FormulaDeps {
    pub cells: Vec<CellRef>,
    pub ranges: Vec<RangeRef>,
}

impl Expr {
    pub fn collect_deps(&self, out: &mut FormulaDeps) {
        match self {
            Expr::Number(_) | Expr::String(_) | Expr::Bool(_) | Expr::Error(_) => {}
            Expr::CellRef(c) => out.cells.push(c.clone()),
            Expr::RangeRef(r) => out.ranges.push(r.clone()),
            Expr::Unary { expr, .. } | Expr::Percent(expr) => expr.collect_deps(out),
            Expr::Binary { left, right, .. } => {
                left.collect_deps(out);
                right.collect_deps(out);
            }
            Expr::FuncCall { args, .. } => {
                for arg in args {
                    arg.collect_deps(out);
                }
            }
        }
    }
}
