//! `hop doctor` and `hop db`: what is linked, set up and isolated, and the databases
//! left behind by worktrees that are gone.

use crate::actions::paint;
use crate::config::{tilde, Config, Site};
use crate::{db, herd, trees};
use anyhow::{Context, Result};
use std::io::{IsTerminal, Write};

fn ok(s: &str) {
    println!("  {} {s}", paint("32", "✓"));
}
fn warn(s: &str) {
    println!("  {} {s}", paint("33", "!"));
}
fn bad(s: &str) {
    println!("  {} {s}", paint("31", "✗"));
}

pub fn ask(q: &str) -> bool {
    if !std::io::stdin().is_terminal() {
        println!("{q} (not a terminal: run with -y to do it)");
        return false;
    }
    print!("{q} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    let _ = std::io::stdin().read_line(&mut s);
    s.trim().eq_ignore_ascii_case("y") || s.trim().eq_ignore_ascii_case("yes")
}

pub fn run(cfg: &Config, sites: &[&Site], yes: bool) -> Result<()> {
    let mut problems = 0;
    for site in sites {
        println!("{}", paint("1", &site.name));
        let trees = match trees::list(site) {
            Ok(t) => t,
            Err(e) => {
                bad(&format!("{e:#}"));
                problems += 1;
                continue;
            }
        };
        let host = format!("{}.{}", site.name, cfg.tld);
        match herd::target(cfg, site) {
            None => {
                bad(&format!("{host} is not linked in Herd: link it once with `herd link {}` in the main tree", site.name));
                problems += 1;
            }
            Some(t) => match trees.iter().find(|tr| tr.app.as_deref().map(trees::canon) == Some(trees::canon(&t))) {
                Some(tr) => ok(&format!("{host} serves {} ({})", tr.label(), tr.branch_label())),
                None if !t.exists() => {
                    bad(&format!("{host} points at {}, which is gone: `hop {} main`", tilde(&t), site.name));
                    problems += 1;
                }
                None => warn(&format!("{host} serves {}, which is none of its worktrees", tilde(&t))),
            },
        }

        let infos = trees::infos(site, &trees);
        let unready: Vec<String> = trees
            .iter()
            .zip(&infos)
            .filter(|(_, i)| !i.missing().is_empty())
            .map(|(t, i)| format!("{} lacks {}", t.label(), i.missing().join(", ")))
            .collect();
        if unready.is_empty() {
            ok("every worktree is set up");
        } else {
            warn(&format!("{} not set up (`hop setup {} <tree>`):", unready.len(), site.name));
            for u in unready {
                println!("      {u}");
            }
        }
        let stale = trees::stale(site);
        if !stale.is_empty() {
            warn(&format!(
                "{} worktree entr{} whose folder is gone: `git -C {} worktree prune`",
                stale.len(),
                if stale.len() == 1 { "y" } else { "ies" },
                tilde(&site.repo_path())
            ));
        }
        problems += databases(site, &trees, yes);
    }

    if cfg.reload_fpm {
        println!("{}", paint("1", "Herd"));
        let fpm = herd::fpm(cfg);
        if fpm.is_empty() {
            warn("no running Herd PHP-FPM found: after a switch, PHP may serve the old tree for up to 120 s");
        } else {
            let v: Vec<String> = fpm.into_iter().map(|(v, _)| v).collect();
            ok(&format!("PHP-FPM {} running (reloaded after each switch)", v.join(", ")));
        }
    }
    if problems > 0 {
        println!("\n{problems} problem(s) left");
    }
    Ok(())
}

fn databases(site: &Site, trees: &[trees::Tree], yes: bool) -> usize {
    let Some(main) = trees.iter().find(|t| t.is_main) else { return 0 };
    let db = match db::Db::new(site, main) {
        Ok(Some(d)) => d,
        Ok(None) => return 0,
        Err(e) => {
            bad(&format!("database settings: {e:#}"));
            return 1;
        }
    };
    let conn = match db.connect() {
        Ok(c) => c,
        Err(e) => {
            bad(&format!("{e:#}"));
            return 1;
        }
    };
    let version = match conn.version() {
        Ok(v) => v,
        Err(e) => {
            bad(&format!("cannot reach the database server: {e:#}"));
            return 1;
        }
    };
    ok(&format!("MySQL {version}, {}", conn.describe()));
    if let Some(w) = db.port_warning() {
        warn(&w);
    }
    let scan = match db::scan(site, &db, &conn, trees) {
        Ok(s) => s,
        Err(e) => {
            bad(&format!("{e:#}"));
            return 1;
        }
    };
    let mut problems = 0;
    if !scan.exists(&db.main_name) {
        bad(&format!("the main database {} does not exist", db.main_name));
        problems += 1;
    }
    for t in trees.iter().filter(|t| !t.is_main) {
        match db.of(site, t) {
            Some(n) if n == db.main_name => {}
            Some(n) if scan.exists(&n) => ok(&format!("{} uses its own database {n}", t.label())),
            Some(n) => {
                bad(&format!(
                    "{} points at {n}, which does not exist: `hop isolate {} {}` or `hop share {} {}`",
                    t.label(),
                    site.name,
                    t.label(),
                    site.name,
                    t.label()
                ));
                problems += 1;
            }
            None => {}
        }
    }
    if scan.orphans.is_empty() {
        ok("no databases left by removed worktrees");
        return problems;
    }
    warn(&format!("{} database(s) of worktrees that are gone:", scan.orphans.len()));
    for (name, mb) in &scan.orphans {
        println!("      {name}  ({mb:.1} MB)");
    }
    if yes || ask("    Drop them?") {
        for (name, _) in &scan.orphans {
            match conn.drop_db(name) {
                Ok(()) => println!("    dropped {name}"),
                Err(e) => {
                    bad(&format!("{e:#}"));
                    problems += 1;
                }
            }
        }
    } else {
        problems += 1;
    }
    problems
}

/// `hop db`: which database each worktree uses.
pub fn print_db(site: &Site) -> Result<()> {
    let trees = trees::list(site)?;
    let main = trees.iter().find(|t| t.is_main).context("no main worktree")?;
    let Some(db) = db::Db::new(site, main)? else {
        println!("{}: no [site.db] in the hop config", site.name);
        return Ok(());
    };
    let conn = db.connect()?;
    let scan = db::scan(site, &db, &conn, &trees)?;
    println!("{}  main database {}", paint("1", &site.name), db.main_name);
    let w = trees.iter().map(|t| t.label().chars().count()).max().unwrap_or(0);
    for t in &trees {
        let state = match db.of(site, t) {
            None => paint("2", &format!("no {}", db.cfg.file)),
            Some(n) if n == db.main_name => paint("2", "main"),
            Some(n) if scan.exists(&n) => paint("36", &format!("{n} (own)")),
            Some(n) => paint("31", &format!("{n} (missing on the server)")),
        };
        println!("  {:<w$}  {state}", t.label());
    }
    for (n, mb) in &scan.orphans {
        println!("  {} {n} ({mb:.1} MB): its worktree is gone; `hop doctor` drops it", paint("33", "orphan"));
    }
    Ok(())
}
