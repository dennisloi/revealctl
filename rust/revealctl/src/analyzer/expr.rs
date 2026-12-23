//! Reveal trigger-expression parser (Reveal User Guide, "Trigger Expressions").
//!
//! ```text
//! TU1 & TU2 | TU3            &, |, ^ have equal precedence, left to right
//! !TU1 & TU2                 ! binds tighter
//! (TU1 & TU2)#2 THEN TU3     a sequence: steps joined by THEN / NEXT
//! TU1 ##5 THEN TU2           # = count (any clocks), ## = consecutive count
//! TU1 THEN (1)#200           constants 1 / 0
//! ```
//! Also accepted: and / or / xor / not (case-insensitive), as the GUI does.

use std::collections::HashMap;
use std::fmt;

use regex::Regex;

use crate::error::{Error, Result};

#[derive(Debug, Clone)]
pub enum Ast {
    Const(bool),
    Tu(usize),
    Not(Box<Ast>),
    Bin(char, Box<Ast>, Box<Ast>),
}

impl Ast {
    pub fn eval(&self, bits: u64) -> bool {
        match self {
            Ast::Const(c) => *c,
            Ast::Tu(i) => (bits >> i) & 1 == 1,
            Ast::Not(a) => !a.eval(bits),
            Ast::Bin(op, a, b) => {
                let (x, y) = (a.eval(bits), b.eval(bits));
                match op {
                    '&' => x && y,
                    '|' => x || y,
                    _ => x != y,
                }
            }
        }
    }
}

/// One sequence step: combinational part, counter, how it is entered.
#[derive(Debug, Clone)]
pub struct Step {
    pub ast: Ast,
    pub count: usize,
    pub consecutive: bool,
    /// "THEN", "NEXT", or None for the first step
    pub link: Option<String>,
    pub text: String,
}

impl Step {
    /// combinational part for a TU-match vector (bit k-1 = TUk)
    pub fn eval(&self, bits: u64) -> bool {
        self.ast.eval(bits)
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let c = if self.count == 1 {
            String::new()
        } else {
            format!("{}{}", if self.consecutive { "##" } else { "#" }, self.count)
        };
        match &self.link {
            Some(l) => write!(f, "{l} ({}){c}", self.text),
            None => write!(f, "({}){c}", self.text),
        }
    }
}

fn err<T>(s: impl Into<String>) -> Result<T> {
    Err(Error::Expr(s.into()))
}

fn tokens(s: &str) -> Result<Vec<String>> {
    let re = Regex::new(r"^\s*(##|#|&&|\|\||[&|^!()~]|\d+|[A-Za-z_]\w*)").unwrap();
    let s = s.trim();
    let mut out = vec![];
    let mut pos = 0;
    while pos < s.len() {
        let Some(m) = re.captures(&s[pos..]) else {
            return err(format!("bad character at {pos}: {:?}", &s[pos..]));
        };
        out.push(m[1].to_string());
        pos += m.get(0).unwrap().end();
        while pos < s.len() && s.as_bytes()[pos].is_ascii_whitespace() {
            pos += 1;
        }
    }
    Ok(out)
}

fn word(t: &str) -> String {
    match t.to_lowercase().as_str() {
        "and" | "&&" => "&".into(),
        "or" | "||" => "|".into(),
        "xor" => "^".into(),
        "not" | "~" => "!".into(),
        _ => t.to_string(),
    }
}

struct P<'a> {
    t: Vec<String>,
    i: usize,
    names: &'a HashMap<String, usize>,
    last_simple: bool,
}

impl P<'_> {
    fn peek(&self) -> Option<&str> {
        self.t.get(self.i).map(|s| s.as_str())
    }

    fn take(&mut self) -> Option<String> {
        let v = self.t.get(self.i).cloned();
        self.i += 1;
        v
    }

    fn atom(&mut self) -> Result<Ast> {
        let Some(t) = self.take() else { return err("unexpected end of expression") };
        let w = word(&t);
        if w == "!" {
            return Ok(Ast::Not(Box::new(self.atom()?)));
        }
        if t == "(" {
            let e = self.comb()?;
            if self.take().as_deref() != Some(")") {
                return err("missing )");
            }
            return Ok(e);
        }
        if t.chars().all(|c| c.is_ascii_digit()) {
            if t != "0" && t != "1" {
                return err(format!("constant must be 0 or 1, got {t}"));
            }
            return Ok(Ast::Const(t == "1"));
        }
        if let Some(&i) = self.names.get(&t.to_uppercase()) {
            return Ok(Ast::Tu(i));
        }
        err(format!("unknown trigger unit '{t}'"))
    }

    /// Left-to-right chain of & | ^ (equal precedence).
    fn comb(&mut self) -> Result<Ast> {
        let mut left = self.atom()?;
        let mut n = 1;
        loop {
            let op = match self.peek() {
                Some(t) => word(t),
                None => break,
            };
            if op != "&" && op != "|" && op != "^" {
                break;
            }
            self.take();
            let right = self.atom()?;
            left = Ast::Bin(op.chars().next().unwrap(), Box::new(left), Box::new(right));
            n += 1;
        }
        self.last_simple = n == 1; // count allowed only on a single TU / parenthesised group
        Ok(left)
    }

    fn step(&mut self) -> Result<Step> {
        let start = self.i;
        let ast = self.comb()?;
        let text = self.t[start..self.i.min(self.t.len())].join(" ");
        let (mut count, mut consecutive) = (1, false);
        if matches!(self.peek(), Some("#") | Some("##")) {
            if !self.last_simple {
                return err("a count (#/##) needs a single trigger unit or parentheses");
            }
            consecutive = self.take().as_deref() == Some("##");
            let n = self.take();
            match n.as_deref().and_then(|n| n.parse::<usize>().ok()) {
                Some(v) if v >= 1 => count = v,
                _ => return err("count must be a positive number"),
            }
        }
        Ok(Step { ast, count, consecutive, link: None, text })
    }
}

/// tu_names: TU names in ID order (TU1 first). `TUn` always works, even if renamed.
pub fn parse(expr: &str, tu_names: &[String]) -> Result<Vec<Step>> {
    let mut names: HashMap<String, usize> = tu_names.iter().enumerate().map(|(i, n)| (n.to_uppercase(), i)).collect();
    for i in 0..tu_names.len() {
        names.entry(format!("TU{}", i + 1)).or_insert(i);
    }
    let mut p = P { t: tokens(expr)?, i: 0, names: &names, last_simple: false };
    let mut steps = vec![];
    let mut link: Option<String> = None;
    loop {
        let mut s = p.step()?;
        s.link = link.clone();
        if link.as_deref() == Some("NEXT") && s.count > 1 && !s.consecutive {
            return err("# cannot follow NEXT (use ##)");
        }
        steps.push(s);
        let Some(t) = p.peek().map(String::from) else { break };
        let up = t.to_uppercase();
        if up == "THEN" || up == "NEXT" {
            p.take();
            link = Some(up);
            continue;
        }
        return err(format!("unexpected '{t}'"));
    }
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("TU{i}")).collect()
    }

    #[test]
    fn precedence_left_to_right() {
        let s = parse("TU2 | TU3 & TU4", &names(4)).unwrap();
        // (TU2 | TU3) & TU4: TU2 alone -> false
        assert!(!s[0].eval(0b0010));
        assert!(s[0].eval(0b1010));
    }

    #[test]
    fn sequences() {
        let s = parse("TU1 THEN (TU2 & TU3)#3 NEXT TU1 ##2", &names(3)).unwrap();
        assert_eq!(s.len(), 3);
        assert_eq!(s[1].count, 3);
        assert_eq!(s[2].link.as_deref(), Some("NEXT"));
        assert!(s[2].consecutive);
        assert_eq!(format!("{}", s[1]), "THEN (( TU2 & TU3 ))#3");
        assert!(parse("TU1 NEXT TU2 #2", &names(2)).is_err());
        assert!(parse("TU1 & TU2 #2", &names(2)).is_err());
    }
}
