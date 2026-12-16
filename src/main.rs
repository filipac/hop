mod actions;
mod config;
mod herd;
mod trees;
mod tui;

use anyhow::{bail, Context, Result};
use config::{tilde, Config, Site};
use trees::Tree;

const HELP: &str = "\
hop: point a Herd site at any git worktree of its repo

  hop                       interactive picker (TUI)
  hop <site> <tree>         serve <site> from <tree>: part of its folder or branch name,
                            `main`, or a path. `-s` sets the tree up first
  hop .                     serve the current worktree (run it inside one)
  hop <site>                list the site's worktrees
  hop ls                    list every site

  hop setup [site] [tree]   copy config, clone + install dependencies, build assets
  hop env   [site] [tree]   copy the gitignored config (.env…) from the main tree
  hop deps  [site] [tree]   clone vendor/node_modules from the main tree, then install
  hop build [site] [tree]   build assets
  hop shell [site] [tree]   open a shell in the tree's app folder
  hop fork  [site] [tree]   open the worktree in your git client (git_app, default Fork)
  hop path  [site] [tree]   print the folder the site serves (or the tree's)
  hop open  [site]          open the site's url

  Without a tree, helpers use the worktree you are in, else the one the site serves.
  Config: ~/.config/hop/config.toml (or $HOP_CONFIG). `hop config` prints its path.
";

fn main() {
    if let Err(e) = run() {
        eprintln!("hop: {e:#}");
        std::process::exit(1);
    }
}

fn take(args: &mut Vec<String>, names: &[&str]) -> bool {
    let before = args.len();
    args.retain(|a| !names.contains(&a.as_str()));
    args.len() != before
}

fn run() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if take(&mut args, &["-h", "--help", "help"]) {
        print!("{HELP}");
        return Ok(());
    }
    if take(&mut args, &["-V", "--version"]) {
        println!("hop {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let setup_first = take(&mut args, &["-s", "--setup"]);
    if let Some(bad) = args.iter().find(|a| a.starts_with('-')) {
        bail!("unknown option {bad}; see hop --help");
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    if a == ["config"] {
        println!("{}", config::path().display());
        return Ok(());
    }

    let cfg = Config::load()?;
    match a.as_slice() {
        [] => tui::run(cfg),
        ["ls" | "status"] => {
            for s in &cfg.sites {
                print_site(&cfg, s)?;
            }
            Ok(())
        }
        ["." | "here"] => {
            let (site, trees, i) = here(&cfg)?;
            switch_cli(&cfg, site, &trees, i, setup_first)
        }
        [cmd @ ("setup" | "env" | "deps" | "build" | "shell" | "fork" | "path" | "open"), rest @ ..] => {
            helper(&cfg, cmd, rest)
        }
        [site] => print_site(&cfg, cfg.site(site)?),
        [site, tree] => {
            let site = cfg.site(site)?;
            let trees = trees::list(site)?;
            let i = index(&trees, trees::find(site, &trees, tree)?);
            switch_cli(&cfg, site, &trees, i, setup_first)
        }
        _ => bail!("too many arguments; see hop --help"),
    }
}

pub struct Switched {
    pub already: bool,
    pub reloaded: Vec<String>,
}

/// Points the site at the tree and reloads PHP-FPM.
pub fn switch(cfg: &Config, site: &Site, tree: &Tree) -> Result<Switched> {
    let app = tree.app(site)?;
    if herd::serves(cfg, site, app) {
        return Ok(Switched { already: true, reloaded: vec![] });
    }
    herd::point(cfg, site, app)?;
    let reloaded = if cfg.reload_fpm { herd::reload_fpm(cfg) } else { vec![] };
    Ok(Switched { already: false, reloaded })
}

pub fn describe(cfg: &Config, site: &Site, tree: &Tree, sw: &Switched) -> String {
    let host = format!("{}.{}", site.name, cfg.tld);
    if sw.already {
        return format!("{host} already serves {} ({})", tree.label(), tree.branch_label());
    }
    let mut s = format!("{host} → {} ({})", tree.label(), tree.branch_label());
    if !sw.reloaded.is_empty() {
        s += &format!("  ·  PHP-FPM {} reloaded", sw.reloaded.join(", "));
    }
    s
}

fn switch_cli(cfg: &Config, site: &Site, trees: &[Tree], i: usize, setup_first: bool) -> Result<()> {
    let tree = &trees[i];
    if setup_first {
        actions::setup(site, main_tree(trees)?, tree)?;
    }
    let sw = switch(cfg, site, tree)?;
    println!("{}", describe(cfg, site, tree, &sw));
    let missing = trees::info(site, tree).missing();
    if !missing.is_empty() {
        eprintln!(
            "  {} lacks {}: run `hop setup {} {}`",
            tree.label(),
            missing.join(", "),
            site.name,
            tree.label()
        );
    }
    Ok(())
}

fn index(trees: &[Tree], t: &Tree) -> usize {
    trees.iter().position(|x| x.root == t.root).unwrap_or(0)
}

fn main_tree(trees: &[Tree]) -> Result<&Tree> {
    trees.iter().find(|t| t.is_main).context("the repo has no main worktree")
}

/// The site and worktree the current folder belongs to.
fn here(cfg: &Config) -> Result<(&Site, Vec<Tree>, usize)> {
    let cwd = std::env::current_dir()?;
    for site in &cfg.sites {
        let Ok(trees) = trees::list(site) else { continue };
        if let Some(t) = trees::containing(&trees, &cwd) {
            let i = index(&trees, t);
            return Ok((site, trees, i));
        }
    }
    bail!("{} is not inside a worktree of {}; name the site", tilde(&cwd), cfg.names())
}

/// Site and tree for a helper: named, else the current worktree, else the one being served.
fn pick<'a>(cfg: &'a Config, rest: &[&str]) -> Result<(&'a Site, Vec<Tree>, usize)> {
    match rest {
        [] => here(cfg),
        [site, tree] => {
            let site = cfg.site(site)?;
            let trees = trees::list(site)?;
            let i = index(&trees, trees::find(site, &trees, tree)?);
            Ok((site, trees, i))
        }
        [site] => {
            let site = cfg.site(site)?;
            let trees = trees::list(site)?;
            let cwd = std::env::current_dir()?;
            if let Some(t) = trees::containing(&trees, &cwd) {
                let i = index(&trees, t);
                return Ok((site, trees, i));
            }
            let target = herd::target(cfg, site).map(|t| trees::canon(&t));
            let served = trees
                .iter()
                .position(|t| t.app.as_deref().map(trees::canon) == target)
                .with_context(|| format!("{} serves none of its worktrees; name one", site.name))?;
            Ok((site, trees, served))
        }
        _ => bail!("too many arguments; see hop --help"),
    }
}

fn helper(cfg: &Config, cmd: &str, rest: &[&str]) -> Result<()> {
    if cmd == "open" {
        let site = match rest {
            [] => match here(cfg) {
                Ok((s, _, _)) => s,
                Err(_) if cfg.sites.len() == 1 => &cfg.sites[0],
                Err(e) => return Err(e),
            },
            [s] => cfg.site(s)?,
            _ => bail!("usage: hop open [site]"),
        };
        return actions::open(&site.open_url(&cfg.tld));
    }
    if cmd == "path" && rest.len() == 1 {
        let site = cfg.site(rest[0])?;
        let t = herd::target(cfg, site).with_context(|| format!("{} is not linked in Herd", site.name))?;
        println!("{}", trees::canon(&t).display());
        return Ok(());
    }
    let (site, trees, i) = pick(cfg, rest)?;
    let tree = &trees[i];
    match cmd {
        "path" => println!("{}", tree.app(site)?.display()),
        "shell" => actions::shell(site, tree)?,
        "fork" => actions::git_app(&cfg.git_app, tree)?,
        "build" => actions::build(site, tree)?,
        "deps" => actions::deps(site, main_tree(&trees)?, tree)?,
        "setup" => actions::setup(site, main_tree(&trees)?, tree)?,
        "env" => {
            for line in actions::env(site, main_tree(&trees)?, tree)? {
                println!("{line}");
            }
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
    t.push('…');
    t
}

fn print_site(cfg: &Config, site: &Site) -> Result<()> {
    let c = actions::paint;
    let trees = trees::list(site)?;
    let infos = trees::infos(site, &trees);
    let target = herd::target(cfg, site).map(|t| trees::canon(&t));
    let active = trees.iter().position(|t| t.app.as_deref().map(trees::canon) == target);

    let serving = match (&target, active) {
        (None, _) => c("33", "not linked in Herd"),
        (Some(_), Some(i)) => c("1;32", &trees[i].label()),
        (Some(p), None) => c("33", &tilde(p)),
    };
    println!(
        "{} → {}   {}",
        c("1", &format!("{}.{}", site.name, cfg.tld)),
        serving,
        c("2", &site.open_url(&cfg.tld))
    );
    let w = trees.iter().map(|t| t.label().chars().count() + if t.is_main { 5 } else { 0 }).max().unwrap_or(0);
    for (i, (t, info)) in trees.iter().zip(&infos).enumerate() {
        let mark = if Some(i) == active { c("32", "●") } else { " ".into() };
        let pad = w - t.label().chars().count() - if t.is_main { 5 } else { 0 };
        let label = if Some(i) == active { c("1;32", &t.label()) } else { t.label() };
        let main = if t.is_main { c("36", " main") } else { String::new() };
        let missing = info.missing();
        let state = if missing.is_empty() {
            c("32", "ready")
        } else {
            c("31", &format!("needs {}", missing.join(", ")))
        };
        let changes = if info.changes > 0 { c("33", &format!("  {} changed", info.changes)) } else { String::new() };
        println!(
            "  {mark} {label}{main}{}  {}  {}  {state}{changes}",
            " ".repeat(pad),
            c("2", &format!("{:<44}", trunc(&t.branch_label(), 44))),
            c("2", &format!("{:<9}", info.age)),
        );
    }
    Ok(())
}
