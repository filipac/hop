//! Helpers that make a worktree servable: copy the gitignored config from the main tree,
//! clone vendor/node_modules from it (APFS clones: instant, no extra disk), install, build.

use crate::config::{expand, tilde, Site};
use crate::trees::{self, Tree};
use anyhow::{bail, Context, Result};
use std::collections::HashSet;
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

/// Copies one path from the main tree's app folder when the tree lacks it.
pub fn copy_one(rel: &str, main: &Path, app: &Path) -> Result<()> {
    let (src, dst) = (main.join(rel), app.join(rel));
    if dst.symlink_metadata().is_err() {
        clone_path(&src, &dst).with_context(|| format!("copying {rel} from the main tree"))?;
    }
    Ok(())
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

fn porcelain(root: &Path) -> HashSet<String> {
    trees::git(root, &["status", "--porcelain"])
        .map(|o| o.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// Runs `f`, then lists the files it changed that git tracks or shows (a build that rewrites
/// committed assets, an install that rewrites a lockfile), so they are not committed by accident.
fn watching(tree: &Tree, f: impl FnOnce() -> Result<()>) -> Result<()> {
    let before = porcelain(&tree.root);
    let res = f();
    let after = porcelain(&tree.root);
    let mut new: Vec<&String> = after.difference(&before).collect();
    if !new.is_empty() {
        new.sort();
        println!("{}", paint("1;33", "▸ files this changed in the worktree (git status):"));
        for l in &new {
            println!("  {l}");
        }
        println!(
            "  {}",
            paint("2", &format!("if that is not meant to ship: git -C {} restore -- <path>", tilde(&tree.root)))
        );
    }
    res
}

fn deps_inner(site: &Site, main: &Tree, tree: &Tree) -> Result<()> {
    if !site.clone.is_empty() {
        print_report("clone dependencies from the main tree", &seed(site, main, tree)?);
    }
    run(&site.install, tree.app(site)?)
}

/// Clone deps from the main tree, then install.
pub fn deps(site: &Site, main: &Tree, tree: &Tree) -> Result<()> {
    watching(tree, || deps_inner(site, main, tree))
}

pub fn build(site: &Site, tree: &Tree) -> Result<()> {
    watching(tree, || run(&site.build, tree.app(site)?))
}

/// Everything a fresh worktree needs: config, dependencies, built assets.
pub fn setup(site: &Site, main: &Tree, tree: &Tree) -> Result<()> {
    println!("{}", paint("1", &format!("Setting up {} for {}", tree.label(), site.name)));
    watching(tree, || {
        print_report("copy config from the main tree", &env(site, main, tree)?);
        deps_inner(site, main, tree)?;
        run(&site.build, tree.app(site)?)
    })
}

fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The branch new worktrees start from: configured, else origin's default branch.
pub fn default_base(site: &Site) -> Option<String> {
    site.base.clone().or_else(|| {
        trees::git(&site.repo_path(), &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    })
}

/// Runs the site's `remove` command for the tree; output captured, so it works inside the TUI.
pub fn remove_tree(site: &Site, tree: &Tree, force: bool) -> Result<()> {
    if tree.is_main {
        bail!("{} is the main checkout; hop does not remove it", tree.label());
    }
    let repo = site.repo_path();
    let cmd = site
        .remove
        .replace("{repo}", &sq(&repo.to_string_lossy()))
        .replace("{path}", &sq(&tree.root.to_string_lossy()))
        .replace("{branch}", &sq(tree.branch.as_deref().unwrap_or("")))
        .replace("{force}", if force { "--force" } else { "" });
    let out = Command::new("/bin/sh").arg("-c").arg(&cmd).current_dir(&repo).output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = if err.trim().is_empty() { String::from_utf8_lossy(&out.stdout).into_owned() } else { err.into_owned() };
        bail!("`{cmd}` failed: {}", msg.trim());
    }
    Ok(())
}

/// Makes a worktree on a new branch with the site's `new` command, and returns it.
pub fn new_tree(site: &Site, branch: &str, base: Option<&str>) -> Result<Tree> {
    let branch = branch.trim();
    let repo = site.repo_path();
    let ok = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["check-ref-format", "--branch", branch])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if branch.is_empty() || !ok {
        bail!("{branch:?} is not a valid branch name");
    }
    let slug: String = branch
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let path = match &site.worktrees {
        Some(t) => expand(&t.replace("{slug}", &slug)),
        None => {
            let name = repo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            repo.parent().unwrap_or(&repo).join(format!("{name}-{slug}"))
        }
    };
    let base = base.map(str::to_string).or_else(|| default_base(site)).unwrap_or_else(|| "HEAD".into());
    let cmd = site
        .new
        .replace("{repo}", &sq(&repo.to_string_lossy()))
        .replace("{branch}", &sq(branch))
        .replace("{path}", &sq(&path.to_string_lossy()))
        .replace("{base}", &sq(&base));
    println!("{}", paint("1;36", &format!("▸ {cmd}")));
    let st = Command::new("/bin/sh").arg("-c").arg(&cmd).current_dir(&repo).status()?;
    if !st.success() {
        bail!("`{cmd}` failed ({st})");
    }
    trees::list(site)?
        .into_iter()
        .find(|t| t.branch.as_deref() == Some(branch))
        .with_context(|| format!("the command ran, but no worktree has branch {branch} checked out"))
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
