//! Waveform export: VCD and text (like Reveal Analyzer's export -vcd / -txt).

use std::fmt::Write as _;
use std::io::Write;

use super::capture::Row;
use crate::error::Result;

fn id(n: usize) -> String {
    let (mut s, mut n) = (String::new(), n + 1);
    while n > 0 {
        let r = (n - 1) % 94;
        n = (n - 1) / 94;
        s.push((33 + r as u8) as char);
    }
    s
}

/// signals: [(name, width)]; one time block per sample (also unchanged ones: keeps sample
/// counting exact), then a closing time stamp.
pub fn write(path: &str, signals: &[(String, usize)], rows: &[Row], clk_mhz: f64, note: &str) -> Result<()> {
    let period_ps = (1e6 / clk_mhz).round() as u64;
    let n = signals.len();
    let (tid, sid) = (id(n), id(n + 1));
    let ids: Vec<String> = (0..n).map(id).collect();
    let mut f = String::new();
    let _ = writeln!(f, "$comment revealctl {note} $end");
    f.push_str("$timescale 1ps $end\n$scope module reveal $end\n");
    for (i, (name, w)) in signals.iter().enumerate() {
        let _ = writeln!(f, "$var wire {w} {} {name} $end", ids[i]);
    }
    let _ = writeln!(f, "$var wire 1 {tid} reveal_trigger $end");
    let _ = writeln!(f, "$var integer 32 {sid} reveal_segment $end\n$upscope $end\n$enddefinitions $end");
    let mut prev: Vec<Option<&num_bigint::BigUint>> = vec![None; n];
    let (mut last_t, mut prev_trig, mut prev_seg): (Option<u64>, Option<bool>, Option<usize>) = (None, None, None);
    for r in rows {
        let mut t = r.t;
        if let Some(l) = last_t {
            if t <= l {
                t = l + 1; // never go back in time
            }
        }
        let _ = writeln!(f, "#{}", t * period_ps);
        for (i, (_, w)) in signals.iter().enumerate() {
            let v = &r.v[i];
            if prev[i] != Some(v) {
                prev[i] = Some(v);
                if *w == 1 {
                    let _ = writeln!(f, "{v}{}", ids[i]);
                } else {
                    let _ = writeln!(f, "b{v:b} {}", ids[i]);
                }
            }
        }
        if prev_trig != Some(r.trig) {
            prev_trig = Some(r.trig);
            let _ = writeln!(f, "{}{tid}", r.trig as u8);
        }
        if prev_seg != Some(r.seg) {
            prev_seg = Some(r.seg);
            let _ = writeln!(f, "b{:b} {sid}", r.seg);
        }
        last_t = Some(t);
    }
    if let Some(l) = last_t {
        let _ = writeln!(f, "#{}", (l + 1) * period_ps);
    }
    std::fs::File::create(path)?.write_all(f.as_bytes())?;
    Ok(())
}

pub fn write_txt(path: &str, signals: &[(String, usize)], rows: &[Row]) -> Result<()> {
    let mut f = String::from("sample\ttime\tsegment\ttrigger\t");
    f.push_str(&signals.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join("\t"));
    f.push('\n');
    for (i, r) in rows.iter().enumerate() {
        let vals: Vec<String> = r
            .v
            .iter()
            .zip(signals)
            .map(|(v, (_, w))| format!("{v:0width$x}", width = w.div_ceil(4).max(1)))
            .collect();
        let _ = writeln!(f, "{i}\t{}\t{}\t{}\t{}", r.t, r.seg, if r.trig { "T" } else { "" }, vals.join("\t"));
    }
    std::fs::File::create(path)?.write_all(f.as_bytes())?;
    Ok(())
}
