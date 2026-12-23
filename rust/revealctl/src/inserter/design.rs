//! Signal database from Diamond's synthesis output (LSE).
//!
//! Input is the implementation directory (e.g. `impl1/`) after "Synthesize Design":
//! * `<title>_<impl>.lsedata`: LSE design database, flattened RTL netlist, every net with
//!   its hierarchical name (`u_cnt/c[3]`), registers, top ports
//! * `<title>_<impl>_lattice.synproj`: synthesis options: device family, top, HDL sources
//! * `<top>_prim.v`: LSE Verilog netlist: instance -> module mapping (hierarchy)
//!
//! The netlist tells which signals exist. The HDL sources are only read for what synthesis
//! loses: range direction, integer/enum/boolean types, the language of every scope (the
//! Inserter lowercases VHDL names), and signals synthesis merged into another net.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use regex::Regex;

use super::hdl::{self, Decl, Kind, Unit};
use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq)]
pub enum SigKind {
    Bit,
    Vector,
    Int,
    Enum,
    Bool,
}

impl SigKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SigKind::Bit => "bit",
            SigKind::Vector => "vector",
            SigKind::Int => "int",
            SigKind::Enum => "enum",
            SigKind::Bool => "bool",
        }
    }
}

/// What the Inserter writes into the .rvs `<Token>` set.
#[derive(Debug, Clone, PartialEq)]
pub enum Tokens {
    Enum(Vec<(String, String)>),
    Int(i64, i64),
    Boolean,
}

impl Tokens {
    pub fn type_name(&self) -> &'static str {
        match self {
            Tokens::Enum(_) => "ENUM",
            Tokens::Int(..) => "INT",
            Tokens::Boolean => "BOOLEAN",
        }
    }
}

/// One probe-able design signal, named the way the Reveal Inserter names it.
#[derive(Debug, Clone)]
pub struct Signal {
    /// hierarchical name, '/'-separated (`u_cnt/c`), VHDL parts lowercased
    pub name: String,
    pub width: usize,
    /// declared range (None for a plain 1-bit signal): Inserter syntax name[left:right]
    pub left: Option<i64>,
    pub right: Option<i64>,
    pub kind: SigKind,
    /// true: exists after synthesis; false: declared in the RTL, merged/optimised by LSE
    pub in_netlist: bool,
    pub port: Option<String>,
    pub is_reg: bool,
    pub tokens: Option<Tokens>,
    pub unsupported: Option<String>,
    /// declared bits not present in the netlist
    pub missing_bits: Vec<i64>,
    pub lang: Option<String>,
}

impl Signal {
    fn new(name: &str, in_netlist: bool) -> Signal {
        Signal {
            name: name.into(),
            width: 1,
            left: None,
            right: None,
            kind: SigKind::Bit,
            in_netlist,
            port: None,
            is_reg: false,
            tokens: None,
            unsupported: None,
            missing_bits: vec![],
            lang: None,
        }
    }

    pub fn is_bus(&self) -> bool {
        self.left.is_some()
    }

    /// Bit indices in .rvl order (ascending index, whatever the declared direction).
    pub fn bits(&self) -> Vec<Option<i64>> {
        match (self.left, self.right) {
            (Some(l), Some(r)) => (l.min(r)..=l.max(r)).map(Some).collect(),
            _ => vec![None],
        }
    }

    pub fn bit_name(&self, i: Option<i64>) -> String {
        match i {
            None => self.name.clone(),
            Some(i) => format!("{}:{i}", self.name),
        }
    }

    /// (name[range], width, notes) as `revealins signals` shows it
    pub fn describe(&self) -> (String, usize, String) {
        let rng = match (self.left, self.right) {
            (Some(l), Some(r)) => format!("[{l}:{r}]"),
            _ => String::new(),
        };
        let mut extra: Vec<String> = vec![];
        match self.kind {
            SigKind::Int | SigKind::Enum => extra.push(self.kind.as_str().to_string()),
            SigKind::Bool => extra.push("bool".into()),
            _ => {}
        }
        if let Some(p) = &self.port {
            extra.push(p.clone());
        }
        if self.is_reg {
            extra.push("reg".into());
        }
        if !self.in_netlist {
            extra.push("rtl-only".into());
        }
        if !self.missing_bits.is_empty() {
            extra.push(format!("{} bits optimised away", self.missing_bits.len()));
        }
        if let Some(u) = &self.unsupported {
            extra.push(format!("UNSUPPORTED: {u}"));
        }
        (format!("{}{rng}", self.name), self.width, extra.join(", "))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Design {
    /// Diamond project title (DesignName)
    pub title: String,
    pub top: String,
    /// DeviceFamily, e.g. ECP5UM5G
    pub family: Option<String>,
    pub device: Option<String>,
    pub synthesis: String,
    /// [(path, "vhdl" | "verilog")]
    pub sources: Vec<(String, String)>,
    pub signals: BTreeMap<String, Signal>,
    /// instance path -> module name
    pub instances: BTreeMap<String, Option<String>>,
    /// the netlist already contains an inserted Reveal core
    pub has_core: bool,
    pub clocks: Vec<String>,
    pub lsedata: String,
    pub warnings: Vec<String>,
}

impl Design {
    /// Design/@DesignEntry as the Inserter writes it.
    pub fn entry(&self) -> &'static str {
        let langs: HashSet<&str> = self.sources.iter().map(|(_, l)| l.as_str()).collect();
        if langs.len() == 1 && langs.contains("vhdl") {
            "Schematic/VHDL"
        } else if langs.len() == 1 && langs.contains("verilog") {
            "Schematic/Verilog HDL"
        } else {
            "Schematic/Mixed HDL"
        }
    }

    /// Resolve a user-given name (exact, or case-insensitive when unique).
    pub fn lookup(&self, name: &str) -> Option<&Signal> {
        if let Some(s) = self.signals.get(name) {
            return Some(s);
        }
        let low = name.to_lowercase();
        let c: Vec<&Signal> = self.signals.values().filter(|s| s.name.to_lowercase() == low).collect();
        if c.len() == 1 { Some(c[0]) } else { None }
    }

    /// difflib.get_close_matches(name, signals, n, cutoff=0.5)
    pub fn similar(&self, name: &str, n: usize) -> Vec<String> {
        let mut scored: Vec<(f64, &String)> =
            self.signals.keys().map(|k| (ratio(name, k), k)).filter(|(r, _)| *r >= 0.5).collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap().then(b.1.cmp(a.1)));
        scored.into_iter().take(n).map(|(_, k)| k.clone()).collect()
    }

    /// signals sorted the way `revealins signals` lists them
    pub fn sorted(&self) -> Vec<&Signal> {
        let mut v: Vec<&Signal> = self.signals.values().collect();
        v.sort_by_key(|s| (s.name.matches('/').count(), s.name.to_lowercase()));
        v
    }
}

/// difflib.SequenceMatcher(None, a, b).ratio() (no autojunk below 200 characters)
fn ratio(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    fn matches(a: &[char], b: &[char]) -> usize {
        // longest matching block (earliest in a, then in b), recurse on both sides
        let (mut best, mut bi, mut bj) = (0usize, 0usize, 0usize);
        let mut prev = vec![0usize; b.len() + 1];
        for i in 0..a.len() {
            let mut cur = vec![0usize; b.len() + 1];
            for j in 0..b.len() {
                if a[i] == b[j] {
                    cur[j + 1] = prev[j] + 1;
                    let k = cur[j + 1];
                    if k > best {
                        best = k;
                        bi = i + 1 - k;
                        bj = j + 1 - k;
                    }
                }
            }
            prev = cur;
        }
        if best == 0 {
            return 0;
        }
        best + matches(&a[..bi], &b[..bj]) + matches(&a[bi + best..], &b[bj + best..])
    }
    2.0 * matches(&a, &b) as f64 / (a.len() + b.len()) as f64
}

// ---------------------------------------------------------------------- loading
fn find(dir: &Path, suffix: &str) -> Option<String> {
    let mut files: Vec<(std::time::SystemTime, String)> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(suffix))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path().to_string_lossy().to_string())))
        .collect();
    files.sort();
    files.pop().map(|(_, p)| p)
}

fn read_text(p: &str) -> String {
    std::fs::read(p).map(|b| String::from_utf8_lossy(&b).to_string()).unwrap_or_default()
}

/// Sources that are not the user's design: Diamond's own libraries and the core files
/// istflow generates (its rewritten copy of the top, tmpreveal/<top>.vhd, is kept).
fn core_file(path: &str) -> bool {
    if Regex::new(r"/(ispfpga|cae_library|module/reveal)/").unwrap().is_match(path) {
        return true;
    }
    let base = Path::new(path).file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    path.contains("/reveal_workspace/") && Regex::new(r"reveal_coretop|_la\d+_|_gen\.v$|trig_gen").unwrap().is_match(&base)
}

fn parse_synproj(path: &str, d: &mut Design) {
    let text = read_text(path);
    let toks: Vec<&str> = Regex::new(r#""[^"]*"|\S+"#).unwrap().find_iter(&text).map(|m| m.as_str()).collect();
    let mut lang: Option<&str> = None;
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i];
        if t.starts_with('-') {
            lang = None;
            let arg = toks.get(i + 1).map(|s| s.trim_matches('"')).unwrap_or("");
            match t {
                "-a" => d.family = Some(arg.into()),
                "-d" => d.device = Some(arg.into()),
                "-top" => d.top = arg.into(),
                "-ver" => lang = Some("verilog"),
                "-vhd" => lang = Some("vhdl"),
                "-lib" => {
                    i += 2;
                    continue;
                }
                _ => {}
            }
            i += if t == "-ver" || t == "-vhd" { 1 } else { 2 };
            continue;
        }
        if let Some(l) = lang {
            if t.starts_with('"') {
                let mut src = t.trim_matches('"').to_string();
                if !Path::new(&src).is_absolute() {
                    // relative: to the .synproj (portable copies)
                    if let Some(dir) = Path::new(path).parent() {
                        src = dir.join(&src).to_string_lossy().to_string();
                    }
                }
                let src = src.as_str();
                if core_file(src) {
                    d.has_core = d.has_core || src.contains("/reveal_workspace/");
                } else {
                    d.sources.push((src.into(), l.into()));
                }
            }
        }
        i += 1;
    }
}

/// LSE Verilog netlist -> {module: [(child module, instance name)]}, top module
fn parse_prim(path: &str) -> (HashMap<String, Vec<(String, String)>>, Option<String>) {
    let text = read_text(path);
    let mut mods: Vec<(String, String)> = vec![];
    for m in Regex::new(r"(?ms)^module\s+(\\\S+\s|\w+)\s*\((.*?)^endmodule").unwrap().captures_iter(&text) {
        mods.push((m[1].trim().trim_start_matches('\\').to_string(), m[2].to_string()));
    }
    let names: HashSet<String> = mods.iter().map(|(n, _)| n.clone()).collect();
    let inst = Regex::new(r"(?m)^\s*(\\\S+\s|\w+)\s+(\\\S+\s|\w+)\s*\(").unwrap();
    let mut tree = HashMap::new();
    for (name, body) in &mods {
        let mut kids = vec![];
        for im in inst.captures_iter(body) {
            let m = im[1].trim().trim_start_matches('\\').to_string();
            if names.contains(&m) {
                kids.push((m, im[2].trim().trim_start_matches('\\').to_string()));
            }
        }
        tree.insert(name.clone(), kids);
    }
    (tree, mods.first().map(|(n, _)| n.clone()))
}

/// `ins_cnt(12)` -> ("ins_cnt", ["12"]); Verific's `_uniq_N` suffix dropped
fn base_unit(module: &str) -> (String, Vec<String>) {
    let m = Regex::new(r"^([^()]+)(?:\((.*)\))?$").unwrap().captures(module);
    let Some(m) = m else { return (module.into(), vec![]) };
    let base = Regex::new(r"_uniq_\d+$").unwrap().replace(&m[1], "").to_string();
    let params = m.get(2).map(|p| p.as_str().split(',').map(|x| x.trim().to_string()).collect()).unwrap_or_default();
    (base, params)
}

struct LseData {
    top: Option<String>,
    pins: HashMap<String, String>,
    nets: HashSet<String>,
    regs: HashSet<String>,
    insts: HashSet<String>,
    clocks: Vec<String>,
}

fn parse_lsedata(path: &str) -> LseData {
    let text = read_text(path);
    let top = Regex::new(r#"<top name = "([^"]+)""#).unwrap().captures(&text).map(|m| m[1].to_string());
    let mut pins = HashMap::new();
    if let Some(um) = Regex::new(r"(?s)<unit name[^>]*>\s*(?:<!--.*?-->\s*)?<pins>(.*?)</pins>").unwrap().captures(&text) {
        for pm in Regex::new(r#"<pitem\s+name = "([^"]+)"\s+direction = "(\w+)""#).unwrap().captures_iter(&um[1]) {
            pins.insert(pm[1].to_string(), pm[2].to_string());
        }
    }
    let all = |re: &str| -> Vec<String> { Regex::new(re).unwrap().captures_iter(&text).map(|m| m[1].to_string()).collect() };
    LseData {
        top,
        pins,
        nets: all(r#"<nitem\s+name = "([^"]+)""#).into_iter().collect(),
        regs: all(r#"<reg\s+name = "([^"]+)""#).into_iter().collect(),
        insts: all(r#"<instance\s+name = "([^"]+)"\s*/>"#).into_iter().collect(),
        clocks: all(r#"<clockitem name = "([^"]+)""#),
    }
}

fn bits_needed(lo: i64, hi: i64) -> usize {
    let bl = |v: i64| (64 - (v.unsigned_abs()).leading_zeros()) as usize;
    if lo >= 0 {
        bl(hi).max(1)
    } else {
        bl(-lo - 1).max(bl(hi)) + 1
    }
}

fn norm_port(p: Option<&str>) -> Option<String> {
    p.map(|p| match p {
        "input" => "in".to_string(),
        "output" => "out".to_string(),
        o => o.to_string(),
    })
}

/// path: implementation directory, or a .lsedata file inside it.
pub fn load(path: &str) -> Result<Design> {
    let p = Path::new(path);
    let impl_dir = if p.is_dir() { p.to_path_buf() } else { p.parent().map(|x| x.to_path_buf()).unwrap_or_default() };
    let lsedata = if path.ends_with(".lsedata") { Some(path.to_string()) } else { find(&impl_dir, ".lsedata") };
    let Some(lsedata) = lsedata else {
        return Err(Error::Io(format!("no .lsedata in {}: run 'Synthesize Design' (LSE) first", impl_dir.display())));
    };
    let mut d = Design { synthesis: "lse".into(), lsedata: lsedata.clone(), ..Default::default() };
    let synproj = find(&impl_dir, "_lattice.synproj");
    let prim = find(&impl_dir, "_prim.v");
    let base = Path::new(&lsedata).file_name().unwrap().to_string_lossy().to_string();
    d.title = Regex::new(r"^(.*)_([^_]+)\.lsedata$")
        .unwrap()
        .captures(&base)
        .map(|m| m[1].to_string())
        .unwrap_or_else(|| base.trim_end_matches(".lsedata").to_string());
    match &synproj {
        Some(s) => parse_synproj(s, &mut d),
        None => d.warnings.push("no *_lattice.synproj: device family, sources and VHDL/Verilog types unknown".into()),
    }
    let lse = parse_lsedata(&lsedata);
    if d.top.is_empty() {
        d.top = lse.top.clone().unwrap_or_default();
    }

    // HDL declarations
    let mut units: HashMap<String, Unit> = HashMap::new();
    for (src, lang) in &d.sources {
        units.extend(hdl::parse_file(src, Some(lang)));
    }
    // hierarchy: instance path -> module
    if let Some(prim) = &prim {
        let (tree, ptop) = parse_prim(prim);
        fn walk(tree: &HashMap<String, Vec<(String, String)>>, m: &str, prefix: &str, out: &mut BTreeMap<String, Option<String>>, depth: usize) {
            if depth > 64 {
                return;
            }
            for (child, inst) in tree.get(m).map(|v| v.as_slice()).unwrap_or(&[]) {
                let p = format!("{prefix}{inst}");
                out.insert(p.clone(), Some(child.clone()));
                walk(tree, child, &format!("{p}/"), out, depth + 1);
            }
        }
        if let Some(t) = ptop {
            walk(&tree, &t, "", &mut d.instances, 0);
        }
    }
    for i in &lse.insts {
        d.instances.entry(i.clone()).or_insert(None);
    }

    let top = d.top.clone();
    let instances = d.instances.clone();
    let unit_of = |scope: &str| -> Option<&Unit> {
        if scope.is_empty() {
            return units.get(&top.to_lowercase()).or_else(|| units.get(&top));
        }
        let m = instances.get(scope)?.as_ref()?;
        let (b, _) = base_unit(m);
        units.get(&b).or_else(|| units.get(&b.to_lowercase()))
    };
    let generics_of = |scope: &str, u: Option<&Unit>| -> HashMap<String, i64> {
        let mut env = HashMap::new();
        let Some(u) = u else { return env };
        let params = if scope.is_empty() {
            vec![]
        } else {
            base_unit(instances.get(scope).and_then(|m| m.clone()).as_deref().unwrap_or("")).1
        };
        for (k, (g, default)) in u.generics.iter().enumerate() {
            let v = if params.len() == u.generics.len() { Some(params[k].clone()) } else { None };
            let mut val = v.as_deref().and_then(|v| hdl::eval_int(Some(v), &env));
            if val.is_none() {
                val = hdl::eval_int(default.as_deref(), &env);
            }
            if let Some(val) = val {
                env.insert(if u.lang == "vhdl" { g.to_lowercase() } else { g.clone() }, val);
            }
        }
        env
    };
    // Apply the Inserter's case rule to every part of a hierarchical name.
    let norm = |scope_path: &str| -> String {
        let mut out = vec![];
        let mut scope = String::new();
        for p in scope_path.split('/') {
            let vhdl = unit_of(&scope).map(|u| u.lang == "vhdl").unwrap_or(false);
            out.push(if vhdl { p.to_lowercase() } else { p.to_string() });
            scope = if scope.is_empty() { p.to_string() } else { format!("{scope}/{p}") };
        }
        out.join("/")
    };

    let core_path = Regex::new(r"(^|/)(\w*reveal_coretop_instance|\w+hub|reveal_ist_\w*)(/|$)").unwrap();
    let artefact = Regex::new(r"(^n\d+$|^gnd$|^pwr$|_N_\d+|_keep$|\]_keep|_adj_\d+$|^VCC_net$|^GND_net$)").unwrap();
    let busre = Regex::new(r"^(.*)\[(-?\d+)\]$").unwrap();
    let mut buses: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut singles: Vec<String> = vec![];
    let mut nets: Vec<&String> = lse.nets.iter().collect();
    nets.sort();
    for n in nets {
        if core_path.is_match(n) {
            d.has_core = true;
            continue;
        }
        let leaf = n.rsplit('/').next().unwrap_or(n);
        if artefact.is_match(leaf) {
            continue;
        }
        if let Some(m) = busre.captures(n) {
            buses.entry(m[1].to_string()).or_default().push(m[2].parse().unwrap());
        } else {
            singles.push(n.clone());
        }
    }
    let mut raw: Vec<(String, Option<Vec<i64>>)> = buses.iter().map(|(b, i)| (b.clone(), Some(i.clone()))).collect();
    for s in singles {
        if !buses.contains_key(&s) {
            raw.push((s, None));
        }
    }

    let idx2 = Regex::new(r"\[\d+\]").unwrap();
    let mut seen_decl: HashSet<(String, String)> = HashSet::new();
    let mut signals: BTreeMap<String, Signal> = BTreeMap::new();
    for (base, idx) in &raw {
        let (scope, leaf) = match base.rsplit_once('/') {
            Some((s, l)) => (s.to_string(), l.to_string()),
            None => (String::new(), base.clone()),
        };
        let u = unit_of(&scope);
        let name = norm(base);
        let mut sig = Signal::new(&name, true);
        sig.lang = u.map(|u| u.lang.clone());
        if idx2.is_match(&leaf) || leaf.contains('.') {
            sig.unsupported = Some(if idx2.is_match(&leaf) { "element of a 2-D array" } else { "declared inside a generate block" }.into());
        }
        let decl = if sig.unsupported.is_none() { u.and_then(|u| u.find(&leaf)) } else { None };
        if let Some(dc) = decl {
            seen_decl.insert((scope.clone(), dc.name.clone()));
        }
        if let Some(ix) = idx {
            sig.left = ix.iter().max().copied();
            sig.right = ix.iter().min().copied();
            sig.width = ix.len();
            sig.kind = SigKind::Vector;
        }
        if lse.regs.contains(base) || lse.regs.iter().any(|r| r == base || r.starts_with(&format!("{base}_"))) {
            sig.is_reg = true;
        }
        if scope.is_empty() {
            if let Some(p) = lse.pins.get(&leaf) {
                sig.port = Some(p.clone());
            }
        }
        sig.port = norm_port(sig.port.as_deref());
        if let Some(dc) = decl {
            let env = generics_of(&scope, u);
            apply_decl(&mut sig, dc, idx.as_deref(), &env);
        }
        if sig.unsupported.is_none() {
            signals.insert(name, sig);
        }
    }

    // RTL-declared signals that LSE merged away (e.g. nets only connecting ports)
    let mut scopes: Vec<String> = vec![String::new()];
    scopes.extend(d.instances.keys().cloned());
    for scope in &scopes {
        let Some(u) = unit_of(scope) else { continue };
        let env = generics_of(scope, Some(u));
        for dc in u.decls() {
            if seen_decl.contains(&(scope.clone(), dc.name.clone())) {
                continue;
            }
            let full = if scope.is_empty() { dc.name.clone() } else { format!("{scope}/{}", dc.name) };
            let name = norm(&full);
            if signals.contains_key(&name) || dc.kind == Kind::Array {
                continue;
            }
            let mut sig = Signal::new(&name, false);
            sig.lang = Some(u.lang.clone());
            sig.port = norm_port(dc.port.as_deref());
            if !apply_decl(&mut sig, dc, None, &env) {
                continue;
            }
            signals.insert(name, sig);
        }
    }
    d.signals = signals;
    let clocks: Vec<String> = lse
        .clocks
        .iter()
        .filter(|c| !core_path.is_match(c))
        .filter_map(|c| d.lookup(c).map(|s| s.name.clone()))
        .collect();
    d.clocks = clocks;
    Ok(d)
}

/// Complete a Signal from its declaration. Returns false if the width is unknown.
fn apply_decl(sig: &mut Signal, dc: &Decl, idx: Option<&[i64]>, env: &HashMap<String, i64>) -> bool {
    if sig.port.is_none() {
        sig.port = norm_port(dc.port.as_deref());
    }
    match dc.kind {
        Kind::Array => {
            sig.unsupported = Some("2-D array".into());
            false
        }
        Kind::Vector => {
            let l = hdl::eval_int(dc.left.as_deref(), env);
            let r = hdl::eval_int(dc.right.as_deref(), env);
            let (l, r) = match (l, r) {
                (Some(l), Some(r)) => (l, r),
                _ => {
                    let Some(ix) = idx else { return false };
                    let (mx, mn) = (*ix.iter().max().unwrap(), *ix.iter().min().unwrap());
                    if dc.ascending == Some(true) { (mn, mx) } else { (mx, mn) }
                }
            };
            sig.left = Some(l);
            sig.right = Some(r);
            sig.kind = SigKind::Vector;
            sig.width = ((l - r).unsigned_abs() + 1) as usize;
            if let Some(ix) = idx {
                let have: HashSet<i64> = ix.iter().copied().collect();
                sig.missing_bits = sig.bits().into_iter().flatten().filter(|b| !have.contains(b)).collect();
            }
            true
        }
        Kind::Bit => {
            if idx.is_none() {
                sig.left = None;
                sig.right = None;
                sig.width = 1;
                sig.kind = SigKind::Bit;
            }
            true
        }
        Kind::Bool => {
            sig.left = Some(0);
            sig.right = Some(0);
            sig.width = 1;
            sig.kind = SigKind::Bool;
            sig.tokens = Some(Tokens::Boolean);
            true
        }
        Kind::Int => {
            let (lo, hi) = match (hdl::eval_int(dc.lo.as_deref(), env), hdl::eval_int(dc.hi.as_deref(), env)) {
                (Some(a), Some(b)) => (a, b),
                _ => (-(1i64 << 31), (1i64 << 31) - 1),
            };
            let w = bits_needed(lo, hi);
            sig.left = Some(w as i64 - 1);
            sig.right = Some(0);
            sig.width = w;
            sig.kind = SigKind::Int;
            sig.tokens = Some(Tokens::Int(lo, hi));
            true
        }
        Kind::Enum => {
            let n = dc.literals.len();
            let w = if n > 1 { (usize::BITS - (n - 1).leading_zeros()) as usize } else { 1 };
            sig.left = Some(w as i64 - 1);
            sig.right = Some(0);
            sig.width = w;
            sig.kind = SigKind::Enum;
            sig.tokens = Some(Tokens::Enum(
                dc.literals.iter().enumerate().map(|(k, l)| (l.clone(), format!("{k:0w$b}"))).collect(),
            ));
            true
        }
        Kind::Other => idx.is_some(),
    }
}
