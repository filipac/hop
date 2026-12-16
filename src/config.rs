use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::path::PathBuf;

pub const EXAMPLE: &str = r#"# ~/.config/hop/config.toml
[[site]]
name    = "shop"                         # the Herd site: Sites/shop, shop.test
repo    = "~/Code/shop"                  # any checkout of the repo; its worktrees are found with git
app     = ["."]                          # the folder Herd serves inside each worktree (first that exists)
url     = "https://shop-dev.example.com" # what `o` opens, e.g. your tunnel; default https://shop.test
aliases = ["s"]
copy    = [".env"]                       # gitignored files copied from the main tree
clone   = ["vendor", "node_modules"]     # APFS-cloned from the main tree when missing
install = ["composer install --no-interaction", "npm install --no-audit --no-fund --no-save"]
build   = ["npm run build"]
built   = "public/build/manifest.json"   # exists once the assets are built
"#;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Herd's linked-sites folder: one symlink per site, named after it.
    #[serde(default = "default_sites")]
    pub herd_sites: String,
    /// Herd's PID folder (fpm-*.pid), for the PHP-FPM reload after a switch.
    #[serde(default = "default_pids")]
    pub herd_pids: String,
    /// Reload PHP-FPM after a switch. PHP caches where the site link points for up to
    /// 120 s (realpath cache), so without it the old tree keeps answering for a while.
    #[serde(default = "yes")]
    pub reload_fpm: bool,
    #[serde(default = "default_tld")]
    pub tld: String,
    /// The git client `f` / `hop fork` opens a worktree in (`open -a <git_app> <worktree>`).
    #[serde(default = "default_git_app")]
    pub git_app: String,
    #[serde(rename = "site", default)]
    pub sites: Vec<Site>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Site {
    pub name: String,
    pub repo: String,
    #[serde(default = "dot")]
    pub app: Vec<String>,
    pub url: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub copy: Vec<String>,
    #[serde(default)]
    pub clone: Vec<String>,
    #[serde(default)]
    pub install: Vec<String>,
    #[serde(default)]
    pub build: Vec<String>,
    pub built: Option<String>,
    /// Per-tree databases (`hop isolate`). Leave out to keep every tree on the main database.
    pub db: Option<DbConfig>,
    /// The command `hop new` runs to make a worktree; {repo}, {branch}, {path} and {base}
    /// are filled in, shell-quoted. hop then finds the worktree by its branch.
    #[serde(default = "default_new")]
    pub new: String,
    /// The command `hop rm` / `x` runs to remove a worktree; {repo}, {path}, {branch} are filled
    /// in, and {force} becomes --force when the tree has uncommitted changes you agreed to lose.
    #[serde(default = "default_remove")]
    pub remove: String,
    /// The command `hop new` / `clone` runs when the branch already exists locally:
    /// a worktree that checks it out ({repo}, {branch}, {path}).
    #[serde(default = "default_checkout")]
    pub checkout: String,
    /// The command that deletes a branch, when you remove its worktree and ask for that.
    #[serde(default = "default_delete_branch")]
    pub delete_branch: String,
    /// Where `hop new` puts a worktree ({slug}: the branch as a folder name).
    /// Default: next to the repo, `<repo folder>-{slug}`.
    pub worktrees: Option<String>,
    /// What new branches start from. Default: origin's default branch.
    pub base: Option<String>,
}

fn default_checkout() -> String {
    "git worktree add {path} {branch}".into()
}

fn default_delete_branch() -> String {
    "git branch -D {branch}".into()
}

fn default_remove() -> String {
    "git worktree remove {force} {path}".into()
}

fn default_new() -> String {
    "git worktree add --no-track -b {branch} {path} {base}".into()
}

/// Where a site keeps its database settings, read from the main tree and written to a tree.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbConfig {
    /// Only "mysql" (MySQL / MariaDB, as DBngin runs them) for now.
    #[serde(default = "default_driver")]
    pub driver: String,
    /// The file inside the app folder: dotenv (`KEY=value`, the last one wins) or, for a
    /// `.php` file, PHP constants (`define('KEY', 'value')`, the first one wins).
    #[serde(default = "default_db_file")]
    pub file: String,
    #[serde(default = "k_name")]
    pub name: String,
    #[serde(default = "k_host")]
    pub host: String,
    #[serde(default = "k_port")]
    pub port: String,
    #[serde(default = "k_user")]
    pub user: String,
    #[serde(default = "k_pass")]
    pub pass: String,
    /// The port when the config file sets none (default 3306). Set it when the app's own
    /// code defaults to another one.
    pub default_port: Option<u16>,
    /// Folder with the mysql and mysqldump clients. Default: the one next to the mysqld
    /// listening on the port (DBngin), else PATH.
    pub bin: Option<String>,
}

impl DbConfig {
    pub fn port_fallback(&self) -> u16 {
        self.default_port.unwrap_or(3306)
    }
}

fn default_driver() -> String {
    "mysql".into()
}
fn default_db_file() -> String {
    ".env".into()
}
fn k_name() -> String {
    "DB_DATABASE".into()
}
fn k_host() -> String {
    "DB_HOST".into()
}
fn k_port() -> String {
    "DB_PORT".into()
}
fn k_user() -> String {
    "DB_USERNAME".into()
}
fn k_pass() -> String {
    "DB_PASSWORD".into()
}

fn default_sites() -> String {
    "~/Library/Application Support/Herd/config/valet/Sites".into()
}
fn default_pids() -> String {
    "~/Library/Application Support/Herd/.pid".into()
}
fn default_tld() -> String {
    "test".into()
}
fn default_git_app() -> String {
    "Fork".into()
}
fn yes() -> bool {
    true
}
fn dot() -> Vec<String> {
    vec![".".into()]
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
}

pub fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if p == "~" => home(),
        None => PathBuf::from(p),
    }
}

/// `/Users/x/Code/a` -> `~/Code/a`, for display.
pub fn tilde(p: &std::path::Path) -> String {
    let h = home();
    match p.strip_prefix(&h) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

pub fn path() -> PathBuf {
    match std::env::var("HOP_CONFIG") {
        Ok(p) if !p.is_empty() => expand(&p),
        _ => home().join(".config/hop/config.toml"),
    }
}

impl Config {
    pub fn load() -> Result<Config> {
        let p = path();
        let text = std::fs::read_to_string(&p).with_context(|| {
            format!("cannot read {}. Create it, for example:\n\n{EXAMPLE}", p.display())
        })?;
        let cfg: Config =
            toml::from_str(&text).with_context(|| format!("cannot parse {}", p.display()))?;
        if cfg.sites.is_empty() {
            bail!("{} has no [[site]] entries", p.display());
        }
        Ok(cfg)
    }

    /// The config, or the defaults with no sites when the file does not exist yet.
    pub fn load_or_default() -> Result<Config> {
        if path().exists() {
            let p = path();
            let text = std::fs::read_to_string(&p)?;
            return toml::from_str(&text).with_context(|| format!("cannot parse {}", p.display()));
        }
        Ok(toml::from_str("")?)
    }

    /// A site by name, alias or unique name prefix.
    pub fn site(&self, q: &str) -> Result<&Site> {
        let q = q.to_lowercase();
        if let Some(s) = self
            .sites
            .iter()
            .find(|s| s.name.to_lowercase() == q || s.aliases.iter().any(|a| a.to_lowercase() == q))
        {
            return Ok(s);
        }
        let hits: Vec<&Site> =
            self.sites.iter().filter(|s| s.name.to_lowercase().starts_with(&q)).collect();
        match hits.as_slice() {
            [one] => Ok(one),
            [] => bail!("no site '{q}' (sites: {})", self.names()),
            _ => bail!("'{q}' matches several sites: {}", self.names()),
        }
    }

    pub fn names(&self) -> String {
        self.sites.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")
    }
}

impl Site {
    pub fn repo_path(&self) -> PathBuf {
        expand(&self.repo)
    }
    pub fn local_url(&self, tld: &str) -> String {
        format!("https://{}.{}", self.name, tld)
    }
    pub fn open_url(&self, tld: &str) -> String {
        self.url.clone().unwrap_or_else(|| self.local_url(tld))
    }
}
