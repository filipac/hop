mod actions;
mod config;
mod db;
mod detect;
mod doctor;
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
                            `main`, or a path. -s sets the tree up first, -i gives it
                            its own database first
  hop .                     serve the current worktree (run it inside one)
  hop <site>                list the site's worktrees
  hop ls                    list every site
  hop info [dir]            the site and worktree of the folder: served or not, what it
                            lacks, its database (for scripts and agents; exit 1 if none)

  hop add [dir]             add the repo you are in (or dir) as a site: detects the app
                            folder, Herd link, install/build commands and database keys
  hop new <site> <branch>   make a worktree for the branch and set it up: a new branch from
                            origin's default branch, or a checkout of an existing one
                            (--from <base>, --no-setup, -i own database, --switch)
  hop clone <site> <branch> make a worktree and copy every gitignored file of the main
                            checkout into it (vendor, node_modules, .env, storage…) instead
                            of running setup: for sites hop has no recipe for. --all also
                            copies untracked files that are not ignored; -i, --switch, --from
  hop untracked [site] [tree] the same copy into an existing worktree (--all)
  hop rm  <site> <tree>     remove a worktree (its branch stays) and drop its own database;
                            serves main first if the site serves it. --force when it has
                            uncommitted changes (they are lost), --keep-db, -y skips the question,
                            -D / --delete-branch deletes the branch too

  hop setup [site] [tree]   copy config, clone + install dependencies, build assets
  hop env   [site] [tree]   copy the gitignored config (.env…) from the main tree
  hop deps  [site] [tree]   clone vendor/node_modules from the main tree, then install
  hop build [site] [tree]   build assets
  hop shell [site] [tree]   open a shell in the tree's app folder
  hop fork  [site] [tree]   open the worktree in your git client (git_app, default Fork)
  hop path  [site] [tree]   print the folder the site serves (or the tree's)
  hop open  [site]          open the site's url

  hop isolate [site] [tree] copy the main database into the tree's own and point only
                            the tree's config at it (--refresh copies main again)
  hop share   [site] [tree] point the tree back at the main database and drop its own
                            (--keep keeps it)
  hop db      [site]        which database each worktree uses, and orphaned ones
  hop doctor  [site]        check links, setup and databases; offers to drop databases
                            of worktrees that are gone (-y drops them without asking)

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

fn take_value(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    let Some(i) = args.iter().position(|a| a == name) else { return Ok(None) };
    if i + 1 >= args.len() {
        bail!("{name} needs a value");
    }
    let v = args.remove(i + 1);
    args.remove(i);
    Ok(Some(v))
}

#[derive(Default)]
struct Opts {
    setup: bool,
    isolate: bool,
    yes: bool,
    refresh: bool,
    keep: bool,
    keep_db: bool,
    force: bool,
    delete_branch: bool,
    no_setup: bool,
    switch: bool,
    all: bool,
    from: Option<String>,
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
    let o = Opts {
        from: take_value(&mut args, "--from")?,
        setup: take(&mut args, &["-s", "--setup"]),
        isolate: take(&mut args, &["-i", "--isolate"]),
        yes: take(&mut args, &["-y", "--yes"]),
        refresh: take(&mut args, &["--refresh"]),
        keep: take(&mut args, &["--keep"]),
        keep_db: take(&mut args, &["--keep-db"]),
        force: take(&mut args, &["--force"]),
        delete_branch: take(&mut args, &["-D", "--delete-branch"]),
        no_setup: take(&mut args, &["--no-setup"]),
        switch: take(&mut args, &["--switch"]),
        all: take(&mut args, &["--all"]),
    };
    if let Some(bad) = args.iter().find(|a| a.starts_with('-')) {
        bail!("unknown option {bad}; see hop --help");
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    if a == ["config"] {
        println!("{}", config::path().display());
        return Ok(());
    }

    if let ["add", rest @ ..] = a.as_slice() {
        let dir = match rest {
            [] => std::env::current_dir()?,
            [d] => config::expand(d),
            _ => bail!("usage: hop add [dir] [-y]"),
        };
        add_cli(&Config::load_or_default()?, &dir, o.yes)?;
        return Ok(());
    }
    // First run: no config yet. Offer the repo we are in, then open the TUI.
    if a.is_empty() && !config::path().exists() {
        use std::io::IsTerminal;
        let cwd = std::env::current_dir()?;
        if !std::io::stdin().is_terminal() || !add_cli(&Config::load_or_default()?, &cwd, false)? {
            bail!("no config yet: run `hop add` inside a repo Herd serves (see hop --help)");
        }
    }

    let cfg = Config::load()?;
    match a.as_slice() {
        [] => tui::run(cfg),
        ["info", rest @ ..] => {
            let dir = match rest {
                [] => std::env::current_dir()?,
                [d] => config::expand(d),
                _ => bail!("usage: hop info [dir]"),
            };
            info_cli(&cfg, &dir)
        }
        ["ls" | "status"] => {
            for s in &cfg.sites {
                print_site(&cfg, s)?;
            }
            Ok(())
        }
        ["doctor", rest @ ..] => {
            let sites: Vec<&Site> = match rest {
                [] => cfg.sites.iter().collect(),
                [s] => vec![cfg.site(s)?],
                _ => bail!("usage: hop doctor [site] [-y]"),
            };
            doctor::run(&cfg, &sites, o.yes)
        }
        ["db", rest @ ..] => {
            let sites: Vec<&Site> = match rest {
                [] => cfg.sites.iter().filter(|s| s.db.is_some()).collect(),
                [s] => vec![cfg.site(s)?],
                _ => bail!("usage: hop db [site]"),
            };
            for s in sites {
                doctor::print_db(s)?;
            }
            Ok(())
        }
        ["new", site, branch] => new_cli(&cfg, cfg.site(site)?, branch, &o, false),
        ["clone", site, branch] => new_cli(&cfg, cfg.site(site)?, branch, &o, true),
        ["clone", ..] => bail!("usage: hop clone <site> <branch> [--from <base>] [--all] [-i] [--switch]"),
        ["new", ..] => bail!("usage: hop new <site> <branch> [--from <base>] [--no-setup] [-i] [--switch]"),
        ["rm" | "remove", site, tree] => {
            let site = cfg.site(site)?;
            let trees = trees::list(site)?;
            let i = index(&trees, trees::find(site, &trees, tree)?);
            rm_cli(&cfg, site, &trees, i, &o)
        }
        ["rm" | "remove", ..] => bail!("usage: hop rm <site> <tree> [--force] [--keep-db] [-y]"),
        ["." | "here"] => {
            let (site, trees, i) = here(&cfg)?;
            switch_cli(&cfg, site, &trees, i, &o)
        }
        [cmd @ ("setup" | "env" | "deps" | "build" | "shell" | "fork" | "path" | "open" | "isolate" | "share" | "untracked"), rest @ ..] => {
            helper(&cfg, cmd, rest, &o)
        }
        [site] => print_site(&cfg, cfg.site(site)?),
        [site, tree] => {
            let site = cfg.site(site)?;
            let trees = trees::list(site)?;
            let i = index(&trees, trees::find(site, &trees, tree)?);
            switch_cli(&cfg, site, &trees, i, &o)
        }
        _ => bail!("too many arguments; see hop --help"),
    }
}

/// `hop info`: plain `key: value` lines about the worktree that holds `dir`.
fn info_cli(cfg: &Config, dir: &std::path::Path) -> Result<()> {
    let dir = if dir.is_relative() { std::env::current_dir()?.join(dir) } else { dir.to_path_buf() };
    for site in &cfg.sites {
        let Ok(trees) = trees::list(site) else { continue };
        let Some(t) = trees::containing(&trees, &dir) else { continue };
        let host = format!("{}.{}", site.name, cfg.tld);
        let target = herd::target(cfg, site).map(|p| trees::canon(&p));
        let served = trees.iter().find(|x| x.app.as_deref().map(trees::canon) == target && target.is_some());
        let missing = trees::info(site, t).missing();
        println!("site: {}", site.name);
        println!("host: {host}");
        println!("url: {}", site.open_url(&cfg.tld));
        println!("tree: {}", t.label());
        println!("branch: {}", t.branch_label());
        println!("root: {}", t.root.display());
        println!("app: {}", t.app.as_deref().map(|a| a.display().to_string()).unwrap_or_else(|| "none".into()));
        println!("main: {}", if t.is_main { "yes" } else { "no" });
        println!(
            "served: {}",
            match (served, &target) {
                (Some(s), _) if s.root == t.root => "yes".to_string(),
                (Some(s), _) => format!("no ({host} serves {})", s.label()),
                (None, Some(p)) => format!("no ({host} serves {})", p.display()),
                (None, None) => format!("no ({host} is not linked in Herd)"),
            }
        );
        println!("missing: {}", if missing.is_empty() { "nothing".to_string() } else { missing.join(", ") });
        let main = trees.iter().find(|x| x.is_main);
        let database = match main.map(|m| db::Db::new(site, m)) {
            Some(Ok(Some(d))) => match d.of(site, t) {
                None => format!("no {} yet", d.cfg.file),
                Some(n) if n == d.main_name => format!("{n} (shared with main)"),
                Some(n) if d.is_fork(&n) => format!("{n} (own copy of {})", d.main_name),
                Some(n) => n,
            },
            Some(Err(e)) => format!("unknown ({e:#})"),
            _ => "not managed".into(),
        };
        println!("database: {database}");
        return Ok(());
    }
    match detect::main_root(&dir) {
        Ok(root) => bail!("{} is not a hop site (`hop add` adds it)", tilde(&root)),
        Err(_) => bail!("{} is not inside a git repository", tilde(&dir)),
    }
}

/// Shows the entry `hop add` would write for the repo at `dir`, and writes it when confirmed.
fn add_cli(cfg: &Config, dir: &std::path::Path, yes: bool) -> Result<bool> {
    let d = detect::detect(cfg, dir)?;
    println!("hop can serve {} as {}.{} with this entry:", d.repo, d.name, cfg.tld);
    print!("{}", actions::paint("2", &d.toml()));
    if !d.linked {
        println!(
            "\nHerd has no {0} link yet: the first switch makes it (run `herd secure {0}` once for https).",
            d.name
        );
    }
    println!();
    if !yes && !doctor::ask(&format!("Add it to {}?", tilde(&config::path()))) {
        return Ok(false);
    }
    let p = detect::append(&d)?;
    println!("added {} to {}. Edit the file to change it; `hop` opens it in the TUI.", d.name, tilde(&p));
    Ok(true)
}

/// What removing a tree involves, for the question before it.
pub struct Removal {
    pub serves: bool,
    pub db: Option<String>,
    pub changes: usize,
    pub branch: Option<(String, actions::BranchState)>,
}

pub fn removal(cfg: &Config, site: &Site, trees: &[Tree], tree: &Tree) -> Removal {
    let serves = tree.app.as_deref().is_some_and(|a| herd::serves(cfg, site, a));
    let db = main_tree(trees)
        .ok()
        .and_then(|m| db::Db::new(site, m).ok().flatten())
        .and_then(|d| d.of(site, tree).filter(|n| d.is_fork(n)));
    let branch = tree.branch.clone().and_then(|b| actions::branch_state(site, &b).map(|s| (b, s)));
    Removal { serves, db, changes: trees::info(site, tree).changes, branch }
}

/// Removes the tree: serves main first if needed, runs the site's `remove` command, then drops
/// the tree's own database (after the removal worked). Returns what it did.
pub fn remove(
    cfg: &Config,
    site: &Site,
    trees: &[Tree],
    tree: &Tree,
    force: bool,
    keep_db: bool,
    delete_branch: bool,
) -> Result<Vec<String>> {
    let r = removal(cfg, site, trees, tree);
    let main = main_tree(trees)?;
    let mut done = vec![];
    if r.serves {
        switch(cfg, site, main)?;
        done.push(format!("{}.{} serves {} again", site.name, cfg.tld, main.label()));
    }
    actions::remove_tree(site, tree, force)?;
    match (&tree.branch, delete_branch) {
        (Some(b), true) => {
            actions::delete_branch(site, b)?;
            done.push(format!("removed {} and deleted branch {b}", tilde(&tree.root)));
        }
        _ => done.push(format!("removed {} (branch {} kept)", tilde(&tree.root), tree.branch_label())),
    }
    if let (Some(name), false) = (&r.db, keep_db) {
        let d = db::Db::new(site, main)?.context("no [site.db]")?;
        d.connect()?.drop_db(name)?;
        done.push(format!("dropped {name}"));
    }
    Ok(done)
}

fn rm_cli(cfg: &Config, site: &Site, trees: &[Tree], i: usize, o: &Opts) -> Result<()> {
    let tree = &trees[i];
    if tree.is_main {
        bail!("{} is the main checkout; hop does not remove it", tree.label());
    }
    let r = removal(cfg, site, trees, tree);
    if r.changes > 0 && !o.force {
        bail!(
            "{} has {} uncommitted change(s); `--force` removes it anyway and they are lost",
            tree.label(),
            r.changes
        );
    }
    let keep = if o.delete_branch { "and delete its branch" } else { "keeping its branch" };
    println!("remove {} ({}), {keep}", tilde(&tree.root), tree.branch_label());
    if let Some((b, st)) = &r.branch {
        let (line, loses) = st.describe(b);
        let line = if o.delete_branch && loses { format!("{line}: deleting loses them") } else { line };
        println!("  {}", if o.delete_branch && loses { actions::paint("31", &line) } else { line });
    }
    if r.serves {
        println!("  {}.{} serves it: switches to the main tree first", site.name, cfg.tld);
    }
    if let Some(d) = &r.db {
        println!("  {}", if o.keep_db { format!("keeps its database {d}") } else { format!("drops its database {d}") });
    }
    if r.changes > 0 {
        println!("  {}", actions::paint("31", &format!("loses {} uncommitted change(s)", r.changes)));
    }
    if !o.yes && !doctor::ask("Go ahead?") {
        return Ok(());
    }
    for line in remove(cfg, site, trees, tree, r.changes > 0, o.keep_db, o.delete_branch)? {
        println!("{line}");
    }
    Ok(())
}

fn new_cli(cfg: &Config, site: &Site, branch: &str, o: &Opts, clone: bool) -> Result<()> {
    let tree = actions::new_tree(site, branch, o.from.as_deref())?;
    println!("{}", actions::paint("32", &format!("✓ {} ({})", tilde(&tree.root), tree.branch_label())));
    let trees = trees::list(site)?;
    let i = index(&trees, &tree);
    if clone {
        println!("{}", actions::copy_untracked(site, main_tree(&trees)?, &trees[i], o.all)?);
    } else if !o.no_setup {
        actions::setup(site, main_tree(&trees)?, &trees[i])?;
    }
    if o.isolate {
        db::isolate(site, main_tree(&trees)?, &trees[i], false)?;
    }
    if o.switch {
        let sw = switch(cfg, site, &trees[i])?;
        println!("{}", describe(cfg, site, &trees[i], &sw));
    } else {
        println!("serve it with: hop {} {}", site.name, tree.label());
    }
    Ok(())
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

fn switch_cli(cfg: &Config, site: &Site, trees: &[Tree], i: usize, o: &Opts) -> Result<()> {
    let tree = &trees[i];
    if o.setup {
        actions::setup(site, main_tree(trees)?, tree)?;
    }
    if o.isolate {
        let own = db::Db::new(site, main_tree(trees)?)?
            .and_then(|d| d.of(site, tree).map(|n| d.is_fork(&n)))
            .unwrap_or(false);
        if !own {
            db::isolate(site, main_tree(trees)?, tree, false)?;
        }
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

fn helper(cfg: &Config, cmd: &str, rest: &[&str], o: &Opts) -> Result<()> {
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
        "isolate" => {
            db::isolate(site, main_tree(&trees)?, tree, o.refresh)?;
        }
        "untracked" => println!("{}", actions::copy_untracked(site, main_tree(&trees)?, tree, o.all)?),
        "share" => match db::share(site, main_tree(&trees)?, tree, o.keep)? {
            Some(dropped) => println!("{} uses the main database again; dropped {dropped}", tree.label()),
            None => println!("{} uses the main database again", tree.label()),
        },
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
