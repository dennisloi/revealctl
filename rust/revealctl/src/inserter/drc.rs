//! Design rule check: the Reveal Inserter's rules (Diamond 3.14
//! ispfpga/msgdata/inserter.xml, limits confirmed with `rvl_project run -drc`).

use std::collections::HashSet;

use regex::Regex;

use super::design::Design;
use super::expr;
use super::spec::Core;
use super::Problem;

/// trace RAM: the Inserter takes the one EBR shape whose depth covers the buffer
/// (measured with rvl_project run -drc over widths 1..100 x depths 16..65536)
pub const EBR_SHAPES: [(usize, usize); 6] = [(512, 36), (1024, 18), (2048, 9), (4096, 4), (8192, 2), (16384, 1)];

/// EBR blocks per device (sysMEM, 18 kbit each)
pub fn ebr_count(device: &str) -> Option<usize> {
    Some(match device {
        "LFE5U-12F" => 32,
        "LFE5U-25F" | "LFE5UM-25F" | "LFE5UM5G-25F" => 56,
        "LFE5U-45F" | "LFE5UM-45F" | "LFE5UM5G-45F" => 108,
        "LFE5U-85F" | "LFE5UM-85F" | "LFE5UM5G-85F" => 208,
        _ => return None,
    })
}

fn is_name(s: &str) -> bool {
    Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap().is_match(s)
}

pub fn trace_width(core: &Core) -> usize {
    core.trace.iter().map(|t| t.width()).sum()
}

/// distinct trigger bits (a signal used by two TUs is counted once)
pub fn trigger_signals(core: &Core) -> usize {
    let mut bits = HashSet::new();
    for tu in &core.tus {
        for r in &tu.refs {
            for b in r.bits() {
                bits.insert((r.name().to_string(), b));
            }
        }
    }
    bits.len()
}

pub fn sample_width(core: &Core) -> usize {
    trace_width(core) + if core.include_trigger { trigger_signals(core) } else { 0 } + core.timestamp
}

/// EBR blocks: trace buffer + 1 per TE table kept in EBR (the Inserter's
/// "The number of EBRs needed is N").
pub fn ebr_estimate(core: &Core) -> usize {
    let mut n = 0;
    if !core.dram {
        let (w, d) = (sample_width(core), core.depth);
        let (sd, sw) = EBR_SHAPES.iter().copied().find(|x| x.0 >= d).unwrap_or(EBR_SHAPES[5]);
        n = w.div_ceil(sw) * d.div_ceil(sd);
    }
    n + core.tes.iter().filter(|t| t.ebr).count()
}

pub fn check(design: &Design, core: &Core) -> Vec<Problem> {
    let mut out = core.problems.clone();
    let mut err = |m: String| out.push(Problem::new("error", m));

    // core
    if !is_name(&core.name) {
        err(format!("core name '{}' contains invalid characters ([A-Za-z_][A-Za-z0-9_]*)", core.name));
    }
    if !design.top.is_empty() && core.name.to_lowercase() == design.top.to_lowercase() {
        err(format!("core name '{}' is the same as the design module name", core.name));
    }
    match &core.clock {
        None => err("sample clock signal is not specified".into()),
        Some(c) if c.width() != 1 => err(format!("sample clock '{c}' is not a one-bit signal")),
        _ => {}
    }
    if let Some((r, _)) = &core.sample_enable {
        if r.width() != 1 {
            err(format!("sample enable '{r}' is not a one-bit signal"));
        }
    }
    if let Some((r, _, _)) = &core.por {
        if r.width() != 1 {
            err(format!("POR trigger enable '{r}' is not a one-bit signal"));
        }
    }
    // buffer
    let depth_ok = core.depth.is_power_of_two() && (16..=65536).contains(&core.depth);
    if !depth_ok {
        err(format!("buffer depth {} must be one of 16, 32, ... 65536", core.depth));
    }
    if core.timestamp > 0 {
        let lo = if depth_ok { core.depth.trailing_zeros() as usize + 1 } else { 5 };
        if !(lo <= core.timestamp && core.timestamp <= 63) {
            err(format!("timestamp bits must be {lo} .. 63 for depth {}", core.depth));
        }
    }
    if core.multiple {
        let allowed: Vec<usize> =
            (3..17).map(|i| 1usize << i).filter(|m| 8.max(core.depth / 256) <= *m && *m <= core.depth / 2).collect();
        if !allowed.contains(&core.min_samples) {
            let a: Vec<String> = allowed.iter().map(|x| x.to_string()).collect();
            err(format!("min_samples must be one of {} for depth {}", a.join(", "), core.depth));
        }
    }
    // trace
    let tw = trace_width(core);
    if !(1..=512).contains(&tw) {
        err(format!("the number of trace signals should be between 1 and 512 (got {tw})"));
    }
    let mut names: HashSet<(String, Option<i64>)> = HashSet::new();
    for t in &core.trace {
        for r in t.refs() {
            if core.clock.as_ref().map(|c| c.name() == r.name()).unwrap_or(false) {
                err("cannot use the sample clock signal as trace signal".into());
            }
            for b in r.bits() {
                if !names.insert((r.name().to_string(), b)) {
                    err(format!("trace: {} is listed twice", r.sig.bit_name(b)));
                }
            }
        }
        if let super::spec::TraceItem::Group(n, refs) = t {
            if !is_name(n) {
                err(format!("trace bus name '{n}' contains invalid characters"));
            }
            if design.lookup(n).is_some() && !(refs.len() == 1 && refs[0].name() == n) {
                err(format!("cannot name a trace bus '{n}' like a design signal"));
            }
        }
    }
    // trigger units
    if !(1..=16).contains(&core.tus.len()) {
        err(format!("the number of TUs should be between 1 and 16 (got {})", core.tus.len()));
    }
    let ts = trigger_signals(core);
    if !core.tus.is_empty() && !(1..=4096).contains(&ts) {
        err(format!("the number of trigger signals should be between 1 and 4096 (got {ts})"));
    }
    let mut seen: HashSet<String> = HashSet::new();
    for tu in &core.tus {
        if !is_name(&tu.name) {
            err(format!("TU name '{}' contains invalid characters", tu.name));
        }
        if !seen.insert(tu.name.to_uppercase()) {
            err(format!("TU name '{}' is used twice", tu.name));
        }
        if !(1..=256).contains(&tu.width()) {
            err(format!("TU '{}': the number of signals should be between 1 and 256 (got {})", tu.name, tu.width()));
        }
        for r in &tu.refs {
            if core.clock.as_ref().map(|c| c.name() == r.name()).unwrap_or(false) {
                err(format!("TU '{}': cannot use the sample clock signal as trigger signal", tu.name));
            }
        }
    }
    // trigger expressions
    if !(1..=16).contains(&core.tes.len()) {
        err(format!("the number of TEs should be between 1 and 16 (got {})", core.tes.len()));
    }
    let tu_up: HashSet<String> = core.tus.iter().map(|t| t.name.to_uppercase()).collect();
    let tu_names: Vec<String> = core.tus.iter().map(|t| t.name.clone()).collect();
    let mut seen: HashSet<String> = HashSet::new();
    for te in &core.tes {
        if !is_name(&te.name) {
            err(format!("TE name '{}' contains invalid characters", te.name));
        }
        let up = te.name.to_uppercase();
        if seen.contains(&up) || tu_up.contains(&up) {
            err(format!("TE name '{}' is already used", te.name));
        }
        seen.insert(up);
        if ![1, 2, 4, 8, 16].contains(&te.max_sequence) {
            err(format!("TE '{}': max_sequence must be 1, 2, 4, 8 or 16", te.name));
        }
        if !(te.max_count.is_power_of_two() && te.max_count <= 65536) {
            err(format!("TE '{}': max_count must be 1, 2, 4, ... 65536", te.name));
        }
        if let Ok((steps, cnt, _)) = expr::check(&te.expr, &tu_names) {
            if steps > te.max_sequence {
                err(format!(
                    "TE '{}': the sequence depth ({steps}) is over the maximum sequence depth ({})",
                    te.name, te.max_sequence
                ));
            }
            if cnt > te.max_count {
                err(format!("TE '{}': the event counter ({cnt}) is over the maximum event counter ({})", te.name, te.max_count));
            }
        }
    }
    if core.final_counter > 0 && !(core.final_counter.is_power_of_two() && (2..=65536).contains(&core.final_counter)) {
        err("final_counter must be 2, 4, 8, ... 65536 (0 = off)".into());
    }
    if let Some(to) = &core.trigger_out {
        if !is_name(&to.net) {
            err(format!("trigger out net '{}' contains invalid characters", to.net));
        } else if design.lookup(&to.net).is_some() {
            err(format!("trigger out net '{}' is the same as a signal in the design", to.net));
        }
    }
    // resources
    let ebr = ebr_estimate(core);
    let avail = design.device.as_deref().and_then(ebr_count);
    if let Some(a) = avail {
        if ebr > a {
            err(format!("the number of EBRs needed ({ebr}) exceeds the number available ({a})"));
        }
    }
    out.push(Problem::new(
        "info",
        format!(
            "sample width {} bits x {}; about {ebr} EBR{}",
            sample_width(core),
            core.depth,
            avail.map(|a| format!(" of {a}")).unwrap_or_default()
        ),
    ));
    if design.has_core {
        out.push(Problem::new(
            "warning",
            "the netlist was synthesized WITH a Reveal core: names may be missing or wrong; run 'revealins synth <project>.ldf' for a clean netlist",
        ));
    }
    out
}
