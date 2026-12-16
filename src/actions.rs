//! Helpers that make a worktree servable: copy the gitignored config from the main tree,
//! clone vendor/node_modules from it (APFS clones: instant, no extra disk), install, build.

use crate::config::{expand, tilde, Site};
use crate::trees::{self, Tree};
use anyhow::{bail, Context, Result};
use std::collections::HashSet;
use std::ffi::CString;
use std::os::raw::{c_char, c_int};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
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
    // A link is copied as a link (clonefile would follow it).
    if src.symlink_metadata()?.file_type().is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(src)?, dst)?;
        return Ok(());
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

/// Every path git ignores in the main checkout (with `all`, other untracked paths too),
/// a wholly ignored folder as one entry (`vendor/`), relative to the checkout root.
fn untracked_paths(main: &Path, all: bool) -> Result<Vec<String>> {
    let mut args = vec!["ls-files", "--others", "--exclude-standard", "--directory", "-z"];
    let mut paths: Vec<String> = vec![];
    if all {
        let out = trees::git(main, &args)?;
        paths.extend(out.split('\0').filter(|p| !p.is_empty()).map(String::from));
    }
    args.insert(2, "--ignored");
    let out = trees::git(main, &args)?;
    paths.extend(out.split('\0').filter(|p| !p.is_empty()).map(String::from));
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Copies every gitignored path of the main checkout into the tree (APFS clones), so a site
/// runs without hop knowing its setup: vendor, node_modules, .env, storage, built assets…
/// Skips what the tree already has and anything that is or holds another worktree. A link
/// that points into the main checkout by absolute path is re-pointed into the tree.
pub fn copy_untracked(site: &Site, main: &Tree, tree: &Tree, all: bool) -> Result<String> {
    if tree.is_main {
        bail!("{} is the main checkout", tree.label());
    }
    let main_root = trees::canon(&main.root);
    let root = trees::canon(&tree.root);
    let others: Vec<PathBuf> =
        trees::list(site)?.iter().map(|t| trees::canon(&t.root)).filter(|r| *r != main_root).collect();
    let mut copied: Vec<String> = vec![];
    let mut kept: Vec<PathBuf> = vec![];

    fn walk(
        rel: &Path,
        main_root: &Path,
        root: &Path,
        others: &[PathBuf],
        copied: &mut Vec<String>,
        kept: &mut Vec<PathBuf>,
    ) -> Result<()> {
        let src = main_root.join(rel);
        if others.iter().any(|o| src.starts_with(o)) {
            return Ok(());
        }
        if src.is_dir() && others.iter().any(|o| o.starts_with(&src)) {
            // A folder that holds a worktree (.claude/worktrees, say): go in, around it.
            let mut kids: Vec<_> = std::fs::read_dir(&src)?.flatten().map(|e| e.file_name()).collect();
            kids.sort();
            for k in kids {
                walk(&rel.join(k), main_root, root, others, copied, kept)?;
            }
            return Ok(());
        }
        let dst = root.join(rel);
        if dst.symlink_metadata().is_ok() {
            kept.push(rel.to_path_buf());
            return Ok(());
        }
        let meta = src.symlink_metadata()?;
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&src)?;
            let target = match target.strip_prefix(main_root) {
                Ok(inside) if target.is_absolute() => root.join(inside),
                _ => target,
            };
            if let Some(p) = dst.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::os::unix::fs::symlink(target, &dst)?;
        } else {
            clone_path(&src, &dst).with_context(|| format!("copying {}", rel.display()))?;
        }
        copied.push(format!("{}{}", rel.display(), if meta.is_dir() { "/" } else { "" }));
        Ok(())
    }

    for rel in untracked_paths(&main_root, all)? {
        let rel = PathBuf::from(rel.trim_end_matches('/'));
        // git can list a folder and also paths inside it; the folder's copy has those.
        let inside = |p: &Path| rel != p && rel.starts_with(p);
        if copied.iter().any(|c| c.ends_with('/') && inside(Path::new(c.trim_end_matches('/'))))
            || kept.iter().any(|k| inside(k))
        {
            continue;
        }
        walk(&rel, &main_root, &root, &others, &mut copied, &mut kept)?;
    }
    let mut summary = format!("copied {} path(s) from the main checkout", copied.len());
    if !kept.is_empty() {
        summary += &format!(", kept {} the tree already had", kept.len());
    }
    let shown: Vec<&str> = copied.iter().take(12).map(String::as_str).collect();
    if !shown.is_empty() {
        summary += &format!(": {}", shown.join(", "));
        if copied.len() > shown.len() {
            summary += &format!(" and {} more", copied.len() - shown.len());
        }
    }
    Ok(summary)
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

/// What a branch name means for a new worktree.
pub enum BranchKind {
    /// No such branch: a new one, from the base.
    New,
    /// A local branch no worktree has: the worktree checks it out.
    Local,
    /// Checked out in that worktree already; git allows a branch in one worktree only.
    CheckedOut(PathBuf),
    /// Only on origin (an agent pushed it, say): a new local branch starts there.
    Remote(String),
}

pub fn branch_kind(site: &Site, branch: &str) -> BranchKind {
    let repo = site.repo_path();
    let has = |r: &str| trees::git(&repo, &["show-ref", "--verify", "--quiet", r]).is_ok();
    if has(&format!("refs/heads/{branch}")) {
        if let Ok(ts) = trees::list(site) {
            if let Some(t) = ts.iter().find(|t| t.branch.as_deref() == Some(branch)) {
                return BranchKind::CheckedOut(t.root.clone());
            }
        }
        return BranchKind::Local;
    }
    if has(&format!("refs/remotes/origin/{branch}")) {
        return BranchKind::Remote(format!("origin/{branch}"));
    }
    BranchKind::New
}

/// A line for the new-worktree dialog: what happens with this branch name.
pub fn branch_hint(site: &Site, branch: &str) -> (String, bool) {
    let branch = branch.trim();
    if branch.is_empty() {
        return (String::new(), true);
    }
    let base = default_base(site).unwrap_or_else(|| "HEAD".into());
    match branch_kind(site, branch) {
        BranchKind::New => (format!("new branch {branch}, from {base}"), true),
        BranchKind::Local => (format!("branch {branch} exists: the worktree checks it out"), true),
        BranchKind::Remote(r) => (format!("{branch} is on origin only: a local branch starts from {r}"), true),
        BranchKind::CheckedOut(p) => (format!("{branch} is checked out in {}: pick that tree instead", tilde(&p)), false),
    }
}

/// How far a branch is from the base and from its copy on origin, for the removal question.
pub struct BranchState {
    pub ahead: usize,
    pub pushed: bool,
    pub base: String,
}

impl BranchState {
    /// A line for the question, and whether deleting the branch would lose commits.
    pub fn describe(&self, branch: &str) -> (String, bool) {
        if self.ahead == 0 {
            (format!("branch {branch} has nothing that is not in {}", self.base), false)
        } else if self.pushed {
            (format!("branch {branch}: {} commit(s) not in {}, all pushed to origin/{branch}", self.ahead, self.base), false)
        } else {
            (format!("branch {branch}: {} commit(s) not in {} and not pushed", self.ahead, self.base), true)
        }
    }
}

pub fn branch_state(site: &Site, branch: &str) -> Option<BranchState> {
    let repo = site.repo_path();
    let base = default_base(site).unwrap_or_else(|| "HEAD".into());
    let ahead = trees::git(&repo, &["rev-list", "--count", &format!("{base}..{branch}")]).ok()?.trim().parse().ok()?;
    let pushed = trees::git(&repo, &["merge-base", "--is-ancestor", branch, &format!("origin/{branch}")]).is_ok();
    Some(BranchState { ahead, pushed, base })
}

/// Runs the site's `delete_branch` command.
pub fn delete_branch(site: &Site, branch: &str) -> Result<()> {
    let repo = site.repo_path();
    let cmd = site.delete_branch.replace("{repo}", &sq(&repo.to_string_lossy())).replace("{branch}", &sq(branch));
    let out = Command::new("/bin/sh").arg("-c").arg(&cmd).current_dir(&repo).output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = if err.trim().is_empty() { String::from_utf8_lossy(&out.stdout).into_owned() } else { err.into_owned() };
        bail!("`{cmd}` failed: {}", msg.trim());
    }
    Ok(())
}

/// Makes a worktree for the branch and returns it: a new branch with the site's `new` command,
/// or, when the branch exists, a checkout of it (`checkout`; a branch only on origin starts
/// from there).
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
    let (template, base) = match branch_kind(site, branch) {
        BranchKind::CheckedOut(p) => {
            bail!("branch {branch} is checked out in {} already; pick that tree instead", tilde(&p))
        }
        BranchKind::Local => (&site.checkout, String::new()),
        BranchKind::Remote(r) => (&site.new, r),
        BranchKind::New => (
            &site.new,
            base.map(str::to_string).or_else(|| default_base(site)).unwrap_or_else(|| "HEAD".into()),
        ),
    };
    let cmd = template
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
