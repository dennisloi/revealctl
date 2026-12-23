//! revealctl - open-source host for Lattice Reveal logic-analyzer cores (ECP5).
//! Same command line as the Python revealctl (see revealctl/README.md).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};
use revealctl::analyzer::capture::{self, Hooks, Outcome, TriggerOptions};
use revealctl::analyzer::config::{self, Core, Settings};
use revealctl::analyzer::jtag::{Jtag, MpsseJtag, ReplayJtag};
use revealctl::analyzer::protocol::{RevealCore, TRIG_PIPELINE};
use revealctl::analyzer::vcd;
use revealctl::Error;

#[derive(Parser)]
#[command(name = "revealctl", version, about = "open-source host for Lattice Reveal logic-analyzer cores (ECP5)")]
struct Cli {
    /// URL of the JTAG cable
    #[arg(long, default_value = "ftdi://0x0403:0x6010/1", global = true)]
    url: String,
    /// TCK frequency (Diamond uses 15)
    #[arg(long = "freq-mhz", default_value_t = 15.0, global = true)]
    freq_mhz: f64,
    /// offline: replay a recorded session (trace.log)
    #[arg(long, global = true)]
    replay: Option<String>,
    /// log every register access
    #[arg(short, long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args, Clone)]
struct Common {
    #[arg(long)]
    rvl: String,
    #[arg(long, default_value_t = 0)]
    core: u32,
    /// ignore signature mismatch
    #[arg(long)]
    force: bool,
}

#[derive(Args, Clone)]
struct Run {
    /// samples per trigger (multiple trigger capture)
    #[arg(long, overrides_with = "samples")]
    samples: Option<usize>,
    /// number of triggers (multiple trigger capture)
    #[arg(long, overrides_with = "triggers")]
    triggers: Option<usize>,
    /// seconds to wait for the trigger
    #[arg(long, overrides_with = "timeout")]
    timeout: Option<f64>,
    /// sample clock, for VCD timing
    #[arg(long = "clk-mhz", default_value_t = 50.0, overrides_with = "clk_mhz")]
    clk_mhz: f64,
    /// use the core's timestamp as VCD time (gaps from sample enable)
    #[arg(long = "timestamp-time")]
    timestamp_time: bool,
    #[arg(short = 'o', long = "out", overrides_with = "out")]
    out: Option<String>,
    /// also write a text table
    #[arg(long, overrides_with = "txt")]
    txt: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// connect and show the core
    Info(Common),
    /// set up the trigger, arm, wait, read out
    Capture {
        #[command(flatten)]
        c: Common,
        /// take TU/TE settings and trigger options from a .rvs
        #[arg(long, overrides_with = "rvs")]
        rvs: Option<String>,
        /// TUn=VALUE (0x.., 0b.., 0o.., decimal; x = don't care)
        #[arg(long)]
        tu: Vec<String>,
        /// TUn=OP: == != > >= < <= rise fall
        #[arg(long)]
        op: Vec<String>,
        /// [TEn=]EXPR
        #[arg(long)]
        te: Vec<String>,
        #[arg(long = "te-off")]
        te_off: Vec<String>,
        #[arg(long = "and-all", conflicts_with = "or_all")]
        and_all: bool,
        #[arg(long = "or-all")]
        or_all: bool,
        #[arg(long = "final-count", overrides_with = "final_count")]
        final_count: Option<usize>,
        /// pre | center | post | samples before the trigger
        #[arg(long, overrides_with = "pos")]
        pos: Option<String>,
        /// manual trigger after SECONDS, repeated every SECONDS (min 0.5)
        #[arg(long, num_args = 0..=1, default_missing_value = "0", overrides_with = "manual")]
        manual: Option<f64>,
        #[command(flatten)]
        r: Run,
    },
    /// read what a POR core captured at power-up
    Por {
        #[command(flatten)]
        c: Common,
        #[command(flatten)]
        r: Run,
    },
}

fn connect(c: &Common, core: &Core, rc: &mut RevealCore) -> Result<Option<u16>, Error> {
    let (sig, por_status) = rc.connect(core.por)?;
    let ok = sig == core.signature;
    println!(
        "core {}: signature chip=0x{sig:08x} rvl=0x{:08x} {}",
        core.name,
        core.signature,
        if ok { "OK" } else { "MISMATCH" }
    );
    if !ok && !c.force {
        return Err(Error::Protocol("bitstream and .rvl do not match (use --force to ignore)".into()));
    }
    Ok(por_status)
}

fn info(c: &Common, rc: &mut RevealCore) -> Result<i32, Error> {
    let core = config::load_rvl(&c.rvl, c.core)?;
    let por_status = connect(c, &core, rc)?;
    let mode = if core.capture_mode != 0 {
        format!("multiple trigger (min {} samples/trigger)", core.min_samples)
    } else {
        "single trigger".into()
    };
    println!(
        "  depth {}, {mode}, sample width {} bits (trace {}, trigger signals {}, timestamp {})",
        core.depth,
        core.sample_width(),
        core.width,
        core.trig_width(),
        core.timestamp
    );
    let mut opts: Vec<String> = vec![];
    if core.sample_enable {
        opts.push("sample enable".into());
    }
    if core.por {
        opts.push("POR".into());
    }
    if core.event_cnt > 0 {
        opts.push(format!("final event counter <= {}", core.event_cnt));
    }
    if !opts.is_empty() {
        println!("  options: {}", opts.join(", "));
    }
    if let Some(st) = por_status {
        println!("  POR capture {}", if st == 5 { "complete" } else { "armed, waiting for trigger" });
    }
    for s in &core.trace {
        println!("  trace  {:20} {:3} bit(s)", s.name, s.bits.len());
    }
    for t in &core.tus {
        let kind = if t.serial > 0 { format!("serial compare, {} bits", t.serial) } else { format!("{} bit(s)", t.width) };
        println!("  {:6} {:20} {kind}", t.name, t.signals);
    }
    for t in &core.tes {
        println!(
            "  {:6} max sequence {}, max event count {}, {}",
            t.name,
            t.max_seq,
            t.max_cnt,
            if t.resource != 0 { "EBR" } else { "slices" }
        );
    }
    Ok(0)
}

fn finish(rc: &mut RevealCore, core: &Core, s: &Settings, r: &Run, manual: Option<f64>, replay: bool, stop: Arc<AtomicBool>) -> Result<i32, Error> {
    println!(
        "armed, waiting for trigger{} ... (Ctrl-C = stop)",
        r.timeout.map(|t| format!(" (timeout {t}s)")).unwrap_or_default()
    );
    let interval = if replay { 0.0 } else { 0.5 };
    let stop_fn = move || stop.load(Ordering::SeqCst);
    let mut on_poll = |_: u16, _: u16, _: u16| {};
    let mut no_manual = || false;
    let mut hooks = Hooks { on_poll: &mut on_poll, stop: &stop_fn, manual: &mut no_manual };
    match capture::finish(rc, core, s, r.timeout, interval, manual, r.timestamp_time, &mut hooks)? {
        Outcome::NoTrigger { timeout } => {
            println!("no trigger{}", if timeout { " (timeout)" } else { " (stopped)" });
            Ok(2)
        }
        Outcome::Captured(c) => {
            let out = r.out.clone().unwrap_or_else(|| "capture.vcd".into());
            vcd::write(&out, &c.signals, &c.rows, r.clk_mhz, &format!("core {}: {}", core.name, c.note))?;
            if let Some(t) = &r.txt {
                vcd::write_txt(t, &c.signals, &c.rows)?;
            }
            println!("captured {} -> {out}", c.note);
            if let Some((checked, left)) = rc.j.replay_stats() {
                println!("replay: {checked} JTAG operations matched the recording, {left} left over");
            }
            Ok(0)
        }
    }
}

fn run(cli: &Cli, j: &mut dyn Jtag, stop: Arc<AtomicBool>) -> Result<i32, Error> {
    let log: Option<revealctl::analyzer::protocol::LogFn> =
        if cli.verbose { Some(Box::new(|m: &str| println!("    {m}"))) } else { None };
    let mut rc = RevealCore::new(j, log);
    let replay = cli.replay.is_some();
    match &cli.cmd {
        Cmd::Info(c) => info(c, &mut rc),
        Cmd::Capture { c, rvs, tu, op, te, te_off, and_all, or_all, final_count, pos, manual, r } => {
            let mut core = config::load_rvl(&c.rvl, c.core)?;
            let o = TriggerOptions {
                rvs: rvs.clone(),
                op: op.clone(),
                tu: tu.clone(),
                te: te.clone(),
                te_off: te_off.clone(),
                and_all: *and_all,
                or_all: *or_all,
                final_count: *final_count,
                samples: r.samples,
                triggers: r.triggers,
                pos: pos.clone(),
            };
            let (s, steps, p) = capture::setup_trigger(&o, &mut core)?;
            let pre = p + TRIG_PIPELINE;
            let post = s.samples - 1 - pre;
            for l in capture::describe(&core, &steps) {
                println!("{l}");
            }
            let extra = format!(
                "{}{}",
                if s.and_all { ", AND all TEs" } else { "" },
                if s.final_count > 0 { format!(", final count {}", s.final_count) } else { String::new() }
            );
            if core.capture_mode != 0 {
                println!("capture: {} trigger(s) x {} samples, trigger at {p}{extra}", s.triggers, s.samples);
            } else {
                println!("capture: {} samples, trigger at {p}{extra}", s.samples);
            }
            let por_status = connect(c, &core, &mut rc)?;
            if por_status.is_some() {
                println!("note: POR capture pending in the core - it is replaced by this run (use `por` to read it)");
            }
            rc.configure(&core, &steps, &s, pre, post)?;
            rc.arm()?;
            finish(&mut rc, &core, &s, r, *manual, replay, stop)
        }
        Cmd::Por { c, r } => {
            let core = config::load_rvl(&c.rvl, c.core)?;
            if !core.por {
                return Err(Error::Value("core was built without POR debug".into()));
            }
            let por_status = connect(c, &core, &mut rc)?;
            if por_status.is_none() {
                println!("no POR capture in the core (already read, or the core was re-armed)");
                return Ok(2);
            }
            let s = Settings {
                samples: if core.capture_mode == 0 { core.depth } else { r.samples.unwrap_or(core.min_samples) },
                triggers: r.triggers.unwrap_or(1),
                ..Settings::default()
            };
            rc.arm()?; // Diamond re-issues ARM; the POR trigger setup stays
            finish(&mut rc, &core, &s, r, None, replay, stop)
        }
    }
}

fn main() {
    let cli = Cli::parse();
    let stop = Arc::new(AtomicBool::new(false));
    {
        let s = stop.clone();
        let _ = ctrlc::set_handler(move || s.store(true, Ordering::SeqCst));
    }
    let j: Result<Box<dyn Jtag>, Error> = match &cli.replay {
        Some(t) => ReplayJtag::open(t).map(|j| Box::new(j) as Box<dyn Jtag>),
        None => MpsseJtag::open(&cli.url, cli.freq_mhz * 1e6).map(|j| Box::new(j) as Box<dyn Jtag>),
    };
    let code = match j {
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
        Ok(mut j) => {
            let r = run(&cli, j.as_mut(), stop);
            j.close();
            match r {
                Ok(c) => c,
                Err(Error::ReplayMismatch(m)) => {
                    eprintln!("REPLAY MISMATCH {m}");
                    3
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    1
                }
            }
        }
    };
    std::process::exit(code);
}
