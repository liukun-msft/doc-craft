pub mod addr;
pub mod ast;
pub mod eval;
pub mod functions;
pub mod lexer;
pub mod parser;
pub mod value;

pub use addr::{
    format_col, parse_cell_ref, parse_col, parse_qualified_cell_ref, CellAddr, CellRef, RangeRef,
    SheetCellAddr,
};
pub use ast::{BinOp, Expr, FormulaDeps, UnaryOp};
pub use eval::{eval_standalone, CacheDrift, CellErrorEntry, EvalReport, SheetCell, WorkbookModel};
pub use parser::{parse_formula, ParseError};
pub use value::{CellValue, FormulaError};

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn approx(val: &CellValue, expected: f64) {
        match val {
            CellValue::Number(n) => {
                assert!((n - expected).abs() < 1e-6, "expected {expected}, got {n}");
            }
            other => panic!("expected Number({expected}), got {other:?}"),
        }
    }

    #[test]
    fn arithmetic_precedence_and_unary() {
        approx(&eval_standalone("=1 + 2 * 3"), 7.0);
        approx(&eval_standalone("=(1 + 2) * 3"), 9.0);
        approx(&eval_standalone("=-5 + 2^3"), 3.0);
        approx(&eval_standalone("=50% * 200"), 100.0);
        assert_eq!(
            eval_standalone("=10 / 0"),
            CellValue::Error(FormulaError::Div0)
        );
        assert_eq!(
            eval_standalone(r#"="Rev: " & 120 & "M""#),
            CellValue::Text("Rev: 120M".into())
        );
    }

    #[test]
    fn cross_sheet_and_dag_order() {
        let mut wb = WorkbookModel::new();
        wb.set_value(
            "Q1 Revenue",
            CellAddr::from_a1("A1").unwrap(),
            CellValue::Number(100.0),
        );
        wb.set_value(
            "Q1 Revenue",
            CellAddr::from_a1("A2").unwrap(),
            CellValue::Number(250.0),
        );
        wb.set_formula(
            "Summary",
            CellAddr::from_a1("B2").unwrap(),
            "=B1 * 1.1",
            CellValue::Number(0.0), // stale cache
        );
        wb.set_formula(
            "Summary",
            CellAddr::from_a1("B1").unwrap(),
            "=SUM('Q1 Revenue'!$A$1:$A$2)",
            CellValue::Number(350.0),
        );

        let report = wb.evaluate();
        assert!(report.cycles.is_empty());
        assert!(report.errors.is_empty());
        assert_eq!(report.drifts.len(), 1);
        approx(
            &wb.get_cell("Summary", CellAddr::from_a1("B1").unwrap())
                .unwrap()
                .value,
            350.0,
        );
        approx(
            &wb.get_cell("Summary", CellAddr::from_a1("B2").unwrap())
                .unwrap()
                .value,
            385.0,
        );
    }

    #[test]
    fn circular_reference_detected() {
        let mut wb = WorkbookModel::new();
        wb.set_formula(
            "S",
            CellAddr::from_a1("A1").unwrap(),
            "=B1+1",
            CellValue::Empty,
        );
        wb.set_formula(
            "S",
            CellAddr::from_a1("B1").unwrap(),
            "=A1+1",
            CellValue::Empty,
        );
        wb.set_formula(
            "S",
            CellAddr::from_a1("C1").unwrap(),
            "=B1*2",
            CellValue::Empty,
        );
        let report = wb.evaluate();
        assert_eq!(report.cycles.len(), 3);
        assert_eq!(
            wb.get_cell("S", CellAddr::from_a1("A1").unwrap())
                .unwrap()
                .value,
            CellValue::Error(FormulaError::Cycle)
        );
        assert_eq!(
            wb.get_cell("S", CellAddr::from_a1("C1").unwrap())
                .unwrap()
                .value,
            CellValue::Error(FormulaError::Cycle)
        );
    }

    #[test]
    fn math_stat_logical_functions() {
        let mut wb = WorkbookModel::new();
        for (row, val) in [10.0, 20.0, 30.0, 40.0].into_iter().enumerate() {
            wb.set_value("S", CellAddr::new(0, row as u32), CellValue::Number(val));
        }
        wb.set_value("S", CellAddr::new(0, 4), CellValue::Text("skip".into()));
        wb.set_value("S", CellAddr::new(0, 5), CellValue::Empty);

        let checks = [
            ("=SUM(A1:A6)", 100.0),
            ("=AVERAGE(A1:A6)", 25.0),
            ("=COUNT(A1:A6)", 4.0),
            ("=COUNTA(A1:A6)", 5.0),
            ("=COUNTBLANK(A1:A6)", 1.0),
            ("=MIN(A1:A6)", 10.0),
            ("=MAX(A1:A6)", 40.0),
            ("=MEDIAN(A1:A4)", 25.0),
            ("=PRODUCT(A1:A3)", 6000.0),
            ("=ROUND(2.3456, 2)", 2.35),
            ("=ROUNDUP(2.341, 2)", 2.35),
            ("=ROUNDDOWN(2.349, 2)", 2.34),
            ("=INT(-3.2)", -4.0),
            ("=ABS(-42)", 42.0),
            ("=SQRT(81)", 9.0),
            ("=POWER(2, 10)", 1024.0),
            ("=MOD(17, 5)", 2.0),
            ("=IF(A1<A2, 1, 0)", 1.0),
            ("=IFS(A1>50, 1, A2=20, 2, TRUE(), 3)", 2.0),
            ("=IFERROR(1/0, 99)", 99.0),
            ("=IFNA(#N/A, 77)", 77.0),
        ];

        for (idx, (formula, expected)) in checks.into_iter().enumerate() {
            let addr = CellAddr::new(2, idx as u32);
            wb.set_formula("S", addr, formula, CellValue::Empty);
            wb.evaluate();
            approx(&wb.get_cell("S", addr).unwrap().value, expected);
        }

        assert_eq!(
            eval_standalone("=AND(TRUE, 1, NOT(FALSE))"),
            CellValue::Bool(true)
        );
        assert_eq!(
            eval_standalone("=OR(FALSE, 0, TRUE)"),
            CellValue::Bool(true)
        );
    }

    #[test]
    fn conditional_and_lookup_functions() {
        let mut wb = WorkbookModel::new();
        let rows = [
            ("North", "Q1", 100.0),
            ("South", "Q1", 200.0),
            ("North", "Q2", 150.0),
            ("East", "Q2", 300.0),
        ];
        for (i, (reg, q, amt)) in rows.into_iter().enumerate() {
            wb.set_value(
                "Data",
                CellAddr::new(0, i as u32),
                CellValue::Text(reg.into()),
            );
            wb.set_value(
                "Data",
                CellAddr::new(1, i as u32),
                CellValue::Text(q.into()),
            );
            wb.set_value("Data", CellAddr::new(2, i as u32), CellValue::Number(amt));
        }

        wb.set_formula(
            "Data",
            CellAddr::from_a1("E1").unwrap(),
            r#"=SUMIF(A1:A4, "North", C1:C4)"#,
            CellValue::Empty,
        );
        wb.set_formula(
            "Data",
            CellAddr::from_a1("E2").unwrap(),
            r#"=SUMIFS(C1:C4, A1:A4, "North", B1:B4, "Q2")"#,
            CellValue::Empty,
        );
        wb.set_formula(
            "Data",
            CellAddr::from_a1("E3").unwrap(),
            r#"=COUNTIF(C1:C4, ">=150")"#,
            CellValue::Empty,
        );
        wb.set_formula(
            "Data",
            CellAddr::from_a1("E4").unwrap(),
            r#"=COUNTIFS(A1:A4, "North", C1:C4, ">100")"#,
            CellValue::Empty,
        );
        wb.set_formula(
            "Data",
            CellAddr::from_a1("E5").unwrap(),
            r#"=AVERAGEIF(A1:A4, "North", C1:C4)"#,
            CellValue::Empty,
        );
        wb.set_formula(
            "Data",
            CellAddr::from_a1("E6").unwrap(),
            r#"=VLOOKUP("South", A1:C4, 3, FALSE)"#,
            CellValue::Empty,
        );
        wb.set_formula(
            "Data",
            CellAddr::from_a1("E7").unwrap(),
            r#"=XLOOKUP("East", A1:A4, C1:C4, -1)"#,
            CellValue::Empty,
        );
        wb.set_formula(
            "Data",
            CellAddr::from_a1("E8").unwrap(),
            r#"=XLOOKUP("West", A1:A4, C1:C4, -1)"#,
            CellValue::Empty,
        );
        wb.set_formula(
            "Data",
            CellAddr::from_a1("E9").unwrap(),
            r#"=INDEX(C1:C4, MATCH("South", A1:A4, 0))"#,
            CellValue::Empty,
        );
        wb.set_formula(
            "Data",
            CellAddr::from_a1("E10").unwrap(),
            r#"=HLOOKUP("Q1", B1:C4, 2, FALSE)"#,
            CellValue::Empty,
        );

        wb.evaluate();
        approx(
            &wb.get_cell("Data", CellAddr::from_a1("E1").unwrap())
                .unwrap()
                .value,
            250.0,
        );
        approx(
            &wb.get_cell("Data", CellAddr::from_a1("E2").unwrap())
                .unwrap()
                .value,
            150.0,
        );
        approx(
            &wb.get_cell("Data", CellAddr::from_a1("E3").unwrap())
                .unwrap()
                .value,
            3.0,
        );
        approx(
            &wb.get_cell("Data", CellAddr::from_a1("E4").unwrap())
                .unwrap()
                .value,
            1.0,
        );
        approx(
            &wb.get_cell("Data", CellAddr::from_a1("E5").unwrap())
                .unwrap()
                .value,
            125.0,
        );
        approx(
            &wb.get_cell("Data", CellAddr::from_a1("E6").unwrap())
                .unwrap()
                .value,
            200.0,
        );
        approx(
            &wb.get_cell("Data", CellAddr::from_a1("E7").unwrap())
                .unwrap()
                .value,
            300.0,
        );
        approx(
            &wb.get_cell("Data", CellAddr::from_a1("E8").unwrap())
                .unwrap()
                .value,
            -1.0,
        );
        approx(
            &wb.get_cell("Data", CellAddr::from_a1("E9").unwrap())
                .unwrap()
                .value,
            200.0,
        );
        assert_eq!(
            wb.get_cell("Data", CellAddr::from_a1("E10").unwrap())
                .unwrap()
                .value,
            CellValue::Text("Q1".into())
        );
    }

    #[test]
    fn text_and_financial_functions() {
        assert_eq!(
            eval_standalone(r#"=LEN("doc-craft")"#),
            CellValue::Number(9.0)
        );
        assert_eq!(
            eval_standalone(r#"=LEFT("doc-craft", 3)"#),
            CellValue::Text("doc".into())
        );
        assert_eq!(
            eval_standalone(r#"=RIGHT("doc-craft", 5)"#),
            CellValue::Text("craft".into())
        );
        assert_eq!(
            eval_standalone(r#"=MID("doc-craft", 5, 5)"#),
            CellValue::Text("craft".into())
        );
        assert_eq!(
            eval_standalone(r#"=UPPER("rust")"#),
            CellValue::Text("RUST".into())
        );
        assert_eq!(
            eval_standalone(r#"=LOWER("RUST")"#),
            CellValue::Text("rust".into())
        );
        assert_eq!(
            eval_standalone(r#"=TRIM("  hello   world  ")"#),
            CellValue::Text("hello world".into())
        );
        assert_eq!(
            eval_standalone(r#"=CONCAT("a", "-", "b")"#),
            CellValue::Text("a-b".into())
        );
        assert_eq!(
            eval_standalone(r#"=CONCATENATE("x", "y")"#),
            CellValue::Text("xy".into())
        );
        assert_eq!(
            eval_standalone(r#"=SUBSTITUTE("foo-bar-foo", "foo", "baz", 2)"#),
            CellValue::Text("foo-bar-baz".into())
        );
        assert_eq!(
            eval_standalone(r#"=TEXT(12345.6, "$#,##0.00")"#),
            CellValue::Text("$12,345.60".into())
        );
        assert_eq!(
            eval_standalone(r#"=TEXT(0.256, "0.0%")"#),
            CellValue::Text("25.6%".into())
        );

        approx(&eval_standalone("=NPV(0.1, 100, 100, 100)"), 248.685199);
        approx(&eval_standalone("=PMT(0.05/12, 12, 1200)"), -102.728978);
        approx(&eval_standalone("=FV(0.05, 10, 0, -1000)"), 1628.894627);
        approx(&eval_standalone("=PV(0.05, 10, 0, -1628.894627)"), 1000.0);
    }

    proptest! {
        #[test]
        fn arbitrary_formula_never_panics(s in ".*") {
            let _ = parse_formula(&s);
            let _ = eval_standalone(&s);
        }

        #[test]
        fn generated_arithmetic_never_panics(
            a in -1e6_f64..1e6_f64,
            b in -1e6_f64..1e6_f64,
            op in prop::sample::select(vec!["+", "-", "*", "/"])
        ) {
            let f = format!("=({a}){op}({b})");
            let val = eval_standalone(&f);
            assert!(matches!(val, CellValue::Number(_) | CellValue::Error(_)));
        }
    }
}
