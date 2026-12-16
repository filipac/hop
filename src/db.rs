//! Per-worktree databases. Isolating a tree copies the main tree's database into
//! `<main>__hop_<tree>` on the same server, with the same user, and points only that
//! tree's config at it. A `__hop_` database that no worktree uses any more is an orphan.

use crate::config::{expand, tilde, DbConfig, Site};
use crate::trees::Tree;
use anyhow::{bail, Context, Result};
use regex::Regex;
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

pub const MARK: &str = "__hop_";

// ---------------------------------------------------------------- config files

fn is_php(file: &Path) -> bool {
    file.extension().is_some_and(|e| e == "php")
}

/// A value from a dotenv file (the last assignment wins, as in phpdotenv and Symfony Dotenv)
/// or a PHP file (the first `define('KEY', …)`).
pub fn read_key(file: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(file).ok()?;
    if is_php(file) {
        let (start, end) = php_value_span(&text, key)?;
        let raw = &text[start..end];
        Some(raw.trim_matches(|c| c == '\'' || c == '"').to_string())
    } else {
        let (start, end) = dotenv_value_span(&text, key)?;
        Some(unquote(&text[start..end]))
    }
}

/// Sets the value in place (keeping the quotes the file uses); in a dotenv file without
/// the key, appends it.
pub fn write_key(file: &Path, key: &str, value: &str) -> Result<()> {
    let text = fs::read_to_string(file).with_context(|| format!("cannot read {}", tilde(file)))?;
    let new = if is_php(file) {
        let (start, end) = php_value_span(&text, key)
            .with_context(|| format!("no define('{key}', …) in {}", tilde(file)))?;
        let q = match text[start..].chars().next() {
            Some(c @ ('\'' | '"')) => c.to_string(),
            _ => "'".into(),
        };
        format!("{}{q}{value}{q}{}", &text[..start], &text[end..])
    } else {
        match dotenv_value_span(&text, key) {
            Some((start, end)) => {
                let old = &text[start..end];
                let q = match old.chars().next() {
                    Some(c @ ('\'' | '"')) => c.to_string(),
                    _ => String::new(),
                };
                format!("{}{q}{value}{q}{}", &text[..start], &text[end..])
            }
            None => {
                let sep = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
                format!("{text}{sep}{key}={value}\n")
            }
        }
    };
    fs::write(file, new).with_context(|| format!("cannot write {}", tilde(file)))
}

/// Byte range of the value (quotes included) of the last `KEY=` line.
fn dotenv_value_span(text: &str, key: &str) -> Option<(usize, usize)> {
    let re = Regex::new(&format!(r"(?m)^[ \t]*(?:export[ \t]+)?{}[ \t]*=[ \t]*(.*?)[ \t]*$", regex::escape(key))).ok()?;
    let m = re.captures_iter(text).last()?.get(1)?;
    let v = m.as_str();
    // Unquoted values end at an inline comment.
    let end = match v.chars().next() {
        Some('\'' | '"') => m.end(),
        _ => v.find(" #").map(|i| m.start() + i).unwrap_or(m.end()),
    };
    Some((m.start(), end))
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    for q in ['\'', '"'] {
        if v.len() >= 2 && v.starts_with(q) && v.ends_with(q) {
            return v[1..v.len() - 1].to_string();
        }
    }
    v.to_string()
}

/// Byte range of the value (quotes included) of the first `define('KEY', value)`.
fn php_value_span(text: &str, key: &str) -> Option<(usize, usize)> {
    let re = Regex::new(&format!(r#"define\(\s*['"]{}['"]\s*,\s*"#, regex::escape(key))).ok()?;
    let start = re.find(text)?.end();
    let rest = &text[start..];
    let first = rest.chars().next()?;
    let len = if first == '\'' || first == '"' {
        let mut escaped = false;
        let mut end = None;
        for (i, c) in rest.char_indices().skip(1) {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == first {
                end = Some(i + 1);
                break;
            }
        }
        end?
    } else {
        rest.find([')', ',']).map(|i| rest[..i].trim_end().len())?
    };
    Some((start, start + len))
}

// ---------------------------------------------------------------- server

pub struct Conn {
    host: String,
    port: u16,
    user: String,
    pass: String,
    pub bin: PathBuf,
}

/// A private option file for the mysql clients, so the password is not on the command line.
struct Secret(PathBuf);

impl Secret {
    fn new(c: &Conn) -> Result<Secret> {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!("hop-{}-{nanos}.cnf", std::process::id()));
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        write!(
            f,
            "[client]\nuser=\"{}\"\npassword=\"{}\"\nhost=\"{}\"\nport={}\nprotocol=TCP\n",
            esc(&c.user),
            esc(&c.pass),
            esc(&c.host),
            c.port
        )?;
        Ok(Secret(path))
    }
    fn arg(&self) -> String {
        format!("--defaults-extra-file={}", self.0.display())
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn ident(name: &str) -> Result<String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '-') {
        bail!("refusing an unusual database name: {name:?}");
    }
    Ok(format!("`{name}`"))
}

impl Conn {
    pub fn describe(&self) -> String {
        format!("{}@{}:{} (clients in {})", self.user, self.host, self.port, tilde(&self.bin))
    }

    fn mysql(&self) -> Command {
        Command::new(self.bin.join("mysql"))
    }

    pub fn query(&self, sql: &str) -> Result<String> {
        let s = Secret::new(self)?;
        let out = self.mysql().arg(s.arg()).args(["-N", "-B", "-e", sql]).output().context("cannot run mysql")?;
        if !out.status.success() {
            bail!("mysql: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn version(&self) -> Result<String> {
        Ok(self.query("SELECT VERSION()")?.trim().to_string())
    }

    pub fn databases(&self) -> Result<Vec<String>> {
        Ok(self.query("SHOW DATABASES")?.lines().map(str::to_string).collect())
    }

    /// Sizes in MB, by database.
    pub fn sizes(&self, names: &[String]) -> Result<Vec<(String, f64)>> {
        if names.is_empty() {
            return Ok(vec![]);
        }
        let list = names.iter().map(|n| format!("'{}'", n.replace('\'', ""))).collect::<Vec<_>>().join(",");
        let out = self.query(&format!(
            "SELECT schema_name, COALESCE(SUM(data_length + index_length), 0) / 1048576 \
             FROM information_schema.schemata s LEFT JOIN information_schema.tables t ON t.table_schema = s.schema_name \
             WHERE schema_name IN ({list}) GROUP BY schema_name"
        ))?;
        Ok(out
            .lines()
            .filter_map(|l| {
                let (n, mb) = l.split_once('\t')?;
                Some((n.to_string(), mb.parse().unwrap_or(0.0)))
            })
            .collect())
    }

    /// Drops a database hop created. Anything without the `__hop_` mark is refused.
    pub fn drop_db(&self, name: &str) -> Result<()> {
        if !name.contains(MARK) {
            bail!("refusing to drop {name}: hop only drops databases it created ({MARK})");
        }
        self.query(&format!("DROP DATABASE IF EXISTS {}", ident(name)?))?;
        Ok(())
    }

    /// Creates `to` with `from`'s character set, then streams mysqldump into it.
    pub fn copy(&self, from: &str, to: &str) -> Result<u64> {
        let cs = self.query(&format!(
            "SELECT default_character_set_name, default_collation_name FROM information_schema.schemata WHERE schema_name = '{}'",
            from.replace('\'', "")
        ))?;
        let (charset, collation) = cs.trim().split_once('\t').with_context(|| format!("no database {from}"))?;
        self.query(&format!(
            "CREATE DATABASE {} CHARACTER SET {charset} COLLATE {collation}",
            ident(to)?
        ))?;
        let res = self.stream(from, to);
        if res.is_err() {
            let _ = self.drop_db(to);
        }
        res
    }

    fn stream(&self, from: &str, to: &str) -> Result<u64> {
        let s = Secret::new(self)?;
        let mut dump = Command::new(self.bin.join("mysqldump"))
            .arg(s.arg())
            .args([
                "--single-transaction",
                "--quick",
                "--routines",
                "--triggers",
                "--events",
                "--hex-blob",
                "--no-tablespaces",
                "--set-gtid-purged=OFF",
            ])
            .arg(from)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("cannot run mysqldump")?;
        let mut load = self
            .mysql()
            .arg(s.arg())
            .arg(to)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("cannot run mysql")?;
        let (mut src, mut dst) = (dump.stdout.take().unwrap(), load.stdin.take().unwrap());
        let (mut total, mut buf, mut shown, started) = (0u64, vec![0u8; 1 << 16], Instant::now(), Instant::now());
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n]).context("mysql stopped reading the dump")?;
            total += n as u64;
            if shown.elapsed().as_millis() > 300 {
                eprint!("\r  copied {:.1} MB", total as f64 / 1048576.0);
                shown = Instant::now();
            }
        }
        drop(dst);
        let (d, l) = (dump.wait_with_output()?, load.wait_with_output()?);
        if !d.status.success() {
            bail!("mysqldump: {}", String::from_utf8_lossy(&d.stderr).trim());
        }
        if !l.status.success() {
            bail!("mysql: {}", String::from_utf8_lossy(&l.stderr).trim());
        }
        eprintln!("\r  copied {:.1} MB in {:.1} s", total as f64 / 1048576.0, started.elapsed().as_secs_f64());
        Ok(total)
    }
}

/// Ports of the MySQL / MariaDB servers running here (DBngin starts one per service).
pub fn mysql_ports() -> Vec<u16> {
    let Ok(out) = Command::new("ps").args(["-axo", "command="]).output() else { return vec![] };
    let mut ports: Vec<u16> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            let exe = l.split_whitespace().next().unwrap_or_default();
            exe.ends_with("/mysqld") || exe.ends_with("/mariadbd")
        })
        .filter_map(|l| l.split_whitespace().find_map(|a| a.strip_prefix("--port=")?.parse().ok()))
        .collect();
    ports.sort();
    ports.dedup();
    ports
}

/// The folder with the mysql clients: configured, else next to the mysqld on that port
/// (DBngin runs one per version), else PATH, else the newest DBngin MySQL.
fn find_bin(db: &DbConfig, port: u16) -> Result<PathBuf> {
    if let Some(b) = &db.bin {
        return Ok(expand(b));
    }
    if let Ok(out) = Command::new("ps").args(["-axo", "command="]).output() {
        let flag = format!("--port={port}");
        for l in String::from_utf8_lossy(&out.stdout).lines() {
            let exe = l.split_whitespace().next().unwrap_or_default();
            if (exe.ends_with("/mysqld") || exe.ends_with("/mariadbd")) && l.split_whitespace().any(|a| a == flag) {
                let bin = Path::new(exe).parent().unwrap_or(Path::new("/")).to_path_buf();
                if bin.join("mysql").is_file() && bin.join("mysqldump").is_file() {
                    return Ok(bin);
                }
            }
        }
    }
    if let Ok(out) = Command::new("sh").args(["-c", "command -v mysqldump"]).output() {
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !p.is_empty() {
            return Ok(Path::new(&p).parent().unwrap().to_path_buf());
        }
    }
    let mut dbngin: Vec<PathBuf> = fs::read_dir("/Users/Shared/DBngin/mysql")
        .map(|rd| rd.flatten().map(|e| e.path().join("bin")).filter(|b| b.join("mysqldump").is_file()).collect())
        .unwrap_or_default();
    dbngin.sort();
    dbngin.pop().context("no mysql/mysqldump found: set bin in [site.db]")
}

// ---------------------------------------------------------------- per site

/// The site's database settings, resolved against its main tree.
pub struct Db<'a> {
    pub cfg: &'a DbConfig,
    pub main_name: String,
    main_file: PathBuf,
}

impl<'a> Db<'a> {
    pub fn new(site: &'a Site, main: &Tree) -> Result<Option<Db<'a>>> {
        let Some(cfg) = &site.db else { return Ok(None) };
        if cfg.driver != "mysql" {
            bail!("db driver {:?} is not supported yet (only mysql)", cfg.driver);
        }
        let main_file = main.app(site)?.join(&cfg.file);
        let main_name = read_key(&main_file, &cfg.name)
            .with_context(|| format!("no {} in {}", cfg.name, tilde(&main_file)))?;
        Ok(Some(Db { cfg, main_name, main_file }))
    }

    pub fn connect(&self) -> Result<Conn> {
        let get = |k: &str| read_key(&self.main_file, k);
        let port = get(&self.cfg.port).and_then(|p| p.parse().ok()).unwrap_or(self.cfg.port_fallback());
        Ok(Conn {
            host: get(&self.cfg.host).unwrap_or_else(|| "127.0.0.1".into()),
            port,
            user: get(&self.cfg.user).unwrap_or_else(|| "root".into()),
            pass: get(&self.cfg.pass).unwrap_or_default(),
            bin: find_bin(self.cfg, port)?,
        })
    }

    /// A warning when the app's config sets no port and more than one MySQL server runs:
    /// hop then guesses default_port, and the app's own code may default to another one.
    pub fn port_warning(&self) -> Option<String> {
        if self.cfg.default_port.is_some() || read_key(&self.main_file, &self.cfg.port).is_some() {
            return None;
        }
        let ports = mysql_ports();
        if ports.len() < 2 {
            return None;
        }
        let others: Vec<String> = ports.iter().filter(|p| **p != self.cfg.port_fallback()).map(|p| p.to_string()).collect();
        Some(format!(
            "{} sets no {}, so hop uses default_port {}; MySQL also runs on {}. If the app connects to another port, set default_port in [site.db].",
            self.cfg.file,
            self.cfg.port,
            self.cfg.port_fallback(),
            others.join(", ")
        ))
    }

    pub fn file(&self, site: &Site, tree: &Tree) -> Result<PathBuf> {
        Ok(tree.app(site)?.join(&self.cfg.file))
    }

    /// The database the tree's config points at (None: no config file yet).
    pub fn of(&self, site: &Site, tree: &Tree) -> Option<String> {
        read_key(&self.file(site, tree).ok()?, &self.cfg.name)
    }

    /// `<main>__hop_<tree folder>`, at most 64 characters (MySQL's limit).
    pub fn fork_name(&self, tree: &Tree) -> String {
        let mut slug = String::new();
        for c in tree.label().to_lowercase().chars() {
            let c = if c.is_ascii_alphanumeric() { c } else { '_' };
            if !(c == '_' && slug.ends_with('_')) {
                slug.push(c);
            }
        }
        let slug = slug.trim_matches('_');
        let name = format!("{}{MARK}{slug}", self.main_name);
        if name.len() <= 64 {
            return name;
        }
        let hash = tree.root.to_string_lossy().bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
        let keep = 64usize.saturating_sub(self.main_name.len() + MARK.len() + 7);
        format!("{}{MARK}{}_{:06x}", self.main_name, &slug[..keep.min(slug.len())], hash & 0xffffff)
    }

    pub fn is_fork(&self, name: &str) -> bool {
        name.starts_with(&format!("{}{MARK}", self.main_name))
    }
}

/// What the server holds for a site.
pub struct Scan {
    pub server: Vec<String>,
    /// `__hop_` databases of this site that no worktree uses or would use, with their size.
    pub orphans: Vec<(String, f64)>,
}

impl Scan {
    pub fn exists(&self, name: &str) -> bool {
        self.server.iter().any(|d| d == name)
    }
}

pub fn scan(site: &Site, db: &Db, conn: &Conn, trees: &[Tree]) -> Result<Scan> {
    let server = conn.databases()?;
    let used: HashSet<String> = trees
        .iter()
        .flat_map(|t| [db.of(site, t), Some(db.fork_name(t))])
        .flatten()
        .collect();
    let orphans: Vec<String> =
        server.iter().filter(|d| db.is_fork(d) && !used.contains(*d)).cloned().collect();
    let mut sized = conn.sizes(&orphans)?;
    for o in &orphans {
        if !sized.iter().any(|(n, _)| n == o) {
            sized.push((o.clone(), 0.0));
        }
    }
    sized.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Scan { server, orphans: sized })
}

/// Copies the main database into the tree's own and points the tree's config at it.
/// `refresh` copies main again over an existing one.
pub fn isolate(site: &Site, main: &Tree, tree: &Tree, refresh: bool) -> Result<String> {
    if tree.is_main {
        bail!("{} is the main tree; it keeps the main database", tree.label());
    }
    let db = Db::new(site, main)?.with_context(|| format!("no [site.db] for {} in the hop config", site.name))?;
    let file = db.file(site, tree)?;
    if !file.exists() {
        crate::actions::copy_one(&db.cfg.file, main.app(site)?, tree.app(site)?)?;
        println!("  {} copied from the main tree", db.cfg.file);
    }
    let conn = db.connect()?;
    let name = db.fork_name(tree);
    let current = db.of(site, tree);
    if conn.databases()?.contains(&name) {
        if !refresh {
            if current.as_deref() == Some(name.as_str()) {
                bail!("{} already has its own database {name} (`hop isolate --refresh`, or i in the TUI, copies main again)", tree.label());
            }
            bail!("{name} already exists; `hop isolate --refresh` replaces it with a fresh copy of {}", db.main_name);
        }
        conn.drop_db(&name)?;
    }
    if let Some(w) = db.port_warning() {
        println!("  ! {w}");
    }
    println!("  copying {} into {name} ({})", db.main_name, conn.describe());
    conn.copy(&db.main_name, &name)?;
    write_key(&file, &db.cfg.name, &name)?;
    println!("  {} now uses {name} ({} in {})", tree.label(), db.cfg.name, db.cfg.file);
    Ok(name)
}

/// Points the tree back at the main database; drops its own unless `keep`. Returns the dropped one.
pub fn share(site: &Site, main: &Tree, tree: &Tree, keep: bool) -> Result<Option<String>> {
    let db = Db::new(site, main)?.with_context(|| format!("no [site.db] for {} in the hop config", site.name))?;
    let file = db.file(site, tree)?;
    let current = db.of(site, tree).with_context(|| format!("no {} in {}", db.cfg.name, tilde(&file)))?;
    if current == db.main_name {
        bail!("{} already uses the main database {}", tree.label(), db.main_name);
    }
    write_key(&file, &db.cfg.name, &db.main_name)?;
    if keep || !db.is_fork(&current) {
        return Ok(None);
    }
    db.connect()?.drop_db(&current)?;
    Ok(Some(current))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str, text: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hop-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        fs::write(&p, text).unwrap();
        p
    }

    #[test]
    fn dotenv_last_wins_and_keeps_quotes() {
        let p = tmp("a.env", "DB_NAME=one\nDB_USER='app'\n# DB_NAME=commented\nexport DB_NAME=\"two\"  \nX=1 # c\n");
        assert_eq!(read_key(&p, "DB_NAME").as_deref(), Some("two"));
        assert_eq!(read_key(&p, "DB_USER").as_deref(), Some("app"));
        assert_eq!(read_key(&p, "X").as_deref(), Some("1"));
        write_key(&p, "DB_NAME", "three").unwrap();
        let t = fs::read_to_string(&p).unwrap();
        assert!(t.contains("DB_NAME=one\n") && t.contains("export DB_NAME=\"three\""), "{t}");
        write_key(&p, "NEW", "v").unwrap();
        assert_eq!(read_key(&p, "NEW").as_deref(), Some("v"));
    }

    #[test]
    fn php_first_define_wins() {
        let p = tmp(
            "c.php",
            "<?php\nif (!$x) {\n    define('DB_NAME', 'shop');\n    define('DB_PORT', 3306);\n} else {\n    define(\"DB_NAME\", \"prod\");\n}\n",
        );
        assert_eq!(read_key(&p, "DB_NAME").as_deref(), Some("shop"));
        assert_eq!(read_key(&p, "DB_PORT").as_deref(), Some("3306"));
        write_key(&p, "DB_NAME", "shop__hop_x").unwrap();
        let t = fs::read_to_string(&p).unwrap();
        assert!(t.contains("define('DB_NAME', 'shop__hop_x');") && t.contains("define(\"DB_NAME\", \"prod\")"), "{t}");
        assert!(write_key(&p, "MISSING", "x").is_err());
    }
}
