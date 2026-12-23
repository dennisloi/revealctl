//! Trigger-expression syntax check as the Inserter's DRC does it (Reveal User Guide).
//!
//! `check(expr, tu_names) -> (steps, max_count, used TU names)`. Unlike the Analyzer, a TU
//! that was renamed no longer answers to `TUn`.

use regex::Regex;

fn tokens(s: &str) -> Result<Vec<String>, String> {
    let re = Regex::new(r"^\s*(##|#|&&|\|\||[&|^!~()]|\d+|[A-Za-z_]\w*)").unwrap();
    let s = s.trim_end();
    let mut out = vec![];
    let mut pos = 0;
    while pos < s.len() {
        if s[pos..].trim().is_empty() {
            break;
        }
        match re.captures(&s[pos..]) {
            Some(m) => {
                out.push(m[1].to_string());
                pos += m.get(0).unwrap().end();
            }
            None => return Err(format!("unexpected character at position {pos}: {:?}", &s[pos..])),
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

pub fn check(expr: &str, tu_names: &[String]) -> Result<(usize, usize, Vec<String>), String> {
    if expr.trim().is_empty() {
        return Err("empty expression".into());
    }
    let toks = tokens(expr)?;
    let names: std::collections::HashMap<String, String> = tu_names.iter().map(|n| (n.to_uppercase(), n.clone())).collect();
    let mut i = 0usize;
    let mut used = vec![];
    let ident = Regex::new(r"^[A-Za-z_]\w*$").unwrap();

    fn take(toks: &[String], i: &mut usize, expr: &str) -> Result<String, String> {
        let t = toks.get(*i).cloned().ok_or_else(|| format!("unexpected end after {:?}", expr.trim()))?;
        *i += 1;
        Ok(t)
    }
    #[allow(clippy::too_many_arguments)]
    fn atom(toks: &[String], i: &mut usize, expr: &str, names: &std::collections::HashMap<String, String>,
            used: &mut Vec<String>, ident: &Regex) -> Result<bool, String> {
        let t = take(toks, i, expr)?;
        if word(&t) == "!" {
            atom(toks, i, expr, names, used, ident)?;
            return Ok(false);
        }
        if t == "(" {
            comb(toks, i, expr, names, used, ident)?;
            if take(toks, i, expr)? != ")" {
                return Err("missing ')'".into());
            }
            return Ok(true);
        }
        if t.chars().all(|c| c.is_ascii_digit()) {
            if t != "0" && t != "1" {
                return Err(format!("constant must be 0 or 1, not {t}"));
            }
            return Ok(false);
        }
        if let Some(n) = names.get(&t.to_uppercase()) {
            used.push(n.clone());
            return Ok(true);
        }
        if ident.is_match(&t) {
            return Err(format!("'{t}' is not a valid trigger unit name"));
        }
        Err(format!("unexpected '{t}'"))
    }
    fn comb(toks: &[String], i: &mut usize, expr: &str, names: &std::collections::HashMap<String, String>,
            used: &mut Vec<String>, ident: &Regex) -> Result<bool, String> {
        let single = atom(toks, i, expr, names, used, ident)?;
        let mut n = 1;
        while let Some(t) = toks.get(*i) {
            let w = word(t);
            if w != "&" && w != "|" && w != "^" {
                break;
            }
            *i += 1;
            atom(toks, i, expr, names, used, ident)?;
            n += 1;
        }
        Ok(single && n == 1)
    }

    let (mut steps, mut max_count) = (0usize, 1usize);
    let mut link: Option<String> = None;
    loop {
        let countable = comb(&toks, &mut i, expr, &names, &mut used, &ident)?;
        if matches!(toks.get(i).map(|s| s.as_str()), Some("#") | Some("##")) {
            let op = take(&toks, &mut i, expr)?;
            if !countable {
                return Err("a count (#/##) needs a single trigger unit or a parenthesised group".into());
            }
            let n = take(&toks, &mut i, expr)?;
            let v: usize = n.parse().ok().filter(|v| *v >= 1).ok_or("count must be a positive number")?;
            if link.as_deref() == Some("NEXT") && op == "#" {
                return Err("'#' cannot be used in a step entered with NEXT (use '##')".into());
            }
            max_count = max_count.max(v);
        }
        steps += 1;
        let Some(t) = toks.get(i).cloned() else { break };
        let up = t.to_uppercase();
        if up == "THEN" || up == "NEXT" {
            i += 1;
            link = Some(up);
            continue;
        }
        if t == "#" || t == "##" {
            return Err("only one count (#/##) per sequence step".into());
        }
        return Err(format!("unexpected '{t}'"));
    }
    Ok((steps, max_count, used))
}
