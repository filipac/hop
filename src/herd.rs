//! Herd serves a linked site from the symlink `Sites/<name>`, and its router (valet's
//! server.php) resolves that link on every request. Re-pointing the link is the whole switch;
//! the only cache in the way is PHP's realpath cache, which a graceful PHP-FPM reload clears.

use crate::config::{expand, tilde, Config, Site};
use crate::trees::canon;
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn link(cfg: &Config, site: &Site) -> PathBuf {
    expand(&cfg.herd_sites).join(&site.name)
}

/// Where the site's link points now.
pub fn target(cfg: &Config, site: &Site) -> Option<PathBuf> {
    fs::read_link(link(cfg, site)).ok()
}

pub fn serves(cfg: &Config, site: &Site, app: &Path) -> bool {
    target(cfg, site).is_some_and(|t| canon(&t) == canon(app))
}

/// Atomically re-points `Sites/<name>` at `app` (a new link renamed over the old one).
pub fn point(cfg: &Config, site: &Site, app: &Path) -> Result<()> {
    let link = link(cfg, site);
    if let Ok(meta) = fs::symlink_metadata(&link) {
        if !meta.file_type().is_symlink() {
            bail!("{} is a real folder, not a link; hop only re-points links", tilde(&link));
        }
    }
    if !app.is_dir() {
        bail!("{} is not a folder", tilde(app));
    }
    let dir = link.parent().context("site link has no parent folder")?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.hop-{}", site.name, std::process::id()));
    let _ = fs::remove_file(&tmp);
    std::os::unix::fs::symlink(app, &tmp)
        .with_context(|| format!("cannot create a link in {}", tilde(dir)))?;
    if let Err(e) = fs::rename(&tmp, &link) {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("cannot replace {}", tilde(&link)));
    }
    Ok(())
}

/// Herd's running PHP-FPM masters, as (PHP version, PID): found through Herd's PID files
/// and checked against `ps`, so a stale PID never points at another process.
pub fn fpm(cfg: &Config) -> Vec<(String, i32)> {
    let dir = expand(&cfg.herd_pids);
    let Ok(entries) = fs::read_dir(&dir) else { return vec![] };
    let masters = fpm_masters();
    let mut files: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    files.sort();
    files
        .iter()
        .filter_map(|f| {
            let name = f.file_name()?.to_string_lossy().into_owned();
            let ver = name.strip_prefix("fpm-")?.strip_suffix(".pid")?.replace('_', ".");
            let pid = fs::read_to_string(f).ok()?.trim().parse::<i32>().ok()?;
            masters.contains(&pid).then_some((ver, pid))
        })
        .collect()
}

/// Sends SIGUSR2 (graceful reload) to every running Herd PHP-FPM master. Returns the
/// PHP versions reloaded.
pub fn reload_fpm(cfg: &Config) -> Vec<String> {
    fpm(cfg)
        .into_iter()
        .filter(|(_, pid)| unsafe { libc::kill(*pid, libc::SIGUSR2) } == 0)
        .map(|(v, _)| v)
        .collect()
}

fn fpm_masters() -> Vec<i32> {
    let Ok(out) = Command::new("ps").args(["-axo", "pid=,command="]).output() else {
        return vec![];
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let (pid, cmd) = l.split_once(' ')?;
            cmd.trim_start().starts_with("php-fpm: master").then(|| pid.parse().ok()).flatten()
        })
        .collect()
}
