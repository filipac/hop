//! Helpers that make a worktree servable: copy the gitignored config from the main tree,
//! clone vendor/node_modules from it (APFS clones: instant, no extra disk), install, build.

use crate::config::{tilde, Site};
use crate::trees::Tree;
use anyhow::{bail, Context, Result};
use std::ffi::CString;
use std::os::raw::{c_char, c_int};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

extern "C" {
    // macOS: clones a file or a whole folder tree copy-on-write.
    fn clonefile(src: *const c_char, dst: *const c_char, flags: u32) -> c_int;
}

/// Copy-on-write clone of a file or folder; falls back to `cp -R` (another volume, say).
fn clone_path(src: &Path, dst: &Path) -> Result<()> {
    if let Some(p) = dst.parent() {
        std::fs::create_dir_all(p)?;
    }
    let s = CString::new(src.as_os_str().as_bytes())?;
    let d = CString::new(dst.as_os_str().as_bytes())?;
    if unsafe { clonefile(s.as_ptr(), d.as_ptr(), 0) } == 0 {
        return Ok(());
    }
    let st = Command::new("cp").arg("-R").arg(src).arg(dst).status()?;
    if !st.success() {
        bail!("cp {} {} failed", tilde(src), tilde(dst));
    }
    Ok(())
}

/// Copies each path of `list` from the main tree's app folder when the tree lacks it.
/// Never overwrites. Returns one line per path.
fn copy_missing(list: &[String], main: &Path, app: &Path) -> Result<Vec<String>> {
    let mut report = vec![];
    for rel in list {
        let rel = rel.trim_end_matches('/');
        let (src, dst) = (main.join(rel), app.join(rel));
        if main == app {
            report.push(format!("· {rel}: this is the main tree"));
        } else if dst.symlink_metadata().is_ok() {
            report.push(format!("· {rel}: already there, kept"));
        } else if src.symlink_metadata().is_err() {
            report.push(format!("! {rel}: not in the main tree either"));
        } else {
            clone_path(&src, &dst).with_context(|| format!("copying {rel}"))?;
            report.push(format!("✓ {rel}: copied from the main tree"));
        }
    }
    Ok(report)
}

/// Copies the gitignored config (`copy`: .env and friends) from the main tree.
pub fn env(site: &Site, main: &Tree, tree: &Tree) -> Result<Vec<String>> {
    copy_missing(&site.copy, main.app(site)?, tree.app(site)?)
}

/// Clones dependency folders (`clone`: vendor, node_modules) from the main tree when missing,
/// so the install that follows only reconciles the differences.
pub fn seed(site: &Site, main: &Tree, tree: &Tree) -> Result<Vec<String>> {
    copy_missing(&site.clone, main.app(site)?, tree.app(site)?)
}

/// Runs shell commands in `dir`, output straight to the terminal. Stops at the first failure.
pub fn run(cmds: &[String], dir: &Path) -> Result<()> {
    if cmds.is_empty() {
        println!("(nothing configured)");
    }
    for c in cmds {
        println!("{}  {}", paint("1;36", &format!("▸ {c}")), paint("2", &tilde(dir)));
        let st = Command::new("/bin/sh")
            .arg("-c")
            .arg(c)
            .current_dir(dir)
            .status()
            .with_context(|| format!("cannot run `{c}`"))?;
        if !st.success() {
            bail!("`{c}` failed ({st})");
        }
    }
    Ok(())
}

/// ANSI colour when stdout is a terminal.
pub fn paint(code: &str, s: &str) -> String {
    use std::io::IsTerminal;
    if std::io::stdout().is_terminal() {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

fn print_report(title: &str, lines: &[String]) {
    println!("{}", paint("1;36", &format!("▸ {title}")));
    for l in lines {
        println!("  {l}");
    }
}

/// Clone deps from the main tree, then install.
pub fn deps(site: &Site, main: &Tree, tree: &Tree) -> Result<()> {
    if !site.clone.is_empty() {
        print_report("clone dependencies from the main tree", &seed(site, main, tree)?);
    }
    run(&site.install, tree.app(site)?)
}

pub fn build(site: &Site, tree: &Tree) -> Result<()> {
    run(&site.build, tree.app(site)?)
}

/// Everything a fresh worktree needs: config, dependencies, built assets.
pub fn setup(site: &Site, main: &Tree, tree: &Tree) -> Result<()> {
    println!("{}", paint("1", &format!("Setting up {} for {}", tree.label(), site.name)));
    print_report("copy config from the main tree", &env(site, main, tree)?);
    deps(site, main, tree)?;
    build(site, tree)
}

pub fn open(url: &str) -> Result<()> {
    Command::new("open").arg(url).status().context("cannot run open")?;
    Ok(())
}

/// Opens the worktree (its root, the repo) in the git client.
pub fn git_app(app: &str, tree: &Tree) -> Result<()> {
    let out = Command::new("open")
        .arg("-a")
        .arg(app)
        .arg(&tree.root)
        .output()
        .context("cannot run open")?;
    if !out.status.success() {
        bail!("cannot open {} in {app}: {}", tilde(&tree.root), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// An interactive shell in the tree's app folder; returns when it exits.
pub fn shell(site: &Site, tree: &Tree) -> Result<()> {
    let sh = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    println!("{}", paint("2", &format!("{}: exit the shell to go back", tilde(tree.app(site)?))));
    Command::new(sh).current_dir(tree.app(site)?).status()?;
    Ok(())
}
