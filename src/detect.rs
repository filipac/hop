//! `hop add`: a `[[site]]` entry worked out from what a repo looks like.

use crate::config::{self, expand, tilde, Config};
use crate::db::read_key;
use crate::trees;
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct DbDraft {
    pub file: String,
    pub name: String,
    pub user: String,
    pub pass: String,
}

#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub name: String,
    pub repo: String,
    pub app: String,
    pub url: String,
    pub install: Vec<String>,
    pub build: Vec<String>,
    pub copy: Vec<String>,
    pub clone: Vec<String>,
    pub built: Option<String>,
    pub db: Option<DbDraft>,
    /// Herd already links `name` into this repo.
    pub linked: bool,
}

fn looks_like_app(p: &Path) -> bool {
    p.join("index.php").is_file() || p.join("public/index.php").is_file() || p.join("artisan").is_file()
}

/// The repo's main checkout: the folder that holds the common .git.
pub fn main_root(dir: &Path) -> Result<PathBuf> {
    let common = trees::git(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .with_context(|| format!("{} is not inside a git repository", tilde(dir)))?;
    let common = PathBuf::from(common.trim());
    if common.file_name().is_some_and(|n| n == ".git") {
        return Ok(common.parent().unwrap().to_path_buf());
    }
    Ok(PathBuf::from(trees::git(dir, &["rev-parse", "--show-toplevel"])?.trim()))
}

fn worktree_roots(main: &Path) -> Vec<PathBuf> {
    trees::git(main, &["worktree", "list", "--porcelain"])
        .map(|o| o.lines().filter_map(|l| l.strip_prefix("worktree ").map(PathBuf::from)).collect())
        .unwrap_or_default()
}

/// The app folder, relative to the tree root: the nearest folder at or above `dir` that looks
/// like a PHP app, else the first one in the main tree (two levels down at most).
fn find_app(dir: &Path, top: &Path, main: &Path) -> String {
    for a in dir.ancestors() {
        if !a.starts_with(top) {
            break;
        }
        if looks_like_app(a) {
            let rel = a.strip_prefix(top).unwrap_or(Path::new(""));
            return if rel.as_os_str().is_empty() { ".".into() } else { rel.display().to_string() };
        }
    }
    if looks_like_app(main) {
        return ".".into();
    }
    let skip = |n: &str| n.starts_with('.') || n == "vendor" || n == "node_modules";
    let children = |p: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(p)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir() && !skip(&p.file_name().unwrap_or_default().to_string_lossy()))
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    };
    for c in children(main) {
        if looks_like_app(&c) {
            return c.strip_prefix(main).unwrap().display().to_string();
        }
    }
    for c in children(main) {
        for g in children(&c) {
            if looks_like_app(&g) {
                return g.strip_prefix(main).unwrap().display().to_string();
            }
        }
    }
    ".".into()
}

fn slug(s: &str) -> String {
    let s: String = s.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    s.trim_matches('-').to_string()
}

pub fn detect(cfg: &Config, dir: &Path) -> Result<Draft> {
    let dir = trees::canon(dir);
    let main = main_root(&dir)?;
    let top = PathBuf::from(trees::git(&dir, &["rev-parse", "--show-toplevel"])?.trim());
    let app = find_app(&dir, &top, &main);
    let main_app = if app == "." { main.clone() } else { main.join(&app) };

    // A Herd link that already points into one of the repo's worktrees names the site.
    let roots: Vec<PathBuf> = worktree_roots(&main).iter().map(|r| trees::canon(r)).collect();
    let mut linked = None;
    if let Ok(rd) = fs::read_dir(expand(&cfg.herd_sites)) {
        let mut links: Vec<_> = rd.flatten().collect();
        links.sort_by_key(|e| e.file_name());
        for e in links {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with('.') {
                continue;
            }
            if let Ok(t) = fs::read_link(e.path()) {
                let t = trees::canon(&t);
                if roots.iter().any(|r| t.starts_with(r)) {
                    linked = Some(n);
                    break;
                }
            }
        }
    }
    let name = linked.clone().unwrap_or_else(|| {
        let base = if app == "." { main.file_name() } else { Path::new(&app).file_name() };
        slug(&base.unwrap_or_default().to_string_lossy())
    });

    let has = |f: &str| main_app.join(f).exists();
    let pm = if has("pnpm-lock.yaml") {
        "pnpm"
    } else if has("yarn.lock") {
        "yarn"
    } else if has("bun.lockb") || has("bun.lock") {
        "bun"
    } else {
        "npm"
    };
    let mut install = vec![];
    if has("composer.json") {
        install.push("composer install --no-interaction".to_string());
    }
    let mut build = vec![];
    if has("package.json") {
        install.push(match pm {
            "pnpm" => "pnpm install --frozen-lockfile".into(),
            "yarn" => "yarn install --frozen-lockfile".into(),
            "bun" => "bun install --frozen-lockfile".into(),
            _ => "npm install --no-audit --no-fund --no-save".to_string(),
        });
        let pkg = fs::read_to_string(main_app.join("package.json")).unwrap_or_default();
        if pkg.contains("\"build\"") {
            build.push(format!("{pm} run build"));
        }
    }
    let built = (has("artisan") && (has("vite.config.js") || has("vite.config.ts") || has("vite.config.mjs")))
        .then(|| "public/build/manifest.json".to_string());
    let copy: Vec<String> = [".env"].iter().filter(|f| has(f)).map(|s| s.to_string()).collect();
    let clone: Vec<String> = ["vendor", "node_modules"].iter().filter(|f| has(f)).map(|s| s.to_string()).collect();

    let env = main_app.join(".env");
    let key = |k: &str| read_key(&env, k).is_some();
    let db = if key("DB_DATABASE") {
        let conn = read_key(&env, "DB_CONNECTION").unwrap_or_else(|| "mysql".into());
        (conn == "mysql" || conn == "mariadb").then(|| DbDraft {
            file: ".env".into(),
            name: "DB_DATABASE".into(),
            user: "DB_USERNAME".into(),
            pass: "DB_PASSWORD".into(),
        })
    } else if key("DB_NAME") {
        Some(DbDraft {
            file: ".env".into(),
            name: "DB_NAME".into(),
            user: if key("DB_USER") { "DB_USER" } else { "DB_USERNAME" }.into(),
            pass: if key("DB_PASS") { "DB_PASS" } else { "DB_PASSWORD" }.into(),
        })
    } else {
        None
    };

    Ok(Draft {
        name,
        repo: tilde(&main),
        app,
        url: String::new(),
        install,
        build,
        copy,
        clone,
        built,
        db,
        linked: linked.is_some(),
    })
}

fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn list(v: &[String]) -> String {
    format!("[{}]", v.iter().map(|s| q(s)).collect::<Vec<_>>().join(", "))
}

impl Draft {
    pub fn toml(&self) -> String {
        let mut s = String::from("\n[[site]]\n");
        s += &format!("name    = {}\n", q(&self.name));
        s += &format!("repo    = {}\n", q(&self.repo));
        s += &format!("app     = {}\n", list(std::slice::from_ref(&self.app)));
        if !self.url.trim().is_empty() {
            s += &format!("url     = {}\n", q(self.url.trim()));
        }
        s += &format!("copy    = {}\n", list(&self.copy));
        s += &format!("clone   = {}\n", list(&self.clone));
        s += &format!("install = {}\n", list(&self.install));
        s += &format!("build   = {}\n", list(&self.build));
        if let Some(b) = &self.built {
            s += &format!("built   = {}\n", q(b));
        }
        if let Some(d) = &self.db {
            s += "\n[site.db]\n";
            s += &format!("file = {}\nname = {}\nuser = {}\npass = {}\n", q(&d.file), q(&d.name), q(&d.user), q(&d.pass));
        }
        s
    }

    pub fn check(&self) -> Result<()> {
        if self.name.is_empty() || !self.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') {
            bail!("the site name {:?} can only have letters, digits, - _ and .", self.name);
        }
        let repo = expand(&self.repo);
        main_root(&repo).with_context(|| format!("{} is not a git repository", self.repo))?;
        let app = if self.app == "." { repo.clone() } else { repo.join(&self.app) };
        if !app.is_dir() {
            bail!("{} has no folder {}", self.repo, self.app);
        }
        Ok(())
    }
}

/// Appends the draft to the config file (made if missing), after checking the result parses
/// and the name is free.
pub fn append(draft: &Draft) -> Result<PathBuf> {
    draft.check()?;
    let path = config::path();
    let existing = fs::read_to_string(&path).unwrap_or_default();
    if !existing.trim().is_empty() {
        let cfg: Config = toml::from_str(&existing).with_context(|| format!("cannot parse {}", path.display()))?;
        if cfg.sites.iter().any(|s| s.name == draft.name) {
            bail!("{} already has a site named {}", tilde(&path), draft.name);
        }
    }
    let header = if existing.is_empty() { "# hop: point a Herd site at any git worktree of its repo. `hop --help`.\n" } else { "" };
    let sep = if existing.is_empty() || existing.ends_with('\n') { "" } else { "\n" };
    let new = format!("{header}{existing}{sep}{}", draft.toml());
    toml::from_str::<Config>(&new).context("the new entry does not parse")?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(&path, new).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(path)
}
