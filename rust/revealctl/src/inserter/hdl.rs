//! Minimal VHDL / Verilog declaration reader.
//!
//! Not an elaborator: it only collects, per entity/module, the declared ports and signals
//! with their type, so the netlist-derived signal list can be completed with what synthesis
//! throws away: range direction (`0 to 7`), integer / enumeration / boolean types and the
//! enumeration literals, generics, and the language (VHDL names are case-insensitive and the
//! Reveal Inserter lowercases them).

use std::collections::HashMap;

use regex::Regex;

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Bit,
    Vector,
    Int,
    Enum,
    Bool,
    /// 2-D array (unsupported)
    Array,
    Other,
}

#[derive(Debug, Clone)]
pub struct Decl {
    pub name: String,
    pub kind: Kind,
    /// range expressions (strings, may use generics)
    pub left: Option<String>,
    pub right: Option<String>,
    /// Some(true) for `to` ranges; None when unknown (Verilog)
    pub ascending: Option<bool>,
    pub lo: Option<String>,
    pub hi: Option<String>,
    pub literals: Vec<String>,
    /// in / out / inout / buffer / input / output
    pub port: Option<String>,
}

impl Decl {
    fn new(name: &str, info: &TypeInfo, port: Option<String>) -> Decl {
        Decl {
            name: name.to_string(),
            kind: info.kind.clone(),
            left: info.left.clone(),
            right: info.right.clone(),
            ascending: info.ascending,
            lo: info.lo.clone(),
            hi: info.hi.clone(),
            literals: info.literals.clone(),
            port,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TypeInfo {
    pub kind: Kind,
    pub left: Option<String>,
    pub right: Option<String>,
    pub ascending: Option<bool>,
    pub lo: Option<String>,
    pub hi: Option<String>,
    pub literals: Vec<String>,
}

impl TypeInfo {
    fn kind(kind: Kind) -> TypeInfo {
        TypeInfo { kind, left: None, right: None, ascending: None, lo: None, hi: None, literals: vec![] }
    }
}

#[derive(Debug, Clone)]
pub struct Unit {
    pub name: String,
    /// "vhdl" | "verilog"
    pub lang: String,
    pub path: String,
    decls: Vec<Decl>,
    index: HashMap<String, usize>,
    /// [(name, default expression)]
    pub generics: Vec<(String, Option<String>)>,
}

impl Unit {
    fn new(name: &str, lang: &str, path: &str) -> Unit {
        Unit { name: name.into(), lang: lang.into(), path: path.into(), decls: vec![], index: HashMap::new(), generics: vec![] }
    }

    pub fn decls(&self) -> &[Decl] {
        &self.decls
    }

    pub fn find(&self, name: &str) -> Option<&Decl> {
        let key = if self.lang == "vhdl" { name.to_lowercase() } else { name.to_string() };
        self.index.get(&key).map(|&i| &self.decls[i])
    }

    fn get_mut(&mut self, name: &str) -> Option<&mut Decl> {
        let i = *self.index.get(name)?;
        Some(&mut self.decls[i])
    }

    /// insert or replace, keeping the first insertion position (Python dict semantics)
    fn put(&mut self, d: Decl) {
        if let Some(&i) = self.index.get(&d.name) {
            self.decls[i] = d;
        } else {
            self.index.insert(d.name.clone(), self.decls.len());
            self.decls.push(d);
        }
    }
}

// --------------------------------------------------------------------------- VHDL
const VEC_TYPES: &str = r"(?:std_logic_vector|std_ulogic_vector|unsigned|signed|bit_vector)";

fn split_top(s: &str, sep: char) -> Vec<String> {
    let (mut out, mut depth, mut cur) = (vec![], 0i32, String::new());
    for ch in s.chars() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
        }
        if ch == sep && depth == 0 {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// s[start] == '(' -> inside text
fn paren_block(s: &str, start: usize) -> String {
    let mut depth = 0;
    for (i, ch) in s[start..].char_indices() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
            if depth == 0 {
                return s[start + 1..start + i].to_string();
            }
        }
    }
    s[start + 1..].to_string()
}

fn vhdl_type(t: &str, types: &HashMap<String, TypeInfo>) -> TypeInfo {
    let t = Regex::new(r"(?s):=.*$").unwrap().replace(t, "").trim().to_string();
    let tl = t.to_lowercase();
    if let Some(m) = Regex::new(&format!(r"(?s)^{VEC_TYPES}\s*\((.*)\)\s*$")).unwrap().captures(&tl) {
        let r = m[1].trim().to_string();
        if let Some(m2) = Regex::new(r"(?s)^(.*?)\s+(downto|to)\s+(.*)$").unwrap().captures(&r) {
            return TypeInfo {
                left: Some(m2[1].trim().into()),
                right: Some(m2[3].trim().into()),
                ascending: Some(&m2[2] == "to"),
                ..TypeInfo::kind(Kind::Vector)
            };
        }
        return TypeInfo::kind(Kind::Other);
    }
    if Regex::new(r"^(std_logic|std_ulogic|bit)\s*$").unwrap().is_match(&tl) {
        return TypeInfo::kind(Kind::Bit);
    }
    if Regex::new(r"^boolean\s*$").unwrap().is_match(&tl) {
        return TypeInfo::kind(Kind::Bool);
    }
    if let Some(m) = Regex::new(r"(?s)^(integer|natural|positive)(?:\s+range\s+(.*?)\s+(to|downto)\s+(.*))?\s*$").unwrap().captures(&tl) {
        let (lo, hi) = if let Some(a) = m.get(2) {
            if &m[3] == "to" { (a.as_str().to_string(), m[4].to_string()) } else { (m[4].to_string(), a.as_str().to_string()) }
        } else {
            match &m[1] {
                "integer" => ("-2147483648".into(), "2147483647".into()),
                "natural" => ("0".into(), "2147483647".into()),
                _ => ("1".into(), "2147483647".into()),
            }
        };
        return TypeInfo { lo: Some(lo.trim().into()), hi: Some(hi.trim().into()), ..TypeInfo::kind(Kind::Int) };
    }
    if let Some(m) = Regex::new(r"^(\w+)").unwrap().captures(&tl) {
        if let Some(ti) = types.get(&m[1]) {
            return ti.clone();
        }
    }
    TypeInfo::kind(Kind::Other)
}

/// type/subtype declarations anywhere in the text (packages included)
fn vhdl_types(text: &str) -> HashMap<String, TypeInfo> {
    let mut types = HashMap::new();
    let lit = Regex::new(r"^(\w+|'.')$").unwrap();
    for m in Regex::new(r"(?is)\btype\s+(\w+)\s+is\s+\(([^;]*?)\)\s*;").unwrap().captures_iter(text) {
        let lits: Vec<String> = m[2].split(',').map(|x| x.trim().to_string()).collect();
        if lits.iter().all(|x| lit.is_match(x)) {
            types.insert(m[1].to_lowercase(), TypeInfo { literals: lits, ..TypeInfo::kind(Kind::Enum) });
        }
    }
    for m in Regex::new(r"(?is)\btype\s+(\w+)\s+is\s+array\s*\(([^;]*?)\)\s+of\s+([^;]+);").unwrap().captures_iter(text) {
        types.insert(m[1].to_lowercase(), TypeInfo::kind(Kind::Array));
    }
    let subs: Vec<(String, String)> = Regex::new(r"(?is)\bsubtype\s+(\w+)\s+is\s+([^;]+);")
        .unwrap()
        .captures_iter(text)
        .map(|m| (m[1].to_lowercase(), m[2].to_string()))
        .collect();
    for (n, t) in subs {
        let ti = vhdl_type(&t, &types);
        types.insert(n, ti);
    }
    types
}

/// position of the `end [entity] [name];` that closes entity `name`, searching from `from`
fn entity_end(text: &str, from: usize, name: &str) -> Option<(usize, usize)> {
    let re = Regex::new(r"(?i)\bend\b(\s+entity\b)?(\s+(\w+))?\s*;").unwrap();
    let mut pos = from;
    while let Some(m) = re.captures_at(text, pos) {
        let whole = m.get(0).unwrap();
        let ok = match m.get(3) {
            None => true,
            Some(w) => w.as_str().eq_ignore_ascii_case(name),
        };
        if ok {
            return Some((whole.start(), whole.end()));
        }
        pos = whole.start() + 1;
    }
    None
}

pub fn parse_vhdl(text: &str, path: &str) -> HashMap<String, Unit> {
    let text = Regex::new(r"--[^\n]*").unwrap().replace_all(text, "").to_string();
    let types = vhdl_types(&text);
    let mut units: HashMap<String, Unit> = HashMap::new();
    let ent = Regex::new(r"(?i)\bentity\s+(\w+)\s+is\b").unwrap();
    let mut pos = 0;
    while let Some(m) = ent.captures_at(&text, pos) {
        let name = m[1].to_string();
        let body_start = m.get(0).unwrap().end();
        let Some((bend, after)) = entity_end(&text, body_start, &name) else { break };
        pos = after;
        let body = &text[body_start..bend];
        let mut u = Unit::new(&name.to_lowercase(), "vhdl", path);
        if let Some(g) = Regex::new(r"(?i)\bgeneric\s*\(").unwrap().find(body) {
            let inner = paren_block(body, g.end() - 1);
            for item in split_top(&inner, ';') {
                if let Some((names, rest)) = item.split_once(':') {
                    let default = rest.split_once(":=").map(|(_, d)| d.trim().to_string());
                    for n in names.split(',') {
                        u.generics.push((n.trim().to_lowercase(), default.clone()));
                    }
                }
            }
        }
        if let Some(p) = Regex::new(r"(?i)\bport\s*\(").unwrap().find(body) {
            let inner = paren_block(body, p.end() - 1);
            let md_re = Regex::new(r"(?is)^\s*(in|out|inout|buffer)\s+(.*)$").unwrap();
            for item in split_top(&inner, ';') {
                let Some((names, rest)) = item.split_once(':') else { continue };
                let Some(md) = md_re.captures(rest) else { continue };
                let info = vhdl_type(&md[2], &types);
                for n in names.split(',') {
                    let n = n.trim().to_lowercase();
                    u.put(Decl::new(&n, &info, Some(md[1].to_lowercase())));
                }
            }
        }
        units.insert(u.name.clone(), u);
    }
    let arch = Regex::new(r"(?is)\barchitecture\s+\w+\s+of\s+(\w+)\s+is\b(.*?)\bbegin\b").unwrap();
    let sig_re = Regex::new(r"(?is)\bsignal\s+([\w\s,]+?)\s*:\s*([^;]+);").unwrap();
    for m in arch.captures_iter(&text) {
        let key = m[1].to_lowercase();
        let u = units.entry(key.clone()).or_insert_with(|| Unit::new(&key, "vhdl", path));
        let decl_text = &m[2];
        let mut local = types.clone();
        local.extend(vhdl_types(decl_text));
        for sm in sig_re.captures_iter(decl_text) {
            let info = vhdl_type(&sm[2], &local);
            for n in sm[1].split(',') {
                let n = n.trim().to_lowercase();
                u.put(Decl::new(&n, &info, None));
            }
        }
    }
    units
}

// ------------------------------------------------------------------------ Verilog
fn strip_verilog(text: &str) -> String {
    let t = Regex::new(r"(?s)/\*.*?\*/").unwrap().replace_all(text, " ");
    Regex::new(r"//[^\n]*").unwrap().replace_all(&t, "").to_string()
}

/// Verilog declarations in `part`: (keyword, range, names text) - the end of the names is
/// the first ';' or ')' or `, input|output|inout` (Python used a lookahead here)
fn verilog_decls(part: &str) -> Vec<(String, Option<String>, String)> {
    let head = Regex::new(r"(?s)\b(input|output|inout|wire|reg|logic|integer)\b\s*(?:(?:wire|reg|logic)\s+)?(?:signed\s+)?(\[[^\]]*\])?\s*")
        .unwrap();
    let next_port = Regex::new(r",\s*(?:input|output|inout)\b").unwrap();
    let mut out = vec![];
    let mut pos = 0;
    while let Some(m) = head.captures_at(part, pos) {
        let end = m.get(0).unwrap().end();
        let rest = &part[end..];
        let term = rest.find([';', ')']);
        let np = next_port.find(rest).map(|x| x.start());
        let stop = match (term, np) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let start = m.get(0).unwrap().start();
        match stop {
            Some(s) if !rest[..s].contains('(') => {
                out.push((m[1].to_string(), m.get(2).map(|x| x.as_str().to_string()), rest[..s].to_string()));
                pos = end + s;
            }
            _ => pos = start + 1,
        }
        if pos <= start {
            pos = start + 1;
        }
    }
    out
}

pub fn parse_verilog(text: &str, path: &str) -> HashMap<String, Unit> {
    let text = strip_verilog(text);
    let mut units = HashMap::new();
    let modre = Regex::new(r"(?s)\bmodule\s+(\w+)\s*(#\s*\(.*?\))?\s*(\(.*?\))?\s*;(.*?)\bendmodule\b").unwrap();
    let param = Regex::new(r"\bparameter\s+(?:\w+\s+)?(\w+)\s*=\s*([^,;)]+)").unwrap();
    let eq = Regex::new(r"=.*$").unwrap();
    let br = Regex::new(r"\[.*$").unwrap();
    let ident = Regex::new(r"^[A-Za-z_]\w*$").unwrap();
    for m in modre.captures_iter(&text) {
        let mut u = Unit::new(&m[1], "verilog", path);
        let params = format!("{}{}", m.get(2).map(|x| x.as_str()).unwrap_or(""), &m[4]);
        for pm in param.captures_iter(&params) {
            u.generics.push((pm[1].to_string(), Some(pm[2].trim().to_string())));
        }
        let header = m.get(3).map(|x| x.as_str().to_string()).unwrap_or_default();
        for part in [header.as_str(), &m[4]] {
            for (kw, rng, names) in verilog_decls(part) {
                let port = if ["input", "output", "inout"].contains(&kw.as_str()) { Some(kw.clone()) } else { None };
                let info = if kw == "integer" {
                    TypeInfo { lo: Some("-2147483648".into()), hi: Some("2147483647".into()), ..TypeInfo::kind(Kind::Int) }
                } else if let Some(r) = &rng {
                    let inner = &r[1..r.len() - 1];
                    let (l, rr) = inner.split_once(':').map(|(a, b)| (a.trim(), b.trim())).unwrap_or((inner, inner));
                    TypeInfo { left: Some(l.into()), right: Some(rr.into()), ascending: None, ..TypeInfo::kind(Kind::Vector) }
                } else {
                    TypeInfo::kind(Kind::Bit)
                };
                for n in names.split(',') {
                    let n = eq.replace(n, "").trim().to_string();
                    let n = br.replace(&n, "").trim().to_string();
                    if ident.is_match(&n) && !["wire", "reg", "logic", "signed"].contains(&n.as_str()) {
                        let replace = match u.find(&n) {
                            None => true,
                            Some(old) => old.kind == Kind::Bit && info.kind != Kind::Bit,
                        };
                        if replace {
                            let old_port = u.find(&n).and_then(|o| o.port.clone());
                            u.put(Decl::new(&n, &info, port.clone().or(old_port)));
                        } else if port.is_some() {
                            if let Some(old) = u.get_mut(&n) {
                                if old.port.is_none() {
                                    old.port = port.clone();
                                }
                            }
                        }
                    }
                }
            }
        }
        units.insert(u.name.clone(), u);
    }
    units
}

pub fn parse_file(path: &str, lang: Option<&str>) -> HashMap<String, Unit> {
    let Ok(bytes) = std::fs::read(path) else { return HashMap::new() };
    let text = String::from_utf8_lossy(&bytes);
    let lang = lang.map(String::from).unwrap_or_else(|| {
        let l = path.to_lowercase();
        if l.ends_with(".vhd") || l.ends_with(".vhdl") { "vhdl".into() } else { "verilog".into() }
    });
    if lang == "vhdl" { parse_vhdl(&text, path) } else { parse_verilog(&text, path) }
}

// ------------------------------------------------------------ integer expressions
/// Evaluate a simple integer expression with generics substituted (Python semantics:
/// `/` floors, `mod`/`%` takes the divisor's sign, `**` power); None if impossible.
pub fn eval_int(expr: Option<&str>, env: &HashMap<String, i64>) -> Option<i64> {
    let e = expr?.trim().to_lowercase();
    let e = Regex::new(r"\b([a-z_]\w*)\b")
        .unwrap()
        .replace_all(&e, |c: &regex::Captures| env.get(&c[1]).map(|v| v.to_string()).unwrap_or_else(|| c[1].to_string()))
        .to_string();
    let e = Regex::new(r"\bmod\b").unwrap().replace_all(&e, "%").to_string();
    if !e.chars().all(|c| c.is_ascii_digit() || " \t\n+-*/%()".contains(c)) || e.trim().is_empty() {
        return None;
    }
    let toks: Vec<char> = e.chars().filter(|c| !c.is_whitespace()).collect();
    let mut p = 0usize;
    let v = expr_add(&toks, &mut p)?;
    if p != toks.len() { None } else { Some(v) }
}

fn floor_div(a: i64, b: i64) -> Option<i64> {
    if b == 0 {
        return None;
    }
    let q = a / b;
    Some(if (a % b != 0) && ((a < 0) != (b < 0)) { q - 1 } else { q })
}

fn py_mod(a: i64, b: i64) -> Option<i64> {
    let q = floor_div(a, b)?;
    Some(a - q * b)
}

fn expr_add(t: &[char], p: &mut usize) -> Option<i64> {
    let mut v = expr_mul(t, p)?;
    while *p < t.len() && (t[*p] == '+' || t[*p] == '-') {
        let op = t[*p];
        *p += 1;
        let r = expr_mul(t, p)?;
        v = if op == '+' { v.checked_add(r)? } else { v.checked_sub(r)? };
    }
    Some(v)
}

fn expr_mul(t: &[char], p: &mut usize) -> Option<i64> {
    let mut v = expr_unary(t, p)?;
    loop {
        if *p < t.len() && t[*p] == '*' && !(*p + 1 < t.len() && t[*p + 1] == '*') {
            *p += 1;
            v = v.checked_mul(expr_unary(t, p)?)?;
        } else if *p < t.len() && t[*p] == '/' {
            *p += 1;
            v = floor_div(v, expr_unary(t, p)?)?;
        } else if *p < t.len() && t[*p] == '%' {
            *p += 1;
            v = py_mod(v, expr_unary(t, p)?)?;
        } else {
            return Some(v);
        }
    }
}

fn expr_unary(t: &[char], p: &mut usize) -> Option<i64> {
    if *p < t.len() && (t[*p] == '-' || t[*p] == '+') {
        let neg = t[*p] == '-';
        *p += 1;
        let v = expr_unary(t, p)?;
        return Some(if neg { -v } else { v });
    }
    expr_pow(t, p)
}

fn expr_pow(t: &[char], p: &mut usize) -> Option<i64> {
    let base = expr_atom(t, p)?;
    if *p + 1 < t.len() && t[*p] == '*' && t[*p + 1] == '*' {
        *p += 2;
        let e = expr_unary(t, p)?; // right associative, binds tighter than unary on the left
        if e < 0 {
            return None;
        }
        return base.checked_pow(e as u32);
    }
    Some(base)
}

fn expr_atom(t: &[char], p: &mut usize) -> Option<i64> {
    if *p < t.len() && t[*p] == '(' {
        *p += 1;
        let v = expr_add(t, p)?;
        if *p < t.len() && t[*p] == ')' {
            *p += 1;
            return Some(v);
        }
        return None;
    }
    let s = *p;
    while *p < t.len() && t[*p].is_ascii_digit() {
        *p += 1;
    }
    if s == *p {
        return None;
    }
    t[s..*p].iter().collect::<String>().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval() {
        let env: HashMap<String, i64> = [("w".to_string(), 16)].into();
        assert_eq!(eval_int(Some("W - 1"), &env), Some(15));
        assert_eq!(eval_int(Some("2**4 - 1"), &env), Some(15));
        assert_eq!(eval_int(Some("-7 / 2"), &env), Some(-4));
        assert_eq!(eval_int(Some("-7 mod 2"), &env), Some(1));
        assert_eq!(eval_int(Some("x + 1"), &env), None);
    }

    #[test]
    fn verilog_ports() {
        let u = parse_verilog("module m (input clk, output [7:0] q, output par);\n reg [0:3] A = 0;\nendmodule", "x.v");
        let m = &u["m"];
        assert_eq!(m.find("q").unwrap().left.as_deref(), Some("7"));
        assert_eq!(m.find("clk").unwrap().port.as_deref(), Some("input"));
        assert_eq!(m.find("A").unwrap().left.as_deref(), Some("0"));
    }
}
