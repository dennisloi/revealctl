//! Probe specification: what to trace and trigger on (TOML or JSON).
//!
//! ```toml
//! netlist = "impl1"                       # implementation dir after Synthesize Design
//! [core]
//! clock = "clk"
//! depth = 1024
//! trace = ["cnt16", "u_lfsr/r[7:0]", { bus = "status", signals = ["pulse", "flag"] }]
//! [[tu]]
//! signals = ["cnt16"]
//! op = "=="
//! value = "0x12xx"
//! [[te]]
//! expr = "TU1"
//! ```
//! [`build`] resolves every signal against the [`Design`] and returns a [`Core`] ready for
//! the design rule check and the writers.

use std::path::Path;

use regex::Regex;
use serde_json::Value;

use super::design::{Design, SigKind, Signal, Tokens};
use super::expr;
use super::Problem;
use crate::error::{Error, Result};

pub const OPS: [&str; 9] = ["==", "!=", ">", ">=", "<", "<=", "rise", "fall", "serial"];
pub const RADIX: [&str; 4] = ["bin", "oct", "dec", "hex"];

pub fn op_code(op: &str) -> Option<u8> {
    OPS.iter().position(|o| *o == op).map(|p| p as u8)
}

fn op_alias(op: &str) -> String {
    match op {
        ".re." | "rising" => "rise".into(),
        ".fe." | "falling" => "fall".into(),
        ".sc." | "serial_compare" => "serial".into(),
        "=" => "==".into(),
        o => o.into(),
    }
}

fn radix_code(r: &str) -> Option<u8> {
    RADIX.iter().position(|x| *x == r).map(|p| p as u8)
}

/// A (slice of a) design signal as used in a trace list or a trigger unit.
#[derive(Debug, Clone)]
pub struct Ref {
    pub sig: Signal,
    pub left: Option<i64>,
    pub right: Option<i64>,
}

impl Ref {
    pub fn new(sig: Signal, left: Option<i64>, right: Option<i64>) -> Ref {
        let (left, right) = if sig.is_bus() && left.is_none() { (sig.left, sig.right) } else { (left, right) };
        Ref { sig, left, right }
    }

    pub fn name(&self) -> &str {
        &self.sig.name
    }

    pub fn is_bus(&self) -> bool {
        self.left.is_some()
    }

    pub fn width(&self) -> usize {
        match (self.left, self.right) {
            (Some(l), Some(r)) => ((l - r).unsigned_abs() + 1) as usize,
            _ => 1,
        }
    }

    pub fn bits(&self) -> Vec<Option<i64>> {
        match (self.left, self.right) {
            (Some(l), Some(r)) => (l.min(r)..=l.max(r)).map(Some).collect(),
            _ => vec![None],
        }
    }

    pub fn full(&self) -> bool {
        !self.sig.is_bus() || (self.left, self.right) == (self.sig.left, self.sig.right)
    }

    pub fn tu_sig(&self) -> String {
        match (self.left, self.right) {
            (Some(l), Some(r)) => format!("(BUS){}[{l}:{r}],", self.name()),
            _ => format!("{},", self.name()),
        }
    }
}

impl std::fmt::Display for Ref {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.left, self.right) {
            (Some(l), Some(r)) => write!(f, "{}[{l}:{r}]", self.name()),
            _ => f.write_str(self.name()),
        }
    }
}

/// A trace list entry: a signal (slice) or a user-defined bus (Inserter group / rename).
#[derive(Debug, Clone)]
pub enum TraceItem {
    Sig(Ref),
    Group(String, Vec<Ref>),
}

impl TraceItem {
    pub fn width(&self) -> usize {
        match self {
            TraceItem::Sig(r) => r.width(),
            TraceItem::Group(_, refs) => refs.iter().map(|r| r.width()).sum(),
        }
    }

    pub fn refs(&self) -> Vec<&Ref> {
        match self {
            TraceItem::Sig(r) => vec![r],
            TraceItem::Group(_, refs) => refs.iter().collect(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Tu {
    pub id: u32,
    pub name: String,
    pub refs: Vec<Ref>,
    pub op: u8,
    /// digits as stored in the .rvs (binary padded to the width; token name for booleans)
    pub value: String,
    pub radix: u8,
    pub serial: usize,
}

impl Tu {
    pub fn width(&self) -> usize {
        self.refs.iter().map(|r| r.width()).sum()
    }
}

#[derive(Debug, Clone)]
pub struct Te {
    pub id: u32,
    pub name: String,
    pub expr: String,
    pub max_sequence: usize,
    pub max_count: usize,
    pub ebr: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct TriggerOut {
    pub net: String,
    /// IO | NET | BOTH
    pub kind: String,
    pub active_low: bool,
    pub min_pulse: i64,
}

#[derive(Debug, Clone)]
pub struct Core {
    pub name: String,
    pub clock: Option<Ref>,
    pub depth: usize,
    pub dram: bool,
    pub timestamp: usize,
    pub include_trigger: bool,
    pub multiple: bool,
    pub min_samples: usize,
    /// (signal, active_low)
    pub sample_enable: Option<(Ref, bool)>,
    pub final_counter: usize,
    pub radix: u8,
    pub trigger_out: Option<TriggerOut>,
    /// (enable, active_low, triggers)
    pub por: Option<(Ref, bool, i64)>,
    pub trace: Vec<TraceItem>,
    pub tus: Vec<Tu>,
    pub tes: Vec<Te>,
    pub signature: u32,
    /// found while resolving names
    pub problems: Vec<Problem>,
}

// ------------------------------------------------------------------ value helpers
/// Python str() of a JSON/TOML value
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Null => "None".into(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(k))
}

fn as_int(v: Option<&Value>, default: i64) -> std::result::Result<i64, String> {
    match v {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b as i64),
        Some(Value::Number(n)) => n.as_i64().or(n.as_f64().map(|f| f as i64)).ok_or_else(|| format!("bad number {n}")),
        Some(Value::String(s)) => s.trim().parse().map_err(|_| format!("'{s}' is not a number")),
        Some(o) => Err(format!("{o} is not a number")),
    }
}

/// Python `_bool`: strings 1/true/yes/on, else truthiness
fn py_bool(v: Option<&Value>) -> bool {
    match v {
        Some(Value::String(s)) => ["1", "true", "yes", "on"].contains(&s.to_lowercase().as_str()),
        other => truthy(other),
    }
}

/// Read a TOML or JSON spec file into a generic value.
pub fn read_spec(path: &str) -> Result<Value> {
    let text = std::fs::read_to_string(path).map_err(|e| Error::Io(format!("{path}: {e}")))?;
    parse_spec(&text, path.ends_with(".json"))
}

pub fn parse_spec(text: &str, json: bool) -> Result<Value> {
    if json {
        return serde_json::from_str(text).map_err(|e| Error::Value(format!("spec: {e}")));
    }
    let t: toml::Value = toml::from_str(text).map_err(|e| Error::Value(format!("spec: {e}")))?;
    serde_json::to_value(t).map_err(|e| Error::Value(format!("spec: {e}")))
}

/// the spec's `netlist`, relative to the spec file
pub fn netlist_path(spec: &Value, spec_path: &str) -> Option<String> {
    let n = get(spec, "netlist")?.as_str()?;
    if Path::new(n).is_absolute() {
        return Some(n.into());
    }
    let base = std::fs::canonicalize(spec_path).ok().and_then(|p| p.parent().map(|x| x.to_path_buf()));
    Some(base.map(|b| b.join(n).to_string_lossy().to_string()).unwrap_or_else(|| n.into()))
}

// ------------------------------------------------------------------ resolution
fn problem(c: &mut Vec<Problem>, sev: &str, m: String) {
    c.push(Problem::new(sev, m));
}

/// 'u_cnt/c', 'u_cnt/c[7:4]', 'MixedCase' -> Ref (None + problem if not found)
pub fn resolve(design: &Design, text: &str, probs: &mut Vec<Problem>, what: &str) -> Option<Ref> {
    let t = text.trim();
    let m = Regex::new(r"(?i)^(.*?)\s*[\[(]\s*(-?\d+)\s*(?::|\s+(?:downto|to)\s+)\s*(-?\d+)\s*[\])]$").unwrap().captures(t);
    let m1 = if m.is_none() { Regex::new(r"^(.*?)\s*[\[(]\s*(-?\d+)\s*[\])]$").unwrap().captures(t) } else { None };
    let base = m.as_ref().map(|x| x[1].to_string()).or(m1.as_ref().map(|x| x[1].to_string())).unwrap_or(t.to_string());
    let Some(sig) = design.lookup(&base) else {
        let hint = design.similar(&base, 5);
        problem(
            probs,
            "error",
            format!(
                "{what}: signal '{base}' not found in the synthesized design{}",
                if hint.is_empty() { String::new() } else { format!(" (similar: {})", hint.join(", ")) }
            ),
        );
        return None;
    };
    let sig = sig.clone();
    // integers and enumerations are buses with a token set, as the Inserter
    // writes them; Diamond 3.14 builds and captures them (checked on hardware)
    if !sig.missing_bits.is_empty() {
        problem(probs, "info", format!("{what}: '{}' bits {:?} are optimised away in the netlist; the Inserter taps the RTL, so they are kept", sig.name, sig.missing_bits));
    }
    if !sig.in_netlist {
        problem(probs, "info", format!("{what}: '{}' was merged into another net by synthesis; it exists in the RTL, where the core is inserted", sig.name));
    }
    if m.is_some() || m1.is_some() {
        let (Some(sl), Some(sr)) = (sig.left, sig.right) else {
            problem(probs, "error", format!("{what}: '{}' is a single bit, it has no range", sig.name));
            return None;
        };
        let l: i64 = if let Some(m) = &m { m[2].parse().unwrap() } else { m1.as_ref().unwrap()[2].parse().unwrap() };
        let r: i64 = if let Some(m) = &m { m[3].parse().unwrap() } else { l };
        let (lo, hi) = (sl.min(sr), sl.max(sr));
        if !(lo <= l && l <= hi && lo <= r && r <= hi) {
            problem(probs, "error", format!("{what}: range [{l}:{r}] outside {}[{sl}:{sr}]", sig.name));
            return None;
        }
        if m.is_some() && (l > r) != (sl > sr) && l != r {
            problem(probs, "error", format!("{what}: '{}' is declared [{sl}:{sr}]; write the slice in the same direction", sig.name));
            return None;
        }
        return Some(Ref::new(sig, Some(l), Some(r)));
    }
    Some(Ref::new(sig, None, None))
}

/// '0x12xx' / '0b01x' / '0o17' / '4660' / digits in the default radix -> (digits, radix)
pub fn parse_value(v: &Value, width: usize, radix_default: u8, op: &str) -> std::result::Result<(String, u8), String> {
    let mut s = py_str(v).trim().replace('_', "");
    let mut low = s.to_lowercase();
    if low == "true" || low == "false" {
        s = if low == "true" { "0b1".into() } else { "0b0".into() };
        low = s.clone();
    }
    let (digits, radix) = if low.starts_with("0x") {
        (s[2..].to_string(), 3)
    } else if low.starts_with("0b") {
        (s[2..].to_string(), 0)
    } else if low.starts_with("0o") {
        (s[2..].to_string(), 1)
    } else if low.starts_with("0d") {
        (s[2..].to_string(), 2)
    } else if v.is_i64() || v.is_u64() {
        (s.clone(), 2)
    } else {
        (s.clone(), radix_default)
    };
    let mut digits = digits.to_lowercase();
    let ok = ["01x", "01234567x", "0123456789", "0123456789abcdefx"][radix as usize];
    if digits.is_empty() || digits.chars().any(|c| !ok.contains(c)) {
        return Err(format!(
            "value '{}' is not valid in radix {} (write 0x.., 0b.., 0o.. or 0d.., or a TOML integer for decimal)",
            py_str(v),
            RADIX[radix as usize]
        ));
    }
    if digits.contains('x') && !["==", "!=", "serial"].contains(&op) {
        return Err(format!("value '{}': don't care bits only work with ==, != and serial compare", py_str(v)));
    }
    if op == "serial" {
        if radix != 0 {
            return Err("serial compare values are binary patterns (first character = earliest clock)".into());
        }
        return Ok((digits, 0));
    }
    let fill = match radix {
        0 => "1",
        1 => "7",
        3 => "f",
        _ => "9",
    };
    let hi = num_bigint::BigUint::parse_bytes(digits.replace('x', fill).as_bytes(), [2, 8, 10, 16][radix as usize]).unwrap_or_default();
    if hi.bits() as usize > width {
        return Err(format!("value '{}' does not fit in {width} bits", py_str(v)));
    }
    if radix == 0 && digits.len() < width {
        digits = format!("{}{digits}", "0".repeat(width - digits.len())); // the Inserter stores binary full width
    }
    Ok((digits, radix))
}

fn pow2_at_least(n: usize, choices: &[usize]) -> Option<usize> {
    choices.iter().copied().find(|&c| c >= n)
}

fn sig_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a.iter().map(py_str).collect(),
        _ => vec![],
    }
}

const CORE_KEYS: [&str; 15] = [
    "name", "clock", "depth", "memory", "timestamp", "include_trigger", "capture", "min_samples", "sample_enable",
    "final_counter", "radix", "trigger_out", "por", "signature", "trace",
];

pub fn build(design: &Design, spec: &Value) -> Core {
    let empty = Value::Object(Default::default());
    let cs = get(spec, "core").unwrap_or(&empty);
    let mut p: Vec<Problem> = vec![];
    if let Some(o) = cs.as_object() {
        let mut unknown: Vec<&String> = o.keys().filter(|k| !CORE_KEYS.contains(&k.as_str())).collect();
        unknown.sort();
        for k in unknown {
            problem(&mut p, "error", format!("[core]: unknown key '{k}'"));
        }
    }
    let int = |p: &mut Vec<Problem>, v: Option<&Value>, d: i64, what: &str| -> i64 {
        as_int(v, d).unwrap_or_else(|e| {
            problem(p, "error", format!("{what}: {e}"));
            d
        })
    };
    let name = if truthy(get(cs, "name")) { py_str(get(cs, "name").unwrap()) } else { format!("{}_LA0", design.top) };
    let clock = if truthy(get(cs, "clock")) { resolve(design, &py_str(get(cs, "clock").unwrap()), &mut p, "clock") } else { None };
    let depth = int(&mut p, get(cs, "depth"), 1024, "depth").max(0) as usize;
    let mem = get(cs, "memory").map(py_str).unwrap_or("EBR".into()).to_uppercase();
    if mem != "EBR" && mem != "DRAM" {
        problem(&mut p, "error", format!("memory must be EBR or DRAM, not {mem}"));
    }
    let timestamp = match get(cs, "timestamp") {
        Some(Value::Bool(b)) => if *b { (usize::BITS - depth.leading_zeros()) as usize } else { 0 },
        v => int(&mut p, v, 0, "timestamp").max(0) as usize,
    };
    let include_trigger = py_bool(get(cs, "include_trigger"));
    let cap = get(cs, "capture").map(py_str).unwrap_or("single".into()).to_lowercase();
    if cap != "single" && cap != "multiple" {
        problem(&mut p, "error", format!("capture must be single or multiple, not {cap}"));
    }
    let def_min = if depth < 2048 { 8 } else { 8.max(depth / 256) } as i64;
    let min_samples = int(&mut p, get(cs, "min_samples"), def_min, "min_samples").max(0) as usize;
    let mut sample_enable = None;
    if truthy(get(cs, "sample_enable")) {
        let se = py_str(get(cs, "sample_enable").unwrap());
        let low = se.starts_with('!');
        if let Some(r) = resolve(design, se.trim_start_matches('!'), &mut p, "sample_enable") {
            sample_enable = Some((r, low));
        }
    }
    let final_counter = int(&mut p, get(cs, "final_counter"), 0, "final_counter").max(0) as usize;
    let rad = get(cs, "radix").map(py_str).unwrap_or("bin".into()).to_lowercase();
    if radix_code(&rad).is_none() {
        problem(&mut p, "error", format!("radix must be one of {}", RADIX.join(", ")));
    }
    let radix = radix_code(&rad).unwrap_or(0);
    let mut trigger_out = None;
    if let Some(to) = get(cs, "trigger_out").filter(|v| truthy(Some(v))) {
        let t = get(to, "type").map(py_str).unwrap_or("NET".into()).to_uppercase();
        if !["IO", "NET", "BOTH"].contains(&t.as_str()) {
            problem(&mut p, "error", "trigger_out.type must be IO, NET or BOTH".into());
        }
        trigger_out = Some(TriggerOut {
            net: if truthy(get(to, "net")) { py_str(get(to, "net").unwrap()) } else { format!("reveal_debug_{}_LA0_net", design.title) },
            kind: t,
            active_low: py_bool(get(to, "active_low")),
            min_pulse: int(&mut p, get(to, "min_pulse"), 0, "trigger_out.min_pulse"),
        });
    }
    let mut por = None;
    if let Some(pv) = get(cs, "por").filter(|v| truthy(Some(v))) {
        if truthy(get(pv, "enable")) {
            let en = py_str(get(pv, "enable").unwrap());
            if let Some(r) = resolve(design, en.trim_start_matches('!'), &mut p, "por.enable") {
                let low = py_bool(get(pv, "active_low")) || en.starts_with('!');
                por = Some((r, low, int(&mut p, get(pv, "triggers"), 1, "por.triggers")));
            }
        } else {
            problem(&mut p, "error", "por needs an 'enable' signal".into());
        }
    }
    let mut trace = vec![];
    let items = get(cs, "trace").or(get(spec, "trace")).and_then(|v| v.as_array()).cloned().unwrap_or_default();
    for item in items {
        if item.is_object() {
            let bus = get(&item, "bus").map(py_str);
            let what = format!("trace bus '{}'", bus.clone().unwrap_or("None".into()));
            let refs: Vec<Ref> = sig_list(get(&item, "signals")).iter().filter_map(|s| resolve(design, s, &mut p, &what)).collect();
            match bus.filter(|b| !b.is_empty()) {
                None => problem(&mut p, "error", "a trace group needs a 'bus' name".into()),
                Some(b) if !refs.is_empty() => trace.push(TraceItem::Group(b, refs)),
                _ => {}
            }
        } else if let Some(r) = resolve(design, &py_str(&item), &mut p, "trace") {
            trace.push(TraceItem::Sig(r));
        }
    }

    let tus_spec = get(spec, "tu").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let mut tus = vec![];
    for (k, t) in tus_spec.iter().enumerate() {
        let name = if truthy(get(t, "name")) { py_str(get(t, "name").unwrap()) } else { format!("TU{}", k + 1) };
        let sigs = sig_list(get(t, "signals").or(get(t, "signal")));
        let refs: Vec<Ref> = sigs.iter().filter_map(|s| resolve(design, s, &mut p, &name)).collect();
        let raw_op = get(t, "op").map(py_str).unwrap_or("==".into());
        let mut op = op_alias(&raw_op.to_lowercase());
        if op_code(&op).is_none() {
            problem(&mut p, "error", format!("{name}: unknown operator '{raw_op}' (use {})", OPS.join(", ")));
            op = "==".into();
        }
        let width: usize = refs.iter().map(|r| r.width()).sum();
        if op == "serial" && (refs.len() != 1 || width != 1) {
            problem(&mut p, "error", format!("{name}: serial compare needs exactly one 1-bit signal"));
        }
        let tr = get(t, "radix").map(py_str).and_then(|r| radix_code(&r.to_lowercase())).unwrap_or(radix);
        let default: Option<String> = if op == "serial" {
            None
        } else if op == "rise" || op == "fall" {
            Some("1".repeat(width))
        } else {
            Some("0".repeat(width))
        };
        let given = get(t, "value").cloned();
        let val: Option<Value> = given.clone().or(default.clone().map(Value::String));
        // a TU on a whole enumeration: its literals (the Inserter's token set)
        let lits: Option<Vec<(String, String)>> = match refs.as_slice() {
            [r] if r.full() && op != "serial" => match &r.sig.tokens {
                Some(Tokens::Enum(e)) => Some(e.clone()),
                _ => None,
            },
            _ => None,
        };
        // a literal as the value: its code
        let val = match (&lits, val) {
            (Some(e), Some(Value::String(v))) => match e.iter().find(|(k, _)| k.eq_ignore_ascii_case(v.trim())) {
                Some((_, code)) => Some(Value::String(format!("0b{code}"))),
                None => Some(Value::String(v)),
            },
            (_, v) => v,
        };
        let (mut value, vradix) = match val {
            None => {
                problem(&mut p, "error", format!("{name}: serial compare needs a 'value' (bit pattern)"));
                (String::new(), 0)
            }
            Some(v) => {
                let is_default = default.as_ref().map(|d| Value::String(d.clone()) == v).unwrap_or(false);
                match parse_value(&v, width.max(1), if is_default { 0 } else { tr }, &op) {
                    Ok(x) => x,
                    Err(e) => {
                        problem(&mut p, "error", format!("{name}: {e}"));
                        (String::new(), 0)
                    }
                }
            }
        };
        let serial = if op == "serial" { value.len() } else { 0 };
        // token radix: the value is the literal's name, as the Inserter writes it
        if let Some(e) = &lits {
            let base = [2, 8, 10, 16][(vradix as usize).min(3)];
            if let Ok(n) = u64::from_str_radix(&value, base) {
                if let Some((k, _)) = e.iter().find(|(_, c)| u64::from_str_radix(c, 2).ok() == Some(n)) {
                    value = k.clone();
                }
            }
        }
        if refs.len() == 1 && refs[0].sig.kind == SigKind::Bool && op != "serial" && !value.is_empty() {
            // token radix: the value is the token name
            value = if value.trim_start_matches('0').is_empty() { "false".into() } else { "true".into() };
        }
        tus.push(Tu { id: k as u32 + 1, name, refs, op: op_code(&op).unwrap(), value, radix: vradix, serial });
    }
    let tes_spec: Vec<Value> = match get(spec, "te").and_then(|v| v.as_array()) {
        Some(a) => a.clone(),
        None if !tus_spec.is_empty() => vec![serde_json::json!({"expr": "TU1"})],
        None => vec![],
    };
    let tu_names: Vec<String> = tus.iter().map(|u: &Tu| u.name.clone()).collect();
    let mut tes = vec![];
    for (k, t) in tes_spec.iter().enumerate() {
        let name = if truthy(get(t, "name")) { py_str(get(t, "name").unwrap()) } else { format!("TE{}", k + 1) };
        let e = get(t, "expr").or(get(t, "expression")).map(py_str).unwrap_or_default();
        let (mut steps, mut cnt) = (1, 1);
        match expr::check(&e, &tu_names) {
            Ok((s, c, _)) => {
                steps = s;
                cnt = c;
            }
            Err(err) => problem(&mut p, "error", format!("{name}: expression '{e}': {err}")),
        }
        let mut ms = if truthy(get(t, "max_sequence")) {
            int(&mut p, get(t, "max_sequence"), 1, "max_sequence") as usize
        } else {
            pow2_at_least(steps, &[1, 2, 4, 8, 16]).unwrap_or(16)
        };
        let mc = if truthy(get(t, "max_count")) {
            int(&mut p, get(t, "max_count"), 1, "max_count") as usize
        } else {
            pow2_at_least(cnt, &(0..17).map(|i| 1usize << i).collect::<Vec<_>>()).unwrap_or(65536)
        };
        let mem = get(t, "memory").map(py_str).unwrap_or("EBR".into()).to_uppercase();
        if mem != "EBR" && mem != "SLICE" {
            problem(&mut p, "error", format!("{name}: memory must be EBR or slice"));
        }
        if mem == "SLICE" && ms < 2 {
            ms = 2; // the Inserter forces slice-based TEs to MaxSequence >= 2
        }
        let enabled = match get(t, "enabled") {
            None => true,
            v => py_bool(v),
        };
        tes.push(Te { id: k as u32 + 1, name, expr: e, max_sequence: ms, max_count: mc, ebr: mem == "EBR", enabled });
    }
    let mut core = Core {
        name,
        clock,
        depth,
        dram: mem == "DRAM",
        timestamp,
        include_trigger,
        multiple: cap == "multiple",
        min_samples,
        sample_enable,
        final_counter,
        radix,
        trigger_out,
        por,
        trace,
        tus,
        tes,
        signature: 0,
        problems: vec![],
    };
    let given_sig = int(&mut p, get(cs, "signature"), 0, "signature");
    core.signature = if given_sig != 0 { given_sig as u32 } else { signature(&core) };
    core.problems = p;
    core
}

// ------------------------------------------------------------------ Reveal_sig
enum Py {
    S(String),
    I(i64),
    B(bool),
    L(Vec<Py>),
    T(Vec<Py>),
}

fn repr(v: &Py) -> String {
    match v {
        Py::S(s) => {
            if s.contains('\'') && !s.contains('"') {
                format!("\"{s}\"")
            } else {
                format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
            }
        }
        Py::I(i) => i.to_string(),
        Py::B(b) => if *b { "True" } else { "False" }.into(),
        Py::L(l) => format!("[{}]", l.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Py::T(t) if t.len() == 1 => format!("({},)", repr(&t[0])),
        Py::T(t) => format!("({})", t.iter().map(repr).collect::<Vec<_>>().join(", ")),
    }
}

/// Reveal_sig: any 32-bit value; the Analyzer compares it with the core's register
/// 3:007/3:008. CRC-32 of the probe setup (same value as the Python revealins), so
/// identical setups give identical files.
pub fn signature(c: &Core) -> u32 {
    let trace: Vec<Py> = c
        .trace
        .iter()
        .map(|t| match t {
            TraceItem::Sig(r) => Py::S(r.to_string()),
            TraceItem::Group(n, refs) => Py::T(vec![Py::S(n.clone()), Py::L(refs.iter().map(|r| Py::S(r.to_string())).collect())]),
        })
        .collect();
    let tus: Vec<Py> = c
        .tus
        .iter()
        .map(|u| Py::T(vec![Py::S(u.name.clone()), Py::L(u.refs.iter().map(|r| Py::S(r.to_string())).collect()), Py::I(u.serial as i64)]))
        .collect();
    let tes: Vec<Py> = c
        .tes
        .iter()
        .map(|t| Py::T(vec![Py::I(t.max_sequence as i64), Py::I(t.max_count as i64), Py::B(t.ebr)]))
        .collect();
    let key = Py::L(vec![
        Py::S(c.name.clone()),
        Py::I(c.depth as i64),
        Py::B(c.dram),
        Py::I(c.timestamp as i64),
        Py::B(c.include_trigger),
        Py::B(c.multiple),
        Py::L(trace),
        Py::L(tus),
        Py::L(tes),
    ]);
    let v = crc32fast::hash(repr(&key).as_bytes()) & 0x7FFF_FFFF;
    if v == 0 { 1 } else { v }
}
