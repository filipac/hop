use crate::config::{tilde, Site};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct Tree {
    /// The worktree's root folder.
    pub root: PathBuf,
    /// The folder Herd serves inside it, if one of the site's `app` folders exists.
    pub app: Option<PathBuf>,
    pub branch: Option<String>,
    pub head: String,
    pub is_main: bool,
}

impl Tree {
    pub fn label(&self) -> String {
        self.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn branch_label(&self) -> String {
        match &self.branch {
            Some(b) => b.clone(),
            None => format!("detached @ {}", &self.head[..self.head.len().min(7)]),
        }
    }

    pub fn app(&self, site: &Site) -> Result<&Path> {
        match &self.app {
            Some(a) => Ok(a),
            None => bail!(
                "{} has none of the app folders of {} ({})",
                tilde(&self.root),
                site.name,
                site.app.join(", ")
            ),
        }
    }
}

/// What a tree needs to serve the site, and where its branch is.
#[derive(Debug, Clone, Default)]
pub struct Info {
    pub env: bool,
    /// None when the app has no composer.json / package.json / build check.
    pub vendor: Option<bool>,
    pub node: Option<bool>,
    pub built: Option<bool>,
    pub age: String,
    pub subject: String,
    pub changes: usize,
}

impl Info {
    pub fn missing(&self) -> Vec<&'static str> {
        let mut m = vec![];
        if !self.env {
            m.push(".env");
        }
        if self.vendor == Some(false) {
            m.push("vendor");
        }
        if self.node == Some(false) {
            m.push("node_modules");
        }
        if self.built == Some(false) {
            m.push("built assets");
        }
        m
    }
}

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .context("cannot run git")?;
    if !out.status.success() {
        bail!(
            "git {} in {}: {}",
            args.join(" "),
            tilde(dir),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// All worktrees of the site's repo, the main one first.
pub fn list(site: &Site) -> Result<Vec<Tree>> {
    let repo = site.repo_path();
    let out = git(&repo, &["worktree", "list", "--porcelain"])?;
    let mut trees = vec![];
    for (i, block) in out.split("\n\n").enumerate() {
        let (mut root, mut head, mut branch) = (None, String::new(), None);
        let mut skip = false;
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                root = Some(PathBuf::from(p));
            } else if let Some(h) = line.strip_prefix("HEAD ") {
                head = h.to_string();
            } else if let Some(b) = line.strip_prefix("branch ") {
                branch = Some(b.trim_start_matches("refs/heads/").to_string());
            } else if line == "bare" || line.starts_with("prunable") {
                skip = true;
            }
        }
        let Some(root) = root else { continue };
        if skip || !root.is_dir() {
            continue;
        }
        let app = resolve_app(site, &root);
        trees.push(Tree { root, app, branch, head, is_main: i == 0 });
    }
    if trees.is_empty() {
        bail!("no worktrees found for {} in {}", site.name, tilde(&repo));
    }
    Ok(trees)
}

/// Worktree entries git still lists although their folder is gone (`git worktree prune` clears them).
pub fn stale(site: &Site) -> Vec<PathBuf> {
    let Ok(out) = git(&site.repo_path(), &["worktree", "list", "--porcelain"]) else { return vec![] };
    out.split("\n\n")
        .filter_map(|b| {
            let root = b.lines().find_map(|l| l.strip_prefix("worktree "))?;
            let prunable = b.lines().any(|l| l.starts_with("prunable"));
            (prunable || !Path::new(root).exists()).then(|| PathBuf::from(root))
        })
        .collect()
}

fn resolve_app(site: &Site, root: &Path) -> Option<PathBuf> {
    let cands: Vec<PathBuf> = site
        .app
        .iter()
        .map(|a| if a == "." { root.to_path_buf() } else { root.join(a) })
        .collect();
    let looks_like_app = |p: &PathBuf| {
        p.join("index.php").is_file() || p.join("public/index.php").is_file() || p.join("artisan").is_file()
    };
    cands
        .iter()
        .find(|p| looks_like_app(p))
        .or_else(|| cands.iter().find(|p| p.is_dir()))
        .cloned()
}

pub fn info(site: &Site, tree: &Tree) -> Info {
    let mut info = Info::default();
    if let Some(app) = &tree.app {
        info.env = app.join(".env").is_file();
        if app.join("composer.json").is_file() {
            info.vendor = Some(app.join("vendor/autoload.php").is_file());
        }
        if app.join("package.json").is_file() {
            info.node = Some(app.join("node_modules").is_dir());
        }
        info.built = site.built.as_ref().map(|b| app.join(b).exists());
    }
    if let Ok(out) = git(&tree.root, &["log", "-1", "--format=%cr%x09%s"]) {
        let mut parts = out.trim_end().splitn(2, '\t');
        info.age = parts.next().unwrap_or_default().replace(" ago", "");
        info.subject = parts.next().unwrap_or_default().to_string();
    }
    if let Ok(out) = git(&tree.root, &["status", "--porcelain"]) {
        info.changes = out.lines().count();
    }
    info
}

/// Info for many trees at once (git runs in parallel).
pub fn infos(site: &Site, trees: &[Tree]) -> Vec<Info> {
    std::thread::scope(|s| {
        let handles: Vec<_> = trees.iter().map(|t| s.spawn(move || info(site, t))).collect();
        handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
    })
}

pub fn canon(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// The tree that contains `path` (the deepest, since worktrees can live inside the main one).
pub fn containing<'a>(trees: &'a [Tree], path: &Path) -> Option<&'a Tree> {
    let path = canon(path);
    trees
        .iter()
        .filter(|t| path.starts_with(canon(&t.root)))
        .max_by_key(|t| canon(&t.root).components().count())
}

/// Finds a tree by `main`, a path, or part of its folder or branch name. Exact beats
/// suffix beats prefix beats substring, so `925` picks `app-925` over `app-925-staging`.
pub fn find<'a>(site: &Site, trees: &'a [Tree], q: &str) -> Result<&'a Tree> {
    if q == "main" {
        if let Some(t) = trees.iter().find(|t| t.is_main) {
            return Ok(t);
        }
    }
    if q.contains('/') || q == "." || q == ".." || q.starts_with('~') {
        let p = crate::config::expand(q);
        let p = if p.is_relative() { std::env::current_dir()?.join(p) } else { p };
        if let Some(t) = containing(trees, &p) {
            return Ok(t);
        }
        bail!("{} is not inside a worktree of {}", p.display(), site.name);
    }
    let ql = q.to_lowercase();
    let score = |t: &Tree| -> u8 {
        [t.label().to_lowercase(), t.branch.clone().unwrap_or_default().to_lowercase()]
            .iter()
            .map(|n| {
                if *n == ql {
                    4
                } else if n.ends_with(&ql) {
                    3
                } else if n.starts_with(&ql) {
                    2
                } else if n.contains(&ql) {
                    1
                } else {
                    0
                }
            })
            .max()
            .unwrap_or(0)
    };
    let best = trees.iter().map(score).max().unwrap_or(0);
    if best == 0 {
        bail!(
            "no worktree of {} matches '{q}' (trees: {})",
            site.name,
            trees.iter().map(|t| t.label()).collect::<Vec<_>>().join(", ")
        );
    }
    let hits: Vec<&Tree> = trees.iter().filter(|t| score(t) == best).collect();
    if hits.len() > 1 {
        bail!(
            "'{q}' matches several worktrees of {}: {}",
            site.name,
            hits.iter().map(|t| t.label()).collect::<Vec<_>>().join(", ")
        );
    }
    Ok(hits[0])
}
