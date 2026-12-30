use crate::addr::{parse_cell_ref, RangeRef};
use crate::ast::{BinOp, Expr, UnaryOp};
use crate::lexer::{tokenize, Token};
use crate::value::FormulaError;
use thiserror::Error;

const MAX_PARSE_DEPTH: usize = 64;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ParseError {
    #[error("lex error at {pos}: {message}")]
    Lex { pos: usize, message: String },
    #[error("syntax error: {0}")]
    Syntax(String),
    #[error("formula nesting exceeds maximum depth ({MAX_PARSE_DEPTH})")]
    TooDeep,
}

pub fn parse_formula(input: &str) -> Result<Expr, ParseError> {
    let tokens = tokenize(input).map_err(|e| ParseError::Lex {
        pos: e.pos,
        message: e.message,
    })?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
    };
    let expr = parser.parse_comparison()?;
    if !matches!(parser.peek(), Token::Eof) {
        return Err(ParseError::Syntax(format!(
            "unexpected trailing token {:?}",
            parser.peek()
        )));
    }
    Ok(expr)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or(&Token::Eof)
    }

    fn peek_next(&self) -> &Token {
        self.tokens.get(self.pos + 1).unwrap_or(&Token::Eof)
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn enter(&mut self) -> Result<(), ParseError> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            Err(ParseError::TooDeep)
        } else {
            Ok(())
        }
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_comparison(&mut self) -> Result<Expr, ParseError> {
        self.enter()?;
        let mut left = self.parse_concat()?;
        loop {
            let op = match self.peek() {
                Token::Eq => BinOp::Eq,
                Token::Ne => BinOp::Ne,
                Token::Lt => BinOp::Lt,
                Token::Le => BinOp::Le,
                Token::Gt => BinOp::Gt,
                Token::Ge => BinOp::Ge,
                _ => break,
            };
            self.advance();
            let right = self.parse_concat()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        self.leave();
        Ok(left)
    }

    fn parse_concat(&mut self) -> Result<Expr, ParseError> {
        self.enter()?;
        let mut left = self.parse_additive()?;
        while matches!(self.peek(), Token::Amp) {
            self.advance();
            let right = self.parse_additive()?;
            left = Expr::Binary {
                op: BinOp::Concat,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        self.leave();
        Ok(left)
    }

    fn parse_additive(&mut self) -> Result<Expr, ParseError> {
        self.enter()?;
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek() {
                Token::Plus => BinOp::Add,
                Token::Minus => BinOp::Sub,
                _ => break,
            };
            self.advance();
            let right = self.parse_multiplicative()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        self.leave();
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, ParseError> {
        self.enter()?;
        let mut left = self.parse_power()?;
        loop {
            let op = match self.peek() {
                Token::Star => BinOp::Mul,
                Token::Slash => BinOp::Div,
                _ => break,
            };
            self.advance();
            let right = self.parse_power()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        self.leave();
        Ok(left)
    }

    fn parse_power(&mut self) -> Result<Expr, ParseError> {
        self.enter()?;
        let mut left = self.parse_unary()?;
        while matches!(self.peek(), Token::Caret) {
            self.advance();
            let right = self.parse_unary()?;
            left = Expr::Binary {
                op: BinOp::Pow,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        self.leave();
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, ParseError> {
        self.enter()?;
        let res = match self.peek() {
            Token::Plus => {
                self.advance();
                let inner = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnaryOp::Plus,
                    expr: Box::new(inner),
                })
            }
            Token::Minus => {
                self.advance();
                let inner = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(inner),
                })
            }
            _ => self.parse_postfix(),
        };
        self.leave();
        res
    }

    fn parse_postfix(&mut self) -> Result<Expr, ParseError> {
        let mut expr = self.parse_primary()?;
        while matches!(self.peek(), Token::Percent) {
            self.advance();
            expr = Expr::Percent(Box::new(expr));
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, ParseError> {
        self.enter()?;
        let res = match self.peek().clone() {
            Token::Number(n) => {
                self.advance();
                Ok(Expr::Number(n))
            }
            Token::String(s) => {
                self.advance();
                Ok(Expr::String(s))
            }
            Token::Bool(b) => {
                self.advance();
                Ok(Expr::Bool(b))
            }
            Token::Error(e) => {
                self.advance();
                Ok(Expr::Error(e))
            }
            Token::LParen => {
                self.advance();
                let inner = self.parse_comparison()?;
                if !matches!(self.peek(), Token::RParen) {
                    return Err(ParseError::Syntax("expected ')'".into()));
                }
                self.advance();
                Ok(inner)
            }
            Token::QuotedSheet(sheet) => {
                self.advance();
                if !matches!(self.peek(), Token::Bang) {
                    return Err(ParseError::Syntax("expected '!' after sheet name".into()));
                }
                self.advance();
                self.parse_ref_after_sheet(Some(sheet))
            }
            Token::Ident(name) => {
                if matches!(self.peek_next(), Token::LParen) {
                    self.advance(); // ident
                    self.advance(); // '('
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Token::RParen) {
                        loop {
                            if matches!(self.peek(), Token::Comma | Token::RParen) {
                                // Omitted optional argument like INDEX(A1:B2, , 2)
                                args.push(Expr::String(String::new()));
                            } else {
                                args.push(self.parse_comparison()?);
                            }
                            if matches!(self.peek(), Token::Comma) {
                                self.advance();
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.peek(), Token::RParen) {
                        return Err(ParseError::Syntax(format!(
                            "expected ')' closing function {name}"
                        )));
                    }
                    self.advance();
                    Ok(Expr::FuncCall {
                        name: name.to_ascii_uppercase(),
                        args,
                    })
                } else if matches!(self.peek_next(), Token::Bang) {
                    self.advance(); // sheet ident
                    self.advance(); // '!'
                    self.parse_ref_after_sheet(Some(name))
                } else {
                    self.advance();
                    self.finish_cell_or_range(None, &name)
                }
            }
            other => Err(ParseError::Syntax(format!("unexpected token {other:?}"))),
        };
        self.leave();
        res
    }

    fn parse_ref_after_sheet(&mut self, sheet: Option<String>) -> Result<Expr, ParseError> {
        match self.advance() {
            Token::Ident(cell_str) => self.finish_cell_or_range(sheet, &cell_str),
            Token::Error(e) => Ok(Expr::Error(e)),
            other => Err(ParseError::Syntax(format!(
                "expected cell reference after '!', found {other:?}"
            ))),
        }
    }

    fn finish_cell_or_range(
        &mut self,
        sheet: Option<String>,
        start_ident: &str,
    ) -> Result<Expr, ParseError> {
        let Some(mut start_ref) = parse_cell_ref(start_ident) else {
            // Unrecognized identifier in Excel evaluates to #NAME?
            return Ok(Expr::Error(FormulaError::Name));
        };
        start_ref.sheet = sheet.clone();

        if matches!(self.peek(), Token::Colon) {
            self.advance();
            let end_ident = match self.advance() {
                Token::Ident(s) => s,
                other => {
                    return Err(ParseError::Syntax(format!(
                        "expected range end cell after ':', found {other:?}"
                    )))
                }
            };
            let Some(end_ref) = parse_cell_ref(&end_ident) else {
                return Ok(Expr::Error(FormulaError::Ref));
            };
            Ok(Expr::RangeRef(RangeRef {
                sheet,
                start: start_ref.addr,
                end: end_ref.addr,
            }))
        } else {
            Ok(Expr::CellRef(start_ref))
        }
    }
}
