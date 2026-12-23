//! revealins - create Reveal Inserter projects (.rvl + .rvs) from Diamond's synthesis output.
//! Same command line as the Python revealins (inserter/README.md).

use std::path::Path;

use clap::{Parser, Subcommand};
use revealctl::inserter::{design, diamond, drc, rvl, spec, Problem};

#[derive(Parser)]
#[command(name = "revealins", version, about = "create Reveal Inserter projects (.rvl + .rvs) from Diamond's synthesis output")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// list the probe-able signals (design tree)
    Signals {
        /// implementation directory after synthesis (or its .lsedata)
        impl_dir: String,
        /// glob filter, e.g. 'u_cnt/*'
        pattern: Option<String>,
    },
    /// write a starting spec
    Init {
        impl_dir: String,
        #[arg(short, long, default_value = "probe.toml")]
        output: String,
        #[arg(long)]
        force: bool,
    },
    /// check and write reveal.rvl + reveal.rvs
    Make {
        spec: String,
        #[arg(long)]
        netlist: Option<String>,
        /// also run Diamond's Inserter DRC (needs Diamond)
        #[arg(long)]
        diamond: bool,
        #[arg(long)]
        ldf: Option<String>,
        #[arg(short, long)]
        verbose: bool,
        /// output .rvl (the .rvs is written next to it)
        #[arg(short, long)]
        output: Option<String>,
        /// write even if the rules fail
        #[arg(long)]
        force: bool,
    },
    /// design rules only
    Check {
        spec: String,
        #[arg(long)]
        netlist: Option<String>,
        #[arg(long)]
        diamond: bool,
        #[arg(long)]
        ldf: Option<String>,
        #[arg(short, long)]
        verbose: bool,
    },
    /// existing .rvl/.rvs -> spec
    Import {
        rvl: String,
        #[arg(long)]
        rvs: Option<String>,
        /// netlist path to put in the spec
        #[arg(long)]
        netlist: Option<String>,
        #[arg(short, long)]
        output: Option<String>,
    },
    /// Diamond synthesis without the Reveal core (needs Diamond)
    Synth {
        ldf: String,
        #[arg(long = "impl")]
        impl_name: Option<String>,
    },
}

fn die(m: impl std::fmt::Display) -> ! {
    eprintln!("revealins: {m}");
    std::process::exit(1)
}

fn load(p: &str) -> design::Design {
    design::load(p).unwrap_or_else(|e| die(e))
}

fn glob_match(pat: &str, s: &str) -> bool {
    // fnmatch: * ? [..]
    let re: String = pat
        .chars()
        .map(|c| match c {
            '*' => ".*".to_string(),
            '?' => ".".to_string(),
            '[' | ']' => c.to_string(),
            c => regex::escape(&c.to_string()),
        })
        .collect();
    regex::Regex::new(&format!("^{re}$")).map(|r| r.is_match(s)).unwrap_or(false)
}

fn signals(impl_dir: &str, pattern: Option<&str>) {
    let d = load(impl_dir);
    println!(
        "design {}  top {}  {} {}  {}",
        d.title,
        d.top,
        d.family.as_deref().unwrap_or("?"),
        d.device.as_deref().unwrap_or(""),
        d.entry()
    );
    if !d.clocks.is_empty() {
        println!("clocks: {}", d.clocks.join(", "));
    }
    let rows: Vec<(String, usize, String)> = d
        .sorted()
        .into_iter()
        .filter(|s| pattern.map(|p| glob_match(&p.to_lowercase(), &s.name.to_lowercase())).unwrap_or(true))
        .map(|s| s.describe())
        .collect();
    let w = rows.iter().map(|r| r.0.len()).max().unwrap_or(10).max(10);
    for (n, width, extra) in &rows {
        println!("  {n:<w$} {width:4}  {extra}");
    }
    let rtl = rows.iter().any(|r| r.2.contains("rtl-only"));
    println!(
        "{} signals{}",
        rows.len(),
        if rtl { " (rtl-only = merged into another net by synthesis, still probe-able)" } else { "" }
    );
    for m in &d.warnings {
        println!("note: {m}");
    }
    if d.has_core {
        println!("WARNING: this netlist was synthesized WITH a Reveal core: istflow rewrites the hierarchy and\n         renames the probed nets, so the list is incomplete. Run 'revealins synth <project>.ldf'.");
    }
}

fn relpath(target: &Path, base: &Path) -> String {
    let t: Vec<_> = target.components().collect();
    let b: Vec<_> = base.components().collect();
    let common = t.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut out = vec!["..".to_string(); b.len() - common];
    out.extend(t[common..].iter().map(|c| c.as_os_str().to_string_lossy().to_string()));
    if out.is_empty() { ".".into() } else { out.join("/") }
}

fn init(impl_dir: &str, output: &str, force: bool) {
    let d = load(impl_dir);
    let clk = d.clocks.first().cloned().unwrap_or_else(|| {
        d.signals.values().find(|s| s.port.as_deref() == Some("in") && s.name.to_lowercase().contains("clk")).map(|s| s.name.clone()).unwrap_or("clk".into())
    });
    let mut cands: Vec<&design::Signal> = d
        .signals
        .values()
        .filter(|s| s.in_netlist && s.name != clk && matches!(s.kind, design::SigKind::Bit | design::SigKind::Vector | design::SigKind::Bool) && s.port.is_none())
        .collect();
    cands.sort_by_key(|s| (!s.is_reg, s.name.matches('/').count(), s.name.clone()));
    let first: Vec<&design::Signal> = cands.into_iter().take(4).collect();
    let abs_impl = std::fs::canonicalize(impl_dir).unwrap_or_else(|_| impl_dir.into());
    let out_dir = std::fs::canonicalize(Path::new(output).parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")))
        .unwrap_or_else(|_| ".".into());
    let mut rel = relpath(&abs_impl, &out_dir);
    if rel.matches("..").count() > 2 {
        rel = abs_impl.to_string_lossy().to_string();
    }
    let base = Path::new(output).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or(output.into());
    let mut l: Vec<String> = vec![
        format!("# revealins probe spec for design '{}' (top {}).", d.title, d.top),
        format!("# Edit, then:  revealins make {base}"),
        format!("netlist = \"{rel}\""),
        String::new(),
        "[core]".into(),
        format!("# name = \"{}_LA0\"", d.top),
        format!("clock = \"{clk}\""),
        "depth = 1024                 # 16 .. 65536 samples".into(),
        "# memory = \"EBR\"             # trace buffer in EBR or DRAM (distributed RAM)".into(),
        "# timestamp = 0              # timestamp bits (0 = off)".into(),
        "# include_trigger = false    # add the trigger signals to the trace".into(),
        "# capture = \"single\"         # single | multiple (segmented)".into(),
        "# min_samples = 8            # multiple: minimum samples per trigger".into(),
        "# sample_enable = \"en\"       # \"!en\" = active low".into(),
        "# final_counter = 0          # final event counter max (0 = off)".into(),
        "# radix = \"bin\"              # default TU radix: bin oct dec hex".into(),
        "# trigger_out = { net = \"trig_out\", type = \"NET\", active_low = false, min_pulse = 0 }".into(),
        "# por = { enable = \"por_en\", active_low = false, triggers = 1 }".into(),
        "trace = [".into(),
    ];
    l.extend(first.iter().map(|s| format!("    \"{}\",", s.name)));
    l.extend([
        "]".to_string(),
        String::new(),
        "[[tu]]".into(),
        format!("signals = [\"{}\"]", first.first().map(|s| s.name.as_str()).unwrap_or("")),
        "op = \"==\"                   # == != > >= < <= rise fall serial".into(),
        format!("value = \"0b{}\"      # 0x.. 0b.. 0o.. decimal; x = don't care", "0".repeat(first.first().map(|s| s.width).unwrap_or(1))),
        String::new(),
        "[[te]]".into(),
        "expr = \"TU1\"                # & | ^ ! () THEN NEXT #n ##n".into(),
        "# max_sequence = 1          # derived from the expression when omitted".into(),
        "# max_count = 1".into(),
        "# memory = \"EBR\"            # EBR | slice".into(),
        String::new(),
        "# ---- signals in the synthesized design (name[range] width notes) ----".into(),
    ]);
    for s in d.sorted() {
        let (n, w, extra) = s.describe();
        l.push(format!("# {n:<40} {w:4}  {extra}"));
    }
    if Path::new(output).exists() && !force {
        die(format!("{output} exists (use --force)"));
    }
    std::fs::write(output, l.join("\n") + "\n").unwrap_or_else(|e| die(e));
    println!("wrote {output}: {} signals listed; clock '{clk}'", d.signals.len());
}

fn build(spec_path: &str, netlist: Option<&str>) -> (design::Design, spec::Core, Vec<Problem>, serde_json::Value) {
    let sv = spec::read_spec(spec_path).unwrap_or_else(|e| die(e));
    let impl_dir = netlist.map(String::from).or_else(|| spec::netlist_path(&sv, spec_path)).unwrap_or_else(|| {
        die("no netlist: set 'netlist = \"impl1\"' in the spec or use --netlist")
    });
    let d = load(&impl_dir);
    let core = spec::build(&d, &sv);
    let probs = drc::check(&d, &core);
    (d, core, probs, sv)
}

fn report(probs: &[Problem], verbose: bool) -> bool {
    let errors = probs.iter().filter(|p| p.is_error()).count();
    for p in probs {
        if p.severity == "info" && !verbose {
            continue;
        }
        println!("{:7} {}", p.severity.to_uppercase(), p.message);
    }
    println!(
        "Design Rule Check {}",
        if errors > 0 { format!("FAILED: {errors} error(s)") } else { "PASSED".into() }
    );
    errors == 0
}

fn run_diamond(d: &design::Design, rvl_path: &str, ldf: Option<&str>) -> bool {
    let ldf = ldf.map(String::from).or_else(|| diamond::find_ldf(&d.lsedata, &d.title));
    let Some(ldf) = ldf else {
        println!("diamond DRC: skipped (no .ldf found; use --ldf)");
        return true;
    };
    match diamond::diamond_drc(rvl_path, &ldf) {
        Ok(None) => {
            println!("diamond DRC: skipped (diamondc not found; set DIAMONDC)");
            true
        }
        Ok(Some((ok, lines))) => {
            for l in lines {
                println!("diamond: {l}");
            }
            println!("diamond DRC: {}", if ok { "PASSED" } else { "FAILED" });
            ok
        }
        Err(e) => die(e),
    }
}

/// absolute, normalised (like os.path.abspath)
fn abspath(p: &str) -> String {
    let path = Path::new(p);
    let full = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap().join(path) };
    let mut out = std::path::PathBuf::new();
    for c in full.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c.as_os_str()),
        }
    }
    out.to_string_lossy().to_string()
}

fn main() {
    let cli = Cli::parse();
    let code = match cli.cmd {
        Cmd::Signals { impl_dir, pattern } => {
            signals(&impl_dir, pattern.as_deref());
            0
        }
        Cmd::Init { impl_dir, output, force } => {
            init(&impl_dir, &output, force);
            0
        }
        Cmd::Make { spec: sp, netlist, diamond: dia, ldf, verbose, output, force } => {
            let (d, core, probs, sv) = build(&sp, netlist.as_deref());
            let ok = report(&probs, verbose);
            if !ok && !force {
                std::process::exit(1);
            }
            let spec_dir = Path::new(&abspath(&sp)).parent().unwrap().to_path_buf();
            let out = match output {
                Some(o) => o,
                None => {
                    let o = sv.get("output").and_then(|v| v.as_str()).unwrap_or("reveal.rvl");
                    if Path::new(o).is_absolute() { o.into() } else { spec_dir.join(o).to_string_lossy().to_string() }
                }
            };
            let out = abspath(&out);
            let base = Path::new(&out).file_name().unwrap().to_string_lossy().to_string();
            if !regex::Regex::new(r"^[A-Za-z0-9_.]+$").unwrap().is_match(&base) {
                println!("WARNING file name '{base}': the Inserter refuses names with other characters than letters, digits and '_' (\"Invalid file name\") when it saves");
            }
            let (r, s) = rvl::write(&d, &core, &out, None).unwrap_or_else(|e| die(e));
            println!("wrote {r}\n      {s}");
            println!(
                "core {}: {} trace bits, {} TU, {} TE, depth {}, Reveal_sig {}",
                core.name,
                drc::trace_width(&core),
                core.tus.len(),
                core.tes.len(),
                core.depth,
                core.signature
            );
            println!("next: add the .rvl to the Diamond project (Tcl: prj_src add {base}) and run the flow; istflow inserts the core during synthesis");
            if dia && !run_diamond(&d, &r, ldf.as_deref()) { 1 } else { 0 }
        }
        Cmd::Check { spec: sp, netlist, diamond: dia, ldf, verbose } => {
            let (d, core, probs, _) = build(&sp, netlist.as_deref());
            let mut ok = report(&probs, verbose);
            if dia && ok {
                let dir = std::env::temp_dir().join(format!("revealins-{}", std::process::id()));
                std::fs::create_dir_all(&dir).unwrap();
                let p = dir.join("check.rvl").to_string_lossy().to_string();
                rvl::write(&d, &core, &p, None).unwrap_or_else(|e| die(e));
                ok = run_diamond(&d, &p, ldf.as_deref());
                let _ = std::fs::remove_dir_all(&dir);
            }
            if ok { 0 } else { 1 }
        }
        Cmd::Import { rvl: r, rvs, netlist, output } => {
            let s = rvl::read(&r, rvs.as_deref()).unwrap_or_else(|e| die(e));
            let text = rvl::to_toml(&s, netlist.as_deref());
            match output {
                Some(o) => {
                    std::fs::write(&o, text).unwrap_or_else(|e| die(e));
                    println!("wrote {o}");
                }
                None => println!("{text}"),
            }
            0
        }
        Cmd::Synth { ldf, impl_name } => {
            println!("synthesizing {ldf}");
            match diamond::synth(&ldf, impl_name.as_deref()) {
                Ok((dir, rvls)) => {
                    if !rvls.is_empty() {
                        println!("(without {})", rvls.join(", "));
                    }
                    let d = load(&dir);
                    println!("ok: {dir}: {} signals{}", d.signals.len(), if d.has_core { " (still contains a core?)" } else { "" });
                    0
                }
                Err(e) => {
                    println!("{e}");
                    1
                }
            }
        }
    };
    std::process::exit(code);
}
