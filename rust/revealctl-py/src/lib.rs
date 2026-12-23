//! Python bindings of the revealctl Rust library: `import revealctl_rs`.
//!
//! Analyzer: load_rvl, load_rvs, prepare, Analyzer(url|replay).check/capture, Capture.
//! Inserter: load_design, ins_check, ins_make, ins_import, ins_synth, diamond_drc.
//! Specs are passed as JSON text (same keys as the TOML probe spec).

use num_bigint::BigUint;
use pyo3::exceptions::{PyIOError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use revealctl::analyzer::capture::{self, Hooks, Outcome, Row, TriggerOptions};
use revealctl::analyzer::config::{self, Core, Position, Settings};
use revealctl::analyzer::jtag::{Jtag, MpsseJtag, ReplayJtag};
use revealctl::analyzer::protocol::{RevealCore, TRIG_PIPELINE};
use revealctl::analyzer::vcd;
use revealctl::inserter::{design, diamond, drc, rvl, spec};
use revealctl::Error;

fn perr(e: Error) -> PyErr {
    match e {
        Error::Value(m) | Error::Expr(m) => PyValueError::new_err(m),
        Error::Io(m) => PyIOError::new_err(m),
        Error::ReplayMismatch(m) => PyRuntimeError::new_err(format!("REPLAY MISMATCH {m}")),
        Error::Jtag(m) | Error::Protocol(m) => PyRuntimeError::new_err(m),
    }
}

// ------------------------------------------------------------------ analyzer
fn core_dict<'py>(py: Python<'py>, c: &Core) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("name", &c.name)?;
    d.set_item("id", c.id)?;
    d.set_item("signature", c.signature)?;
    d.set_item("depth", c.depth)?;
    d.set_item("width", c.width)?;
    d.set_item("sample_width", c.sample_width())?;
    d.set_item("capture_mode", c.capture_mode)?;
    d.set_item("min_samples", c.min_samples)?;
    d.set_item("event_cnt", c.event_cnt)?;
    d.set_item("timestamp", c.timestamp)?;
    d.set_item("inc_trig", c.inc_trig)?;
    d.set_item("sample_enable", c.sample_enable)?;
    d.set_item("por", c.por)?;
    let tr: Vec<(String, usize)> = c.trace.iter().map(|t| (t.name.clone(), t.bits.len())).collect();
    d.set_item("trace", tr)?;
    let tus = PyList::empty(py);
    for t in &c.tus {
        let x = PyDict::new(py);
        x.set_item("id", t.id)?;
        x.set_item("name", &t.name)?;
        x.set_item("signals", &t.signals)?;
        x.set_item("width", t.width)?;
        x.set_item("serial", t.serial)?;
        x.set_item("op", t.op)?;
        x.set_item("op_name", config::op_name(t.op))?;
        x.set_item("value", t.value.clone())?;
        x.set_item("mask", t.mask.clone())?;
        tus.append(x)?;
    }
    d.set_item("tus", tus)?;
    let tes = PyList::empty(py);
    for t in &c.tes {
        let x = PyDict::new(py);
        x.set_item("id", t.id)?;
        x.set_item("name", &t.name)?;
        x.set_item("expr", &t.expr)?;
        x.set_item("enable", t.enable)?;
        x.set_item("max_seq", t.max_seq)?;
        x.set_item("max_cnt", t.max_cnt)?;
        x.set_item("resource", t.resource)?;
        tes.append(x)?;
    }
    d.set_item("tes", tes)?;
    Ok(d)
}

fn settings_dict<'py>(py: Python<'py>, s: &Settings) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("and_all", s.and_all)?;
    d.set_item("final_count", s.final_count)?;
    d.set_item("samples", s.samples)?;
    d.set_item("triggers", s.triggers)?;
    d.set_item("position", s.position.to_string())?;
    Ok(d)
}

/// .rvl -> core description (dict)
#[pyfunction]
fn load_rvl<'py>(py: Python<'py>, path: &str) -> PyResult<Bound<'py, PyDict>> {
    let c = config::load_rvl(path, 0).map_err(perr)?;
    core_dict(py, &c)
}

/// .rvl + .rvs -> (core with the .rvs trigger setup applied, settings)
#[pyfunction]
fn load_rvs<'py>(py: Python<'py>, rvl: &str, rvs: &str) -> PyResult<(Bound<'py, PyDict>, Bound<'py, PyDict>)> {
    let mut c = config::load_rvl(rvl, 0).map_err(perr)?;
    let s = config::load_rvs(rvs, &mut c).map_err(perr)?;
    Ok((core_dict(py, &c)?, settings_dict(py, &s)?))
}

fn options(o: Option<&Bound<'_, PyDict>>) -> PyResult<TriggerOptions> {
    let mut t = TriggerOptions::default();
    let Some(o) = o else { return Ok(t) };
    let list = |k: &str| -> PyResult<Vec<String>> {
        Ok(match o.get_item(k)? {
            Some(v) if !v.is_none() => v.extract()?,
            _ => vec![],
        })
    };
    let opt_s = |k: &str| -> PyResult<Option<String>> {
        Ok(match o.get_item(k)? {
            Some(v) if !v.is_none() => Some(v.str()?.to_string()),
            _ => None,
        })
    };
    let opt_u = |k: &str| -> PyResult<Option<usize>> {
        Ok(match o.get_item(k)? {
            Some(v) if !v.is_none() => Some(v.extract()?),
            _ => None,
        })
    };
    let flag = |k: &str| -> PyResult<bool> {
        Ok(match o.get_item(k)? {
            Some(v) => v.is_truthy()?,
            None => false,
        })
    };
    t.rvs = opt_s("rvs")?.filter(|s| !s.is_empty());
    t.op = list("op")?;
    t.tu = list("tu")?;
    t.te = list("te")?;
    t.te_off = list("te_off")?;
    t.and_all = flag("and_all")?;
    t.or_all = flag("or_all")?;
    t.final_count = opt_u("final_count")?;
    t.samples = opt_u("samples")?;
    t.triggers = opt_u("triggers")?;
    t.pos = opt_s("pos")?;
    Ok(t)
}

/// Validate a trigger setup without hardware. options: dict with the CLI option names
/// (rvs, op, tu, te, te_off, and_all, or_all, final_count, samples, triggers, pos).
/// Returns {"core", "settings", "pos", "describe": [lines]}; ValueError if invalid.
#[pyfunction]
#[pyo3(signature = (rvl, options=None))]
fn prepare<'py>(py: Python<'py>, rvl: &str, options: Option<&Bound<'py, PyDict>>) -> PyResult<Bound<'py, PyDict>> {
    let mut c = config::load_rvl(rvl, 0).map_err(perr)?;
    let o = self::options(options)?;
    let (s, steps, pos) = capture::setup_trigger(&o, &mut c).map_err(perr)?;
    let d = PyDict::new(py);
    d.set_item("core", core_dict(py, &c)?)?;
    d.set_item("settings", settings_dict(py, &s)?)?;
    d.set_item("pos", pos)?;
    d.set_item("describe", capture::describe(&c, &steps))?;
    Ok(d)
}

/// A finished capture: signals [(name, width)], rows, note.
#[pyclass(module = "revealctl_rs")]
struct Capture {
    signals: Vec<(String, usize)>,
    rows: Vec<Row>,
    #[pyo3(get)]
    note: String,
    #[pyo3(get)]
    core: String,
    /// (operations checked, left over) when replaying a recorded session
    #[pyo3(get)]
    replay: Option<(usize, usize)>,
}

#[pymethods]
impl Capture {
    #[getter]
    fn signals(&self) -> Vec<(String, usize)> {
        self.signals.clone()
    }

    /// [{"t", "seg", "trig", "v": [int per signal]}]
    #[getter]
    fn rows<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let l = PyList::empty(py);
        for r in &self.rows {
            let d = PyDict::new(py);
            d.set_item("t", r.t)?;
            d.set_item("seg", r.seg)?;
            d.set_item("trig", r.trig)?;
            let v: Vec<BigUint> = r.v.clone();
            d.set_item("v", v)?;
            l.append(d)?;
        }
        Ok(l)
    }

    fn __len__(&self) -> usize {
        self.rows.len()
    }

    #[pyo3(signature = (path, clk_mhz=50.0, note=None))]
    fn write_vcd(&self, path: &str, clk_mhz: f64, note: Option<&str>) -> PyResult<()> {
        let n = note.map(String::from).unwrap_or_else(|| format!("core {}: {}", self.core, self.note));
        vcd::write(path, &self.signals, &self.rows, clk_mhz, &n).map_err(perr)
    }

    fn write_txt(&self, path: &str) -> PyResult<()> {
        vcd::write_txt(path, &self.signals, &self.rows).map_err(perr)
    }
}

/// The JTAG cable (FT2232H, libusb) or a recorded Diamond session (replay=trace.log).
/// The cable is opened for each call and released afterwards.
#[pyclass(module = "revealctl_rs")]
struct Analyzer {
    #[pyo3(get, set)]
    url: String,
    #[pyo3(get, set)]
    freq_mhz: f64,
    #[pyo3(get, set)]
    replay: Option<String>,
}

impl Analyzer {
    fn open(&self) -> Result<Box<dyn Jtag>, Error> {
        Ok(match &self.replay {
            Some(t) => Box::new(ReplayJtag::open(t)?),
            None => Box::new(MpsseJtag::open(&self.url, self.freq_mhz * 1e6)?),
        })
    }
}

fn call_bool(cb: &Option<Py<PyAny>>) -> bool {
    match cb {
        None => false,
        Some(f) => Python::attach(|py| f.call0(py).and_then(|r| r.is_truthy(py)).unwrap_or(false)),
    }
}

#[pymethods]
impl Analyzer {
    #[new]
    #[pyo3(signature = (url="ftdi://0x0403:0x6010/1".to_string(), freq_mhz=15.0, replay=None))]
    fn new(url: String, freq_mhz: f64, replay: Option<String>) -> Self {
        Analyzer { url, freq_mhz, replay }
    }

    /// Connect and read the signature -> (chip signature, .rvl signature, POR status or None)
    fn check(&self, py: Python<'_>, rvl: &str) -> PyResult<(u32, u32, Option<u16>)> {
        let c = config::load_rvl(rvl, 0).map_err(perr)?;
        py.detach(|| -> Result<_, Error> {
            let mut j = self.open()?;
            let r = RevealCore::new(j.as_mut(), None).connect(c.por);
            j.close();
            let (sig, por) = r?;
            Ok((sig, c.signature, por))
        })
        .map_err(perr)
    }

    /// Set up the trigger, arm, wait, read out. Returns a Capture, or None if nothing
    /// triggered (timeout / stopped). Callbacks (called from the worker, GIL taken):
    /// on_status(text), stop() -> bool, manual() -> bool (issue a manual trigger now).
    #[pyo3(signature = (rvl, options=None, timeout=None, use_timestamp=false, on_status=None, stop=None, manual=None, force=false))]
    #[allow(clippy::too_many_arguments)]
    fn capture(
        &self,
        py: Python<'_>,
        rvl: &str,
        options: Option<&Bound<'_, PyDict>>,
        timeout: Option<f64>,
        use_timestamp: bool,
        on_status: Option<Py<PyAny>>,
        stop: Option<Py<PyAny>>,
        manual: Option<Py<PyAny>>,
        force: bool,
    ) -> PyResult<Option<Capture>> {
        let mut core = config::load_rvl(rvl, 0).map_err(perr)?;
        let o = self::options(options)?;
        let (s, steps, pos) = capture::setup_trigger(&o, &mut core).map_err(perr)?;
        let replay = self.replay.is_some();
        let status = |m: String| {
            if let Some(f) = &on_status {
                Python::attach(|py| {
                    let _ = f.call1(py, (m,));
                });
            }
        };
        let r = py.detach(|| -> Result<Option<Capture>, Error> {
            let mut j = self.open()?;
            let res = (|| -> Result<Option<Capture>, Error> {
                let mut rc = RevealCore::new(j.as_mut(), None);
                status("connecting".into());
                let (sig, _) = rc.connect(core.por)?;
                if sig != core.signature && !force {
                    return Err(Error::Protocol(format!("signature mismatch: chip 0x{sig:08x}, rvl 0x{:08x}", core.signature)));
                }
                let pre = pos + TRIG_PIPELINE;
                rc.configure(&core, &steps, &s, pre, s.samples - 1 - pre)?;
                rc.arm()?;
                status("armed - waiting for trigger".into());
                let t0 = std::time::Instant::now();
                let ntrig = s.triggers;
                let mut on_poll = |_s0: u16, _s3: u16, s4: u16| {
                    status(format!("running {:.0}s - {s4}/{ntrig} trigger(s)", t0.elapsed().as_secs_f64()));
                };
                let stop_fn = || call_bool(&stop);
                let mut man = || call_bool(&manual);
                let mut hooks = Hooks { on_poll: &mut on_poll, stop: &stop_fn, manual: &mut man };
                let out = capture::finish(&mut rc, &core, &s, timeout, if replay { 0.0 } else { 0.3 }, None, use_timestamp, &mut hooks)?;
                let stats = rc.j.replay_stats();
                Ok(match out {
                    Outcome::NoTrigger { timeout } => {
                        status(format!("no trigger{}", if timeout { " (timeout)" } else { " (stopped)" }));
                        None
                    }
                    Outcome::Captured(c) => {
                        status(format!("captured: {}", c.note));
                        Some(Capture { signals: c.signals, rows: c.rows, note: c.note, core: core.name.clone(), replay: stats })
                    }
                })
            })();
            j.close();
            res
        });
        r.map_err(perr)
    }
}

// ------------------------------------------------------------------ inserter
fn sig_dict<'py>(py: Python<'py>, s: &design::Signal) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    let (label, width, notes) = s.describe();
    d.set_item("name", &s.name)?;
    d.set_item("label", label)?;
    d.set_item("width", width)?;
    d.set_item("notes", notes)?;
    d.set_item("left", s.left)?;
    d.set_item("right", s.right)?;
    d.set_item("kind", s.kind.as_str())?;
    d.set_item("port", s.port.clone())?;
    d.set_item("is_reg", s.is_reg)?;
    d.set_item("rtl_only", !s.in_netlist)?;
    d.set_item("buildable", !matches!(s.kind, design::SigKind::Int | design::SigKind::Enum))?;
    Ok(d)
}

/// Design tree from Diamond's synthesis output (impl dir or .lsedata).
#[pyfunction]
fn load_design<'py>(py: Python<'py>, impl_dir: &str) -> PyResult<Bound<'py, PyDict>> {
    let d = design::load(impl_dir).map_err(perr)?;
    let out = PyDict::new(py);
    out.set_item("title", &d.title)?;
    out.set_item("top", &d.top)?;
    out.set_item("family", d.family.clone())?;
    out.set_item("device", d.device.clone())?;
    out.set_item("entry", d.entry())?;
    out.set_item("clocks", d.clocks.clone())?;
    out.set_item("has_core", d.has_core)?;
    out.set_item("warnings", d.warnings.clone())?;
    out.set_item("lsedata", &d.lsedata)?;
    let l = PyList::empty(py);
    for s in d.sorted() {
        l.append(sig_dict(py, s)?)?;
    }
    out.set_item("signals", l)?;
    Ok(out)
}

fn build(impl_dir: &str, spec_json: &str) -> PyResult<(design::Design, spec::Core, Vec<(String, String)>)> {
    let d = design::load(impl_dir).map_err(perr)?;
    let sv = spec::parse_spec(spec_json, true).map_err(perr)?;
    let core = spec::build(&d, &sv);
    let probs = drc::check(&d, &core).into_iter().map(|p| (p.severity, p.message)).collect();
    Ok((d, core, probs))
}

/// Design rule check of a spec (JSON) -> {"problems": [(severity, message)], "ok", "summary"}
#[pyfunction]
fn ins_check<'py>(py: Python<'py>, impl_dir: &str, spec_json: &str) -> PyResult<Bound<'py, PyDict>> {
    let (_, core, probs) = build(impl_dir, spec_json)?;
    let d = PyDict::new(py);
    d.set_item("ok", !probs.iter().any(|p| p.0 == "error"))?;
    d.set_item(
        "summary",
        format!(
            "core {}: {} trace bits, {} TU, {} TE, depth {}, about {} EBR, Reveal_sig {}",
            core.name,
            drc::trace_width(&core),
            core.tus.len(),
            core.tes.len(),
            core.depth,
            drc::ebr_estimate(&core),
            core.signature
        ),
    )?;
    d.set_item("problems", probs)?;
    Ok(d)
}

/// Check and write <out_rvl> + .rvs. Raises ValueError on rule errors unless force.
/// Returns (rvl path, rvs path, problems).
#[pyfunction]
#[pyo3(signature = (impl_dir, spec_json, out_rvl, force=false))]
fn ins_make(impl_dir: &str, spec_json: &str, out_rvl: &str, force: bool) -> PyResult<(String, String, Vec<(String, String)>)> {
    let (d, core, probs) = build(impl_dir, spec_json)?;
    let errs: Vec<&str> = probs.iter().filter(|p| p.0 == "error").map(|p| p.1.as_str()).collect();
    if !errs.is_empty() && !force {
        return Err(PyValueError::new_err(format!("Design Rule Check FAILED:\n{}", errs.join("\n"))));
    }
    let (r, s) = rvl::write(&d, &core, out_rvl, None).map_err(perr)?;
    Ok((r, s, probs))
}

/// Existing .rvl (+ .rvs) -> spec as JSON text
#[pyfunction]
#[pyo3(signature = (rvl_path, rvs_path=None))]
fn ins_import(rvl_path: &str, rvs_path: Option<&str>) -> PyResult<String> {
    let v = rvl::read(rvl_path, rvs_path).map_err(perr)?;
    Ok(v.to_string())
}

/// Spec file (TOML or JSON) -> JSON text
#[pyfunction]
fn read_spec(path: &str) -> PyResult<String> {
    Ok(spec::read_spec(path).map_err(perr)?.to_string())
}

/// spec JSON -> TOML text
#[pyfunction]
#[pyo3(signature = (spec_json, netlist=None))]
fn spec_to_toml(spec_json: &str, netlist: Option<&str>) -> PyResult<String> {
    let v = spec::parse_spec(spec_json, true).map_err(perr)?;
    Ok(rvl::to_toml(&v, netlist))
}

/// Diamond: Synthesize Design without the Reveal core -> (impl dir, excluded .rvl files)
#[pyfunction]
#[pyo3(signature = (ldf, impl_name=None))]
fn ins_synth(py: Python<'_>, ldf: &str, impl_name: Option<&str>) -> PyResult<(String, Vec<String>)> {
    py.detach(|| diamond::synth(ldf, impl_name)).map_err(perr)
}

/// Diamond's own Inserter DRC on a .rvl -> (passed, lines), or None without Diamond
#[pyfunction]
fn diamond_drc(py: Python<'_>, rvl_path: &str, ldf: &str) -> PyResult<Option<(bool, Vec<String>)>> {
    py.detach(|| diamond::diamond_drc(rvl_path, ldf)).map_err(perr)
}

/// .ldf next to an implementation directory, if any
#[pyfunction]
fn find_ldf(impl_dir: &str) -> PyResult<Option<String>> {
    let d = design::load(impl_dir).map_err(perr)?;
    Ok(diamond::find_ldf(&d.lsedata, &d.title))
}

#[pyfunction]
fn find_diamondc() -> Option<String> {
    diamond::find_diamondc()
}

#[pyfunction]
fn list_ftdi() -> Vec<String> {
    revealctl::analyzer::jtag::list_ftdi()
}

#[pymodule]
fn revealctl_rs(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", revealctl::VERSION)?;
    m.add("TRIG_PIPELINE", TRIG_PIPELINE)?;
    for f in [
        wrap_pyfunction!(load_rvl, m)?,
        wrap_pyfunction!(load_rvs, m)?,
        wrap_pyfunction!(prepare, m)?,
        wrap_pyfunction!(load_design, m)?,
        wrap_pyfunction!(ins_check, m)?,
        wrap_pyfunction!(ins_make, m)?,
        wrap_pyfunction!(ins_import, m)?,
        wrap_pyfunction!(read_spec, m)?,
        wrap_pyfunction!(spec_to_toml, m)?,
        wrap_pyfunction!(ins_synth, m)?,
        wrap_pyfunction!(diamond_drc, m)?,
        wrap_pyfunction!(find_ldf, m)?,
        wrap_pyfunction!(find_diamondc, m)?,
        wrap_pyfunction!(list_ftdi, m)?,
    ] {
        m.add_function(f)?;
    }
    m.add_class::<Analyzer>()?;
    m.add_class::<Capture>()?;
    let _ = Position::Pre;
    Ok(())
}
