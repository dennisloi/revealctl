//! Write (and read back) Reveal Inserter project files.
//!
//! * `.rvl`: the Inserter project: core settings, trace list, trigger units/expressions as
//!   hardware resources. istflow builds the core from it.
//! * `.rvs`: the companion settings file: TU operators/values, TE expressions, radix.
//!   istflow takes the TU list from here (TUs missing in the .rvs are silently dropped).
//!
//! Layout, attribute order and defaults are those of Diamond 3.14's Inserter.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use regex::Regex;
use serde_json::{json, Map, Value};

use super::design::{Design, Signal, Tokens};
use super::spec::{Core, Ref, TraceItem, Tu, OPS, RADIX};
use crate::analyzer::config::{child, children, int_attr, parse_xml, read_xml};
use crate::error::{Error, Result};

pub const IP_VERSION: &str = "1_6_042617";

fn a(v: &str) -> String {
    v.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn token_name(s: &Signal) -> Option<String> {
    s.tokens.as_ref().map(|t| format!("RVL_{}_{}", t.type_name(), s.name.replace('/', "_")))
}

/// The Inserter's default trigger-out net name (also written when trigger out is off).
pub fn default_trigout(design: &Design, core_id: u32) -> String {
    format!("reveal_debug_{}_LA{core_id}_net", design.title)
}

pub fn tu_radix(tu: &Tu) -> String {
    if tu.refs.len() == 1 && tu.refs[0].full() && tu.refs[0].sig.tokens.is_some() && tu.serial == 0 {
        return token_name(&tu.refs[0].sig).unwrap();
    }
    tu.radix.to_string()
}

fn today() -> String {
    let days = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() / 86400).unwrap_or(0) as i64;
    // civil from days (Howard Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{m:02}-{d:02}", if m <= 2 { y + 1 } else { y })
}

fn abspath(p: &str) -> String {
    let path = Path::new(p);
    if path.is_absolute() {
        return p.to_string();
    }
    std::env::current_dir().map(|c| c.join(path).to_string_lossy().to_string()).unwrap_or(p.to_string())
}

/// trace list; settings=true for the .rvs flavour (Radix attributes, no Type)
fn trace_xml(core: &Core, settings: bool) -> Vec<String> {
    let mut lines = vec![];
    let sig = |lines: &mut Vec<String>, name: &str, ind: usize| {
        lines.push(if settings {
            format!("{:ind$}<Sig Name=\"{}\"/>", "", a(name))
        } else {
            format!("{:ind$}<Sig Type=\"SIG\" Name=\"{}\"/>", "", a(name))
        });
    };
    let bus_open = |lines: &mut Vec<String>, name: &str, radix: &str, ind: usize| {
        lines.push(if settings {
            format!("{:ind$}<Bus Name=\"{}\" Radix=\"{}\">", "", a(name), a(radix))
        } else {
            format!("{:ind$}<Bus Name=\"{}\">", "", a(name))
        });
    };
    let reff = |lines: &mut Vec<String>, r: &Ref, ind: usize, bus_name: Option<&str>| {
        if r.is_bus() {
            let radix = if r.full() { token_name(&r.sig) } else { None }.unwrap_or("0".into());
            bus_open(lines, bus_name.unwrap_or(r.name()), &radix, ind);
            for b in r.bits() {
                sig(lines, &r.sig.bit_name(b), ind + 4);
            }
            lines.push(format!("{:ind$}</Bus>", ""));
        } else {
            sig(lines, r.name(), ind);
        }
    };
    for t in &core.trace {
        match t {
            TraceItem::Group(n, refs) if refs.len() == 1 && refs[0].is_bus() => reff(&mut lines, &refs[0], 16, Some(n)),
            TraceItem::Group(n, refs) => {
                bus_open(&mut lines, n, "0", 16);
                for r in refs {
                    reff(&mut lines, r, 20, None);
                }
                lines.push(format!("{:16}</Bus>", ""));
            }
            TraceItem::Sig(r) => reff(&mut lines, r, 16, None),
        }
    }
    lines
}

pub fn rvl_text(design: &Design, core: &Core, path: &str, date: Option<&str>) -> String {
    let date = date.map(String::from).unwrap_or_else(today);
    let se = &core.sample_enable;
    let to = &core.trigger_out;
    let por = &core.por;
    let mut out = vec![
        format!("<Project ModBy=\"Inserter\" SigType=\"0\" Name=\"{}\" Date=\"{date}\">", a(&abspath(path))),
        format!("    <IP Version=\"{IP_VERSION}\"/>"),
        format!(
            "    <Design DesignEntry=\"{}\" Synthesis=\"{}\" DeviceFamily=\"{}\" DesignName=\"{}\"/>",
            a(design.entry()),
            a(&design.synthesis),
            a(design.family.as_deref().unwrap_or("")),
            a(&design.title)
        ),
        format!("    <Core InsertDataset=\"0\" Insert=\"1\" Reveal_sig=\"{}\" Name=\"{}\" ID=\"0\">", core.signature, a(&core.name)),
        "        <Setting>".into(),
        format!(
            "            <Clock SampleClk=\"{}\" SampleEnable=\"{}\" EnableClk=\"{}\" EnableClk_Pri=\"{}\"/>",
            a(core.clock.as_ref().map(|c| c.name()).unwrap_or("")),
            se.is_some() as u8,
            a(se.as_ref().map(|s| s.0.name()).unwrap_or("")),
            se.as_ref().map(|s| s.1 as u8).unwrap_or(0)
        ),
        format!(
            "            <TraceBuffer Implementation=\"{}\" BitTimeStamp=\"{}\" hasTimeStamp=\"{}\" IncTrigSig=\"{}\" BufferDepth=\"{}\"/>",
            core.dram as u8,
            core.timestamp,
            (core.timestamp > 0) as u8,
            core.include_trigger as u8,
            core.depth
        ),
        format!("            <Capture Mode=\"{}\" MinSamplesPerTrig=\"{}\"/>", core.multiple as u8, core.min_samples),
    ];
    if let Some((r, low, n)) = por {
        out.push(format!(
            "            <POR TriggerEnable=\"1\" EnableSignal=\"{}\" EnablePolarity=\"{}\" NumberOfTrigger=\"{n}\"/>",
            a(r.name()),
            *low as u8
        ));
    }
    let tkind = |k: &str| match k {
        "IO" => 0,
        "BOTH" => 2,
        _ => 1,
    };
    out.push(format!(
        "            <Event CntEnable=\"{}\" MaxEventCnt=\"{}\"/>",
        (core.final_counter > 0) as u8,
        if core.final_counter > 0 { core.final_counter } else { 8 }
    ));
    out.push(format!(
        "            <TrigOut Polarity=\"{}\" MinPulseWidth=\"{}\" TrigOutNetType=\"{}\" EnableTrigOut=\"{}\" TrigOutNet=\"{}\"/>",
        to.as_ref().map(|t| t.active_low as u8).unwrap_or(0),
        to.as_ref().map(|t| t.min_pulse).unwrap_or(0),
        to.as_ref().map(|t| tkind(&t.kind)).unwrap_or(1),
        to.is_some() as u8,
        a(&to.as_ref().map(|t| t.net.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| default_trigout(design, 0)))
    ));
    out.extend([
        "            <DistRAM Disable=\"0\"/>".into(),
        "        </Setting>".into(),
        "        <Dataset Name=\"Base\">".into(),
        "            <Trace>".into(),
    ]);
    out.extend(trace_xml(core, false));
    out.extend(["            </Trace>".into(), "            <Trigger>".into()]);
    for tu in &core.tus {
        let sig: String = tu.refs.iter().map(|r| r.tu_sig()).collect();
        let typ = (tu.serial > 0) as u8;
        if por.is_some() {
            // POR cores arm at power-up: the default trigger must be in the .rvl
            out.push(format!(
                "                <TU Operator=\"{}\" Serialbits=\"{}\" Type=\"{typ}\" Name=\"{}\" ID=\"{}\" Sig=\"{}\" Value=\"{}\" Radix=\"{}\"/>",
                tu.op, tu.serial, a(&tu.name), tu.id, a(&sig), a(&tu.value), a(&tu_radix(tu))
            ));
        } else {
            out.push(format!("                <TU Serialbits=\"{}\" Type=\"{typ}\" ID=\"{}\" Sig=\"{}\"/>", tu.serial, tu.id, a(&sig)));
        }
    }
    for te in &core.tes {
        if por.is_some() {
            out.push(format!(
                "                <TE MaxSequence=\"{}\" MaxEvnCnt=\"{}\" Expression=\"{}\" Name=\"{}\" ID=\"{}\" Resource=\"{}\"/>",
                te.max_sequence, te.max_count, a(&te.expr), a(&te.name), te.id, te.ebr as u8
            ));
        } else {
            out.push(format!(
                "                <TE MaxSequence=\"{}\" MaxEvnCnt=\"{}\" ID=\"{}\" Resource=\"{}\"/>",
                te.max_sequence, te.max_count, te.id, te.ebr as u8
            ));
        }
    }
    out.extend(["            </Trigger>", "        </Dataset>", "    </Core>", "</Project>", ""].map(String::from));
    out.join("\n")
}

pub fn rvs_text(core: &Core, path: &str, date: Option<&str>) -> String {
    let date = date.map(String::from).unwrap_or_else(today);
    let mut out = vec![
        format!("<Project ModBy=\"Inserter\" Name=\"{}\" Date=\"{date}\">", a(&abspath(path))),
        format!("    <Core Name=\"{}\">", a(&core.name)),
        "        <Setting>".into(),
        "            <Capture SamplesPerTrig=\"0\" NumTrigsCap=\"\"/>".into(),
        "            <Event EventCnt=\"\" CntEnableRun=\"\"/>".into(),
        format!("            <TrigSetting PreTrgSamples=\"\" AND_ALL=\"\" PostTrgSamples=\"\" TURadix=\"{}\"/>", core.radix),
        "        </Setting>".into(),
        "        <Dataset Name=\"Base\">".into(),
        "            <Trace>".into(),
    ];
    out.extend(trace_xml(core, true));
    out.extend(["            </Trace>".into(), "            <Trigger>".into()]);
    for tu in &core.tus {
        out.push(format!(
            "                <TU Operator=\"{}\" Name=\"{}\" ID=\"{}\" Value=\"{}\" Radix=\"{}\"/>",
            tu.op, a(&tu.name), tu.id, a(&tu.value), a(&tu_radix(tu))
        ));
    }
    for te in &core.tes {
        out.push(format!(
            "                <TE Enable=\"{}\" Expression=\"{}\" Name=\"{}\" ID=\"{}\"/>",
            te.enabled as u8, a(&te.expr), a(&te.name), te.id
        ));
    }
    out.extend(["            </Trigger>", "        </Dataset>", "    </Core>"].map(String::from));
    let mut sigs: Vec<&Signal> = vec![];
    for t in &core.trace {
        sigs.extend(t.refs().into_iter().map(|r| &r.sig));
    }
    for tu in &core.tus {
        sigs.extend(tu.refs.iter().map(|r| &r.sig));
    }
    let mut done = HashSet::new();
    for s in sigs {
        let Some(name) = token_name(s) else { continue };
        if !done.insert(name.clone()) {
            continue;
        }
        let tk = s.tokens.as_ref().unwrap();
        out.push(format!("    <Token width=\"{}\" type=\"{}\" name=\"{}\">", s.width, tk.type_name(), a(&name)));
        match tk {
            Tokens::Boolean => out.extend([
                "        <entry key=\"false\" value=\"0\"/>".to_string(),
                "        <entry key=\"true\" value=\"1\"/>".to_string(),
            ]),
            Tokens::Int(lo, hi) => out.extend([
                format!("        <entry key=\"min\" value=\"{lo}\"/>"),
                format!("        <entry key=\"max\" value=\"{hi}\"/>"),
            ]),
            Tokens::Enum(e) => out.extend(e.iter().map(|(k, v)| format!("        <entry key=\"{}\" value=\"{v}\"/>", a(k)))),
        }
        out.push("    </Token>".into());
    }
    out.extend(["</Project>".to_string(), String::new()]);
    out.join("\n")
}

/// write <rvl> and the .rvs next to it -> (rvl path, rvs path)
pub fn write(design: &Design, core: &Core, rvl_path: &str, date: Option<&str>) -> Result<(String, String)> {
    let rvs_path = Path::new(rvl_path).with_extension("rvs").to_string_lossy().to_string();
    std::fs::write(rvl_path, rvl_text(design, core, rvl_path, date)).map_err(|e| Error::Io(format!("{rvl_path}: {e}")))?;
    std::fs::write(&rvs_path, rvs_text(core, rvl_path, date)).map_err(|e| Error::Io(format!("{rvs_path}: {e}")))?;
    Ok((rvl_path.to_string(), rvs_path))
}

// ------------------------------------------------------------------ import
fn trace_items(el: roxmltree::Node) -> Vec<Value> {
    let bit = Regex::new(r"^(.*):(\d+)$").unwrap();
    let mut items = vec![];
    for c in el.children().filter(|n| n.is_element()) {
        if c.has_tag_name("Sig") {
            items.push(json!(c.attribute("Name").unwrap_or("")));
        } else if c.has_tag_name("Bus") {
            let name = c.attribute("Name").unwrap_or("");
            let sigs: Vec<&str> = children(c, "Sig").map(|s| s.attribute("Name").unwrap_or("")).collect();
            let has_subs = children(c, "Bus").next().is_some();
            let bases: HashSet<String> = sigs.iter().map(|s| bit.replace(s, "$1").to_string()).collect();
            if !has_subs && bases.len() == 1 {
                let base = bases.into_iter().next().unwrap();
                let idx: Vec<i64> = sigs.iter().filter_map(|s| bit.captures(s).map(|m| m[2].parse().unwrap())).collect();
                let rng = if idx.is_empty() {
                    base.clone()
                } else {
                    format!("{base}[{}:{}]", idx.iter().max().unwrap(), idx.iter().min().unwrap())
                };
                items.push(if base == name { json!(rng) } else { json!({"bus": name, "signals": [rng]}) });
            } else {
                let inner: Vec<Value> = trace_items(c)
                    .into_iter()
                    .map(|x| if x.is_string() { x } else { x["signals"][0].clone() })
                    .collect();
                items.push(json!({"bus": name, "signals": inner}));
            }
        }
    }
    items
}

/// Existing .rvl (+ .rvs) -> spec value (single core). Bus slices come back as [msb:lsb].
pub fn read(rvl_path: &str, rvs_path: Option<&str>) -> Result<Value> {
    let rvs_path = rvs_path.map(String::from).unwrap_or_else(|| Path::new(rvl_path).with_extension("rvs").to_string_lossy().to_string());
    let text = read_xml(rvl_path)?;
    let doc = parse_xml(rvl_path, &text)?;
    let cores: Vec<_> = children(doc.root_element(), "Core").collect();
    if cores.len() != 1 {
        return Err(Error::Value(format!("{rvl_path}: {} cores; only single-core projects are supported", cores.len())));
    }
    let c = cores[0];
    let st = child(c, "Setting").ok_or_else(|| Error::Value("no <Setting>".into()))?;
    let g = |n: &str| child(st, n);
    let (clk, tb, cap, ev, to, por) = (g("Clock"), g("TraceBuffer"), g("Capture"), g("Event"), g("TrigOut"), g("POR"));
    let at = |n: Option<roxmltree::Node>, k: &str| n.and_then(|n| n.attribute(k)).unwrap_or("").to_string();
    let mut core = Map::new();
    core.insert("name".into(), json!(c.attribute("Name").unwrap_or("")));
    core.insert("clock".into(), json!(at(clk, "SampleClk")));
    core.insert("depth".into(), json!(int_attr(tb, "BufferDepth", 1024)));
    core.insert("memory".into(), json!(if at(tb, "Implementation") == "1" { "DRAM" } else { "EBR" }));
    core.insert("signature".into(), json!(int_attr(Some(c), "Reveal_sig", 0)));
    if at(tb, "hasTimeStamp") == "1" {
        core.insert("timestamp".into(), json!(int_attr(tb, "BitTimeStamp", 0)));
    }
    if at(tb, "IncTrigSig") == "1" {
        core.insert("include_trigger".into(), json!(true));
    }
    if at(cap, "Mode") == "1" {
        core.insert("capture".into(), json!("multiple"));
        core.insert("min_samples".into(), json!(int_attr(cap, "MinSamplesPerTrig", 8)));
    }
    if at(clk, "SampleEnable") == "1" {
        core.insert("sample_enable".into(), json!(format!("{}{}", if at(clk, "EnableClk_Pri") == "1" { "!" } else { "" }, at(clk, "EnableClk"))));
    }
    if at(ev, "CntEnable") == "1" {
        core.insert("final_counter".into(), json!(int_attr(ev, "MaxEventCnt", 0)));
    }
    if at(to, "EnableTrigOut") == "1" {
        let t = match at(to, "TrigOutNetType").as_str() {
            "0" => "IO",
            "2" => "BOTH",
            _ => "NET",
        };
        core.insert(
            "trigger_out".into(),
            json!({"net": at(to, "TrigOutNet"), "type": t, "active_low": at(to, "Polarity") == "1",
                   "min_pulse": int_attr(to, "MinPulseWidth", 0)}),
        );
    }
    let is_por = at(por, "TriggerEnable") == "1";
    if is_por {
        core.insert(
            "por".into(),
            json!({"enable": at(por, "EnableSignal"), "active_low": at(por, "EnablePolarity") == "1",
                   "triggers": int_attr(por, "NumberOfTrigger", 1)}),
        );
    }
    let trace = crate::analyzer::config::xpath(c, "Dataset/Trace").map(trace_items).unwrap_or_default();
    core.insert("trace".into(), Value::Array(trace));

    let rtext = if Path::new(&rvs_path).exists() { read_xml(&rvs_path).ok() } else { None };
    let rdoc = rtext.as_deref().and_then(|t| roxmltree::Document::parse(t).ok());
    let mut settings: HashMap<(String, String), roxmltree::Node> = HashMap::new();
    if let Some(rd) = &rdoc {
        if let Some(sr) = children(rd.root_element(), "Core").next() {
            if let Some(ts) = crate::analyzer::config::xpath(sr, "Setting/TrigSetting") {
                if let Ok(r) = ts.attribute("TURadix").unwrap_or("0").parse::<usize>() {
                    if r < 4 {
                        core.insert("radix".into(), json!(RADIX[r]));
                    }
                }
            }
            for t in sr.descendants().filter(|n| n.has_tag_name("TU") || n.has_tag_name("TE")) {
                settings.insert((t.tag_name().name().to_string(), t.attribute("ID").unwrap_or("").to_string()), t);
            }
        }
    }
    let trig = crate::analyzer::config::xpath(c, "Dataset/Trigger").ok_or_else(|| Error::Value("no <Trigger>".into()))?;
    let mut tus = vec![];
    for t in children(trig, "TU") {
        let id = t.attribute("ID").unwrap_or("").to_string();
        let mut s = settings.get(&("TU".into(), id.clone())).copied().unwrap_or(t);
        if is_por && t.attribute("Value").is_some() {
            s = t; // POR: the default trigger built into the core is the .rvl one
        }
        let sigs: Vec<Value> = t
            .attribute("Sig")
            .unwrap_or("")
            .split(',')
            .filter(|p| !p.is_empty())
            .map(|p| json!(p.strip_prefix("(BUS)").unwrap_or(p)))
            .collect();
        let op = int_attr(Some(s), "Operator", if t.attribute("Type") == Some("1") { 8 } else { 0 });
        let mut d = Map::new();
        d.insert("name".into(), json!(s.attribute("Name").filter(|x| !x.is_empty()).map(String::from).unwrap_or(format!("TU{id}"))));
        d.insert("signals".into(), Value::Array(sigs));
        d.insert("op".into(), json!(OPS.get(op as usize).copied().unwrap_or("==")));
        if let Some(val) = s.attribute("Value").filter(|v| !v.is_empty()) {
            let pre = match s.attribute("Radix").unwrap_or("0") {
                "1" => "0o",
                "2" => "",
                "3" => "0x",
                _ => "0b",
            };
            d.insert("value".into(), json!(format!("{pre}{val}")));
        }
        tus.push(Value::Object(d));
    }
    let mut tes = vec![];
    for t in children(trig, "TE") {
        let id = t.attribute("ID").unwrap_or("").to_string();
        let s = settings.get(&("TE".into(), id.clone())).copied().unwrap_or(t);
        tes.push(json!({
            "name": s.attribute("Name").filter(|x| !x.is_empty()).map(String::from).unwrap_or(format!("TE{id}")),
            "expr": s.attribute("Expression").unwrap_or(""),
            "max_sequence": int_attr(Some(t), "MaxSequence", 1),
            "max_count": int_attr(Some(t), "MaxEvnCnt", 1),
            "memory": if t.attribute("Resource").unwrap_or("1") == "1" { "EBR" } else { "slice" },
            "enabled": s.attribute("Enable").unwrap_or("1") == "1",
        }));
    }
    Ok(json!({"core": Value::Object(core), "tu": tus, "te": tes}))
}

fn tval(v: &Value) -> String {
    match v {
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")),
        Value::Array(x) => format!("[{}]", x.iter().map(tval).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!("{{ {} }}", o.iter().map(|(k, x)| format!("{k} = {}", tval(x))).collect::<Vec<_>>().join(", ")),
        Value::Null => "\"\"".into(),
    }
}

/// spec value -> TOML text
pub fn to_toml(spec: &Value, netlist: Option<&str>) -> String {
    let mut out = vec![];
    if let Some(n) = netlist {
        out.push(format!("netlist = {}", tval(&json!(n))));
        out.push(String::new());
    }
    out.push("[core]".into());
    if let Some(o) = spec["core"].as_object() {
        for (k, v) in o {
            if k != "trace" {
                out.push(format!("{k} = {}", tval(v)));
            }
        }
        out.push("trace = [".into());
        for t in o.get("trace").and_then(|t| t.as_array()).cloned().unwrap_or_default() {
            out.push(format!("    {},", tval(&t)));
        }
        out.push("]".into());
        out.push(String::new());
    }
    for sect in ["tu", "te"] {
        for t in spec[sect].as_array().cloned().unwrap_or_default() {
            out.push(format!("[[{sect}]]"));
            if let Some(o) = t.as_object() {
                for (k, v) in o {
                    out.push(format!("{k} = {}", tval(v)));
                }
            }
            out.push(String::new());
        }
    }
    out.join("\n")
}
