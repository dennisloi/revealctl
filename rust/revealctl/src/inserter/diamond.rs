//! Optional helpers that call Lattice Diamond (`diamondc`): the Inserter's own DRC on a
//! generated .rvl, and "Synthesize Design" without the Reveal core.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::analyzer::config::{children, parse_xml, read_xml};
use crate::error::{Error, Result};

pub fn find_diamondc() -> Option<String> {
    let mut c: Vec<PathBuf> = vec![];
    if let Ok(p) = std::env::var("DIAMONDC") {
        c.push(p.into());
    }
    for var in ["DIAMOND_DIR", "FOUNDRY"] {
        if let Ok(b) = std::env::var(var) {
            let b = b.split("/ispfpga").next().unwrap_or(&b).to_string();
            c.push(Path::new(&b).join("bin/lin64/diamondc"));
        }
    }
    for base in ["/usr/local/diamond", "/opt/lscc/diamond"] {
        let mut v: Vec<PathBuf> =
            std::fs::read_dir(base).map(|r| r.filter_map(|e| e.ok()).map(|e| e.path().join("bin/lin64/diamondc")).collect()).unwrap_or_default();
        v.sort();
        v.reverse();
        c.extend(v);
    }
    if let Ok(path) = std::env::var("PATH") {
        c.extend(path.split(':').map(|d| Path::new(d).join("diamondc")));
    }
    c.into_iter().find(|p| p.is_file()).map(|p| p.to_string_lossy().to_string())
}

/// the .ldf next to the implementation directory that holds `lsedata`
pub fn find_ldf(lsedata: &str, title: &str) -> Option<String> {
    let impl_dir = Path::new(lsedata).parent()?;
    let proj = impl_dir.parent()?;
    let cand = proj.join(format!("{title}.ldf"));
    if cand.exists() {
        return Some(cand.to_string_lossy().to_string());
    }
    let found: Vec<PathBuf> = std::fs::read_dir(proj).ok()?.filter_map(|e| e.ok()).map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "ldf").unwrap_or(false)).collect();
    if found.len() == 1 { Some(found[0].to_string_lossy().to_string()) } else { None }
}

fn run_tcl(dc: &str, tcl: &str, cwd: &Path) -> Result<(bool, String)> {
    let dir = std::env::temp_dir().join(format!("revealctl-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let f = dir.join("run.tcl");
    std::fs::write(&f, tcl)?;
    let out = Command::new(dc)
        .arg(&f)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::Io(format!("{dc}: {e}")))?;
    let _ = std::fs::remove_dir_all(&dir);
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success(), text))
}

/// Diamond's Inserter DRC (`rvl_project run -drc`) on `rvl`. Returns (passed, report lines);
/// Ok(None) if Diamond or the project is not found.
pub fn diamond_drc(rvl: &str, ldf: &str) -> Result<Option<(bool, Vec<String>)>> {
    let Some(dc) = find_diamondc() else { return Ok(None) };
    let ldf = std::fs::canonicalize(ldf).map_err(|e| Error::Io(format!("{ldf}: {e}")))?;
    let rvl = std::fs::canonicalize(rvl).map_err(|e| Error::Io(format!("{rvl}: {e}")))?;
    let tcl = format!(
        "prj_project open \"{}\"\nrvl_project open \"{}\"\nif {{[catch {{rvl_project run -drc}} e]}} {{ puts \"REVEALINS_DRC_FAILED\" }}\nrvl_project close -force\nprj_project close\n",
        ldf.display(),
        rvl.display()
    );
    let (_, text) = run_tcl(&dc, &tcl, ldf.parent().unwrap())?;
    let text = text.split("Loading Reveal project...").last().unwrap_or("").to_string();
    let lines: Vec<String> = text
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| l.starts_with("ERROR") || l.starts_with("WARNING") || l.starts_with("INFO - The number") || l.starts_with("Design Rule"))
        .collect();
    let ok = !text.contains("REVEALINS_DRC_FAILED") && lines.iter().any(|l| l.contains("Design Rule Check PASSED"));
    Ok(Some((ok, lines)))
}

/// Synthesize Design without the Reveal core: the project's .rvl sources are excluded for
/// this run; the .ldf is restored byte for byte. Returns the implementation directory.
pub fn synth(ldf: &str, impl_name: Option<&str>) -> Result<(String, Vec<String>)> {
    let dc = find_diamondc().ok_or_else(|| Error::Io("diamondc not found (set DIAMONDC)".into()))?;
    let ldf = std::fs::canonicalize(ldf).map_err(|e| Error::Io(format!("{ldf}: {e}")))?;
    let ls = ldf.to_string_lossy().to_string();
    let text = read_xml(&ls)?;
    let doc = parse_xml(&ls, &text)?;
    let root = doc.root_element();
    let imp = impl_name.map(String::from).or(root.attribute("default_implementation").map(String::from)).unwrap_or("impl1".into());
    let el = children(root, "Implementation")
        .find(|i| i.attribute("title") == Some(imp.as_str()))
        .ok_or_else(|| Error::Value(format!("no implementation '{imp}' in {ls}")))?;
    let rvls: Vec<String> = el
        .descendants()
        .filter(|s| s.has_tag_name("Source") && s.attribute("type") == Some("Reveal") && s.attribute("excluded").is_none())
        .map(|s| s.attribute("name").unwrap_or("").to_string())
        .collect();
    let dir = el.attribute("dir").unwrap_or(&imp).to_string();
    let mut tcl = format!("prj_project open \"{ls}\"\n");
    for r in &rvls {
        tcl += &format!("prj_src exclude -impl {imp} \"{r}\"\n");
    }
    tcl += &format!("prj_run Synthesis -impl {imp}\nprj_project close\n");
    let before = std::fs::read(&ldf)?;
    let (ok, out) = run_tcl(&dc, &tcl, ldf.parent().unwrap())?;
    if std::fs::read(&ldf)? != before {
        std::fs::write(&ldf, &before)?; // never leave the .rvl excluded
    }
    let errs: Vec<String> = out.lines().filter(|l| l.starts_with("ERROR")).map(String::from).collect();
    if !ok || !errs.is_empty() {
        return Err(Error::Value(format!("synthesis FAILED\n{}", errs.iter().take(10).cloned().collect::<Vec<_>>().join("\n"))));
    }
    Ok((ldf.parent().unwrap().join(dir).to_string_lossy().to_string(), rvls))
}
