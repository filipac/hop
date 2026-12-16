use crate::actions;
use crate::config::{tilde, Config, Site};
use crate::db;
use crate::detect::{self, Draft};
use crate::herd;
use crate::trees::{self, Info, Tree};
use anyhow::{Context, Result};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::layout::Constraint::{Length, Min};
use ratatui::layout::{Margin, Position};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Cell, Clear, Paragraph, Row, Table, TableState, Tabs, Wrap};
use ratatui::DefaultTerminal;
use std::io::stdout;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub fn run(cfg: Config) -> Result<()> {
    let mut term = ratatui::init();
    execute!(stdout(), EnableMouseCapture)?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(stdout(), DisableMouseCapture);
        hook(info);
    }));
    let mut app = App::new(cfg);
    app.start_from_cwd();
    let res = app.run(&mut term);
    let _ = execute!(stdout(), DisableMouseCapture);
    ratatui::restore();
    res
}

/// Everything a key or a click on the bottom bar can do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    Switch,
    Main,
    Setup,
    Env,
    Deps,
    Build,
    Isolate,
    Share,
    GitApp,
    Shell,
    New,
    Clone,
    Untracked,
    Add,
    Remove,
    Open,
    OpenLocal,
    DropOrphans,
    Refresh,
    NextSite,
    Quit,
}

/// The bottom bar, two rows of (key, label, action). Each item is also a button.
const BAR: [&[(&str, &str, Act)]; 2] = [
    &[
        ("⏎", "switch", Act::Switch),
        ("m", "main", Act::Main),
        ("s", "setup", Act::Setup),
        ("e", "env", Act::Env),
        ("d", "deps", Act::Deps),
        ("b", "build", Act::Build),
        ("u", "untracked", Act::Untracked),
        ("i", "own db", Act::Isolate),
        ("I", "share db", Act::Share),
        ("f", "", Act::GitApp), // label: the git app's name
        ("t", "shell", Act::Shell),
    ],
    &[
        ("n", "new tree", Act::New),
        ("c", "clone tree", Act::Clone),
        ("a", "add site", Act::Add),
        ("x", "remove", Act::Remove),
        ("o", "open", Act::Open),
        ("O", ".test", Act::OpenLocal),
        ("X", "drop orphans", Act::DropOrphans),
        ("r", "refresh", Act::Refresh),
        ("⇥", "site", Act::NextSite),
        ("q", "quit", Act::Quit),
    ],
];

/// Which database a tree's config points at.
#[derive(Clone, PartialEq, Eq)]
enum DbView {
    Off,
    NoFile,
    Main,
    Own(String),
    Missing(String),
    Other(String),
}

struct Entry {
    tree: Tree,
    info: Info,
    app: Option<PathBuf>, // canonical, to compare with the link target
    db: DbView,
}

enum Pending {
    /// tree, force (lose uncommitted changes), delete the branch too
    Remove(usize, bool, bool),
    Refresh(usize),
    Share(usize),
    Drop(Vec<String>),
}

enum Modal {
    /// `alt` is a third choice (b): for removal, also delete the branch.
    Confirm { text: String, then: Pending, alt: Option<Pending> },
    /// Branch name for a new worktree; `clone` copies untracked files instead of setup.
    Input { value: String, clone: bool },
    /// The add-a-site form: name, repo, app, url, install, build.
    Add { draft: Box<Draft>, fields: Vec<String>, focus: usize, error: Option<String> },
}

const ADD_FIELDS: [&str; 6] = ["name", "repo", "app", "url", "install", "build"];

/// Where things were drawn in the last frame, for mouse clicks.
#[derive(Default)]
struct Hits {
    tabs: Vec<(Rect, usize)>,
    rows: Rect,
    bar: Vec<(Rect, Act)>,
    yes: Rect,
    no: Rect,
    alt: Rect,
    fields: Vec<Rect>,
}

struct App {
    cfg: Config,
    site: usize,
    rows: Vec<Entry>,
    sel: usize,
    offset: usize,
    target: Option<PathBuf>,
    active: Option<usize>,
    error: Option<String>,
    db_main: Option<String>,
    db_err: Option<String>,
    orphans: Vec<(String, f64)>,
    msg: (String, Color),
    modal: Option<Modal>,
    /// Shown while a slow action runs, so a key press gets an answer at once.
    busy: Option<String>,
    select_branch: Option<String>,
    select_root: Option<PathBuf>,
    hits: Hits,
    last_click: Option<(usize, Instant)>,
    quit: bool,
}

impl App {
    fn new(cfg: Config) -> Self {
        App {
            cfg,
            site: 0,
            rows: vec![],
            sel: 0,
            offset: 0,
            target: None,
            active: None,
            error: None,
            db_main: None,
            db_err: None,
            orphans: vec![],
            msg: ("double-click a tree to switch to it".into(), Color::DarkGray),
            modal: None,
            busy: None,
            select_branch: None,
            select_root: None,
            hits: Hits::default(),
            last_click: None,
            quit: false,
        }
    }

    /// Opens on the site and worktree the current folder belongs to.
    fn start_from_cwd(&mut self) {
        let Ok(cwd) = std::env::current_dir() else { return };
        for (i, s) in self.cfg.sites.iter().enumerate() {
            if let Ok(ts) = trees::list(s) {
                if let Some(t) = trees::containing(&ts, &cwd) {
                    self.site = i;
                    self.select_root = Some(t.root.clone());
                    return;
                }
            }
        }
        if detect::main_root(&cwd).is_ok() {
            self.msg = (format!("{} is not a hop site yet: a adds it", tilde(&cwd)), Color::Yellow);
        }
    }

    fn site(&self) -> Site {
        self.cfg.sites[self.site].clone()
    }

    fn load(&mut self) {
        let keep = self.rows.get(self.sel).map(|r| r.tree.root.clone());
        let site = self.site();
        match trees::list(&site) {
            Ok(list) => {
                let infos = trees::infos(&site, &list);
                self.rows = list
                    .into_iter()
                    .zip(infos)
                    .map(|(tree, info)| {
                        let app = tree.app.as_deref().map(trees::canon);
                        Entry { tree, info, app, db: DbView::Off }
                    })
                    .collect();
                self.error = None;
            }
            Err(e) => {
                self.rows.clear();
                self.error = Some(format!("{e:#}"));
            }
        }
        self.load_db(&site);
        self.read_target();
        let wanted = self.select_branch.take();
        let root = self.select_root.take();
        self.sel = wanted
            .and_then(|b| self.rows.iter().position(|r| r.tree.branch.as_deref() == Some(b.as_str())))
            .or_else(|| root.and_then(|k| self.rows.iter().position(|r| r.tree.root == k)))
            .or_else(|| keep.and_then(|k| self.rows.iter().position(|r| r.tree.root == k)))
            .or(self.active)
            .unwrap_or(0);
    }

    fn load_db(&mut self, site: &Site) {
        self.db_main = None;
        self.db_err = None;
        self.orphans.clear();
        let Some(main) = self.rows.iter().find(|r| r.tree.is_main).map(|r| r.tree.clone()) else { return };
        let db = match db::Db::new(site, &main) {
            Ok(Some(d)) => d,
            Ok(None) => return,
            Err(e) => {
                self.db_err = Some(format!("{e:#}"));
                return;
            }
        };
        self.db_main = Some(db.main_name.clone());
        let trees: Vec<Tree> = self.rows.iter().map(|r| r.tree.clone()).collect();
        let scan = db.connect().and_then(|c| db::scan(site, &db, &c, &trees));
        if let Err(e) = &scan {
            self.db_err = Some(format!("{e:#}"));
        }
        for r in &mut self.rows {
            r.db = match db.of(site, &r.tree) {
                None => DbView::NoFile,
                Some(n) if n == db.main_name => DbView::Main,
                Some(n) => match &scan {
                    Ok(s) if !s.exists(&n) => DbView::Missing(n),
                    _ if db.is_fork(&n) => DbView::Own(n),
                    _ => DbView::Other(n),
                },
            };
        }
        if let Ok(s) = scan {
            self.orphans = s.orphans;
        }
    }

    /// Re-reads where the site link points (another terminal or agent may have switched it).
    fn read_target(&mut self) {
        self.target = herd::target(&self.cfg, &self.site());
        let t = self.target.as_deref().map(trees::canon);
        self.active = t.and_then(|t| self.rows.iter().position(|r| r.app.as_ref() == Some(&t)));
    }

    fn run(mut self, term: &mut DefaultTerminal) -> Result<()> {
        self.load();
        let mut last = Instant::now();
        while !self.quit {
            term.draw(|f| self.draw(f))?;
            if event::poll(Duration::from_millis(500))? {
                let started = Instant::now();
                match event::read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => self.key(k, term)?,
                    Event::Mouse(m) => self.mouse(m, term)?,
                    _ => {}
                }
                // Keys pressed while a slow action ran are stale (a repeated b would build).
                if started.elapsed() > Duration::from_millis(150) {
                    while event::poll(Duration::ZERO)? {
                        let _ = event::read()?;
                    }
                }
            }
            if last.elapsed() >= Duration::from_secs(2) {
                self.read_target();
                last = Instant::now();
            }
        }
        Ok(())
    }

    fn set_site(&mut self, i: usize) {
        if i < self.cfg.sites.len() && i != self.site {
            self.site = i;
            self.rows.clear();
            self.sel = 0;
            self.offset = 0;
            self.msg = (String::new(), Color::Reset);
            self.load();
        }
    }

    fn key(&mut self, k: KeyEvent, term: &mut DefaultTerminal) -> Result<()> {
        if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return Ok(());
        }
        if self.modal.is_some() {
            return self.modal_key(k, term);
        }
        let n = self.rows.len();
        let sites = self.cfg.sites.len();
        let act = match k.code {
            KeyCode::Char('q') | KeyCode::Esc => Act::Quit,
            KeyCode::Enter => Act::Switch,
            KeyCode::Char('m') => Act::Main,
            KeyCode::Char('s') => Act::Setup,
            KeyCode::Char('e') => Act::Env,
            KeyCode::Char('d') => Act::Deps,
            KeyCode::Char('b') => Act::Build,
            KeyCode::Char('i') => Act::Isolate,
            KeyCode::Char('I') => Act::Share,
            KeyCode::Char('f') => Act::GitApp,
            KeyCode::Char('t') => Act::Shell,
            KeyCode::Char('n') => Act::New,
            KeyCode::Char('c') => Act::Clone,
            KeyCode::Char('u') => Act::Untracked,
            KeyCode::Char('a') => Act::Add,
            KeyCode::Char('x') | KeyCode::Delete => Act::Remove,
            KeyCode::Char('o') => Act::Open,
            KeyCode::Char('O') => Act::OpenLocal,
            KeyCode::Char('X') => Act::DropOrphans,
            KeyCode::Char('r') => Act::Refresh,
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => Act::NextSite,
            KeyCode::Down | KeyCode::Char('j') if n > 0 => {
                self.sel = (self.sel + 1) % n;
                return Ok(());
            }
            KeyCode::Up | KeyCode::Char('k') if n > 0 => {
                self.sel = (self.sel + n - 1) % n;
                return Ok(());
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.sel = 0;
                return Ok(());
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.sel = n.saturating_sub(1);
                return Ok(());
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                self.set_site((self.site + sites - 1) % sites);
                return Ok(());
            }
            KeyCode::Char(c @ '1'..='9') => {
                self.set_site(c as usize - '1' as usize);
                return Ok(());
            }
            _ => return Ok(()),
        };
        self.act(act, term)
    }

    fn modal_key(&mut self, k: KeyEvent, term: &mut DefaultTerminal) -> Result<()> {
        match self.modal.as_mut() {
            Some(Modal::Confirm { alt, .. }) => match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => return self.confirm(term),
                KeyCode::Char('b') | KeyCode::Char('B') if alt.is_some() => return self.confirm_alt(term),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc | KeyCode::Char('q') => {
                    self.modal = None;
                    self.msg = ("cancelled".into(), Color::DarkGray);
                }
                _ => {}
            },
            Some(Modal::Add { fields, focus, .. }) => match k.code {
                KeyCode::Esc => {
                    self.modal = None;
                    self.msg = ("cancelled".into(), Color::DarkGray);
                }
                KeyCode::Enter => return self.confirm(term),
                KeyCode::Tab | KeyCode::Down => *focus = (*focus + 1) % fields.len(),
                KeyCode::BackTab | KeyCode::Up => *focus = (*focus + fields.len() - 1) % fields.len(),
                KeyCode::Backspace => {
                    fields[*focus].pop();
                }
                KeyCode::Char(c) => fields[*focus].push(c),
                _ => {}
            },
            Some(Modal::Input { value, .. }) => match k.code {
                KeyCode::Esc => {
                    self.modal = None;
                    self.msg = ("cancelled".into(), Color::DarkGray);
                }
                KeyCode::Enter => return self.confirm(term),
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Char(c) if !c.is_whitespace() => value.push(c),
                _ => {}
            },
            None => {}
        }
        Ok(())
    }

    /// Wheel moves the selection; a click selects a tree, a double-click switches to it;
    /// clicks on a site tab or a bottom-bar item do what their key does.
    fn mouse(&mut self, m: MouseEvent, term: &mut DefaultTerminal) -> Result<()> {
        let n = self.rows.len();
        let pos = Position::new(m.column, m.row);
        if self.modal.is_some() {
            if m.kind == MouseEventKind::Down(MouseButton::Left) {
                if let Some(i) = self.hits.fields.iter().position(|r| r.contains(pos)) {
                    if let Some(Modal::Add { focus, .. }) = self.modal.as_mut() {
                        *focus = i;
                    }
                } else if self.hits.yes.contains(pos) {
                    return self.confirm(term);
                } else if self.hits.alt.contains(pos) {
                    return self.confirm_alt(term);
                } else if self.hits.no.contains(pos) {
                    self.modal = None;
                    self.msg = ("cancelled".into(), Color::DarkGray);
                }
            }
            return Ok(());
        }
        match m.kind {
            MouseEventKind::ScrollDown if n > 0 => self.sel = (self.sel + 1).min(n - 1),
            MouseEventKind::ScrollUp => self.sel = self.sel.saturating_sub(1),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(&(_, i)) = self.hits.tabs.iter().find(|(r, _)| r.contains(pos)) {
                    self.set_site(i);
                } else if let Some(&(_, a)) = self.hits.bar.iter().find(|(r, _)| r.contains(pos)) {
                    return self.act(a, term);
                } else if self.hits.rows.contains(pos) {
                    let i = self.offset + (m.row - self.hits.rows.y) as usize;
                    if i < n {
                        let double = self
                            .last_click
                            .is_some_and(|(j, t)| j == i && t.elapsed() < Duration::from_millis(450));
                        self.sel = i;
                        if double {
                            self.last_click = None;
                            self.switch(i);
                        } else {
                            self.last_click = Some((i, Instant::now()));
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn act(&mut self, a: Act, term: &mut DefaultTerminal) -> Result<()> {
        let sites = self.cfg.sites.len();
        match a {
            Act::Quit => self.quit = true,
            Act::NextSite => self.set_site((self.site + 1) % sites),
            Act::Refresh => {
                self.load();
                self.msg = ("refreshed".into(), Color::DarkGray);
            }
            Act::Open => self.open(self.site().open_url(&self.cfg.tld)),
            Act::OpenLocal => self.open(self.site().local_url(&self.cfg.tld)),
            Act::New => self.modal = Some(Modal::Input { value: String::new(), clone: false }),
            Act::Clone => self.modal = Some(Modal::Input { value: String::new(), clone: true }),
            Act::Add => {
                let cwd = std::env::current_dir().unwrap_or_default();
                let (draft, error) = match detect::detect(&self.cfg, &cwd) {
                    Ok(d) => {
                        let taken = self.cfg.sites.iter().any(|s| s.name == d.name);
                        let e = taken.then(|| format!("{} is already a site here; pick another name or repo", d.name));
                        (d, e)
                    }
                    Err(_) => (Draft::default(), Some("type the repo path (hop looks at the folder you started it in)".into())),
                };
                let fields = vec![
                    draft.name.clone(),
                    draft.repo.clone(),
                    draft.app.clone(),
                    draft.url.clone(),
                    draft.install.join("; "),
                    draft.build.join("; "),
                ];
                self.modal = Some(Modal::Add { draft: Box::new(draft), fields, focus: 0, error });
            }
            Act::DropOrphans => {
                if self.orphans.is_empty() {
                    self.msg = ("no databases left by removed worktrees".into(), Color::DarkGray);
                } else {
                    let names: Vec<String> = self.orphans.iter().map(|(n, _)| n.clone()).collect();
                    let list = self.orphans.iter().map(|(n, mb)| format!("{n} ({mb:.1} MB)")).collect::<Vec<_>>();
                    self.modal = Some(Modal::Confirm {
                        text: format!(
                            "Drop {} database(s) of worktrees that are gone?\n\n{}",
                            names.len(),
                            list.join("\n")
                        ),
                        then: Pending::Drop(names),
                        alt: None,
                    });
                }
            }
            _ if self.rows.is_empty() => {}
            Act::Switch => self.switch(self.sel),
            Act::Remove => {
                let site = self.site();
                let tree = self.rows[self.sel].tree.clone();
                if tree.is_main {
                    self.msg = (format!("{} is the main checkout; hop does not remove it", tree.label()), Color::Yellow);
                } else {
                    let trees: Vec<Tree> = self.rows.iter().map(|r| r.tree.clone()).collect();
                    let r = crate::removal(&self.cfg, &site, &trees, &tree);
                    let mut text = format!("Remove the worktree {} ({})?\n{}\n", tree.label(), tree.branch_label(), tilde(&tree.root));
                    if let Some((b, st)) = &r.branch {
                        let (line, loses) = st.describe(b);
                        text += &format!("\n· {line}{}", if loses { " (b would lose them)" } else { "" });
                    }
                    if r.serves {
                        text += &format!("\n· {}.{} serves it: it switches to the main tree first", site.name, self.cfg.tld);
                    }
                    if let Some(d) = &r.db {
                        text += &format!("\n· drops its database {d}");
                    }
                    if r.changes > 0 {
                        text += &format!("\n· ⚠ it has {} uncommitted change(s): they are lost", r.changes);
                    }
                    let force = r.changes > 0;
                    let alt = tree.branch.is_some().then_some(Pending::Remove(self.sel, force, true));
                    self.modal = Some(Modal::Confirm { text, then: Pending::Remove(self.sel, force, false), alt });
                }
            }
            Act::Main => {
                if let Some(i) = self.rows.iter().position(|r| r.tree.is_main) {
                    self.sel = i;
                    self.switch(i);
                }
            }
            Act::Env => {
                let site = self.site();
                let tree = &self.rows[self.sel].tree;
                let res = self.main().and_then(|main| actions::env(&site, &main, tree));
                self.msg = match res {
                    Ok(lines) => (lines.join("   "), Color::Green),
                    Err(e) => (format!("{e:#}"), Color::Red),
                };
                self.load();
            }
            Act::Deps => self.with_tree(term, true, actions::deps)?,
            Act::Untracked => {
                if self.rows[self.sel].tree.is_main {
                    self.msg = ("that is the main checkout; select a worktree".into(), Color::Yellow);
                } else {
                    self.with_tree(term, true, |site, main, tree| {
                        println!("{}", actions::copy_untracked(site, main, tree, false)?);
                        Ok(())
                    })?
                }
            }
            Act::Build => self.with_tree(term, true, |site, _, tree| actions::build(site, tree))?,
            Act::Setup => self.with_tree(term, true, actions::setup)?,
            Act::Shell => self.with_tree(term, false, |site, _, tree| actions::shell(site, tree))?,
            Act::GitApp => {
                let tree = &self.rows[self.sel].tree;
                self.msg = match actions::git_app(&self.cfg.git_app, tree) {
                    Ok(()) => (format!("opened {} in {}", tree.label(), self.cfg.git_app), Color::DarkGray),
                    Err(e) => (format!("{e:#}"), Color::Red),
                };
            }
            Act::Isolate => {
                let (label, is_main, view) = {
                    let r = &self.rows[self.sel];
                    (r.tree.label(), r.tree.is_main, r.db.clone())
                };
                let main = self.db_main.clone().unwrap_or_default();
                match view {
                    _ if is_main => self.msg = (format!("{label} is the main tree; it keeps {main}"), Color::Yellow),
                    DbView::Off => self.msg = self.no_db(),
                    DbView::Own(n) => {
                        self.modal = Some(Modal::Confirm {
                            text: format!("{label} already has its own database {n}.\n\nReplace it with a fresh copy of {main}?"),
                            then: Pending::Refresh(self.sel),
                            alt: None,
                        })
                    }
                    _ => self.with_tree(term, true, |site, main, tree| db::isolate(site, main, tree, false).map(|_| ()))?,
                }
            }
            Act::Share => {
                let r = &self.rows[self.sel];
                let main = self.db_main.clone().unwrap_or_default();
                match r.db.clone() {
                    DbView::Off => self.msg = self.no_db(),
                    DbView::Main => self.msg = (format!("{} already uses {main}", r.tree.label()), Color::DarkGray),
                    DbView::NoFile => self.msg = (format!("{} has no config yet (s sets it up)", r.tree.label()), Color::Yellow),
                    DbView::Own(n) | DbView::Missing(n) | DbView::Other(n) => {
                        let drop = if n.contains(db::MARK) {
                            format!(" and drop {n}")
                        } else {
                            String::new()
                        };
                        self.modal = Some(Modal::Confirm {
                            text: format!("Point {} back at {main}{drop}?", r.tree.label()),
                            then: Pending::Share(self.sel),
                            alt: None,
                        });
                    }
                }
            }
        }
        Ok(())
    }

    fn no_db(&self) -> (String, Color) {
        (format!("no [site.db] for {} in {}", self.site().name, tilde(&crate::config::path())), Color::Yellow)
    }

    /// Yes on the open dialog.
    fn confirm(&mut self, term: &mut DefaultTerminal) -> Result<()> {
        match self.modal.take() {
            Some(Modal::Confirm { then: Pending::Remove(i, force, delete_branch), .. }) => {
                let site = self.site();
                let trees: Vec<Tree> = self.rows.iter().map(|r| r.tree.clone()).collect();
                let tree = trees[i].clone();
                let what = if delete_branch { "removing the worktree and its branch" } else { "removing the worktree" };
                self.show_busy(term, format!("{what} {}…", tree.label()));
                self.msg = match crate::remove(&self.cfg, &site, &trees, &tree, force, false, delete_branch) {
                    Ok(done) => (done.join(" · "), Color::Green),
                    Err(e) => (format!("{e:#}"), Color::Red),
                };
                self.load();
                self.busy = None;
            }
            Some(Modal::Confirm { then: Pending::Refresh(i), .. }) => {
                self.sel = i;
                self.with_tree(term, true, |site, main, tree| db::isolate(site, main, tree, true).map(|_| ()))?;
            }
            Some(Modal::Confirm { then: Pending::Share(i), .. }) => {
                let site = self.site();
                let tree = self.rows[i].tree.clone();
                self.show_busy(term, format!("pointing {} back at the main database…", tree.label()));
                let res = self.main().and_then(|main| db::share(&site, &main, &tree, false));
                self.msg = match res {
                    Ok(Some(d)) => (format!("{} uses the main database again; dropped {d}", tree.label()), Color::Green),
                    Ok(None) => (format!("{} uses the main database again", tree.label()), Color::Green),
                    Err(e) => (format!("{e:#}"), Color::Red),
                };
                self.load();
                self.busy = None;
            }
            Some(Modal::Confirm { then: Pending::Drop(names), .. }) => {
                let site = self.site();
                self.show_busy(term, format!("dropping {} database(s)…", names.len()));
                let res = self.main().and_then(|main| {
                    let d = db::Db::new(&site, &main)?.context("no [site.db]")?;
                    let conn = d.connect()?;
                    for n in &names {
                        conn.drop_db(n)?;
                    }
                    Ok(())
                });
                self.msg = match res {
                    Ok(()) => (format!("dropped {}", names.join(", ")), Color::Green),
                    Err(e) => (format!("{e:#}"), Color::Red),
                };
                self.load();
                self.busy = None;
            }
            Some(Modal::Add { mut draft, fields, focus, .. }) => match self.save_site(&mut draft, &fields) {
                Ok(name) => {
                    self.cfg = crate::config::Config::load()?;
                    self.site = self.cfg.sites.iter().position(|s| s.name == name).unwrap_or(0);
                    self.rows.clear();
                    self.sel = 0;
                    self.offset = 0;
                    self.load();
                    let hint = if draft.linked {
                        String::new()
                    } else {
                        format!(" · the first switch links it in Herd (`herd secure {name}` once for https)")
                    };
                    self.msg = (format!("added {name} to {}{hint}", tilde(&crate::config::path())), Color::Green);
                }
                Err(e) => {
                    self.modal = Some(Modal::Add { draft, fields, focus, error: Some(format!("{e:#}")) });
                }
            },
            Some(Modal::Input { value, clone }) => {
                let site = self.site();
                let branch = value.trim().to_string();
                if branch.is_empty() {
                    return Ok(());
                }
                self.select_branch = Some(branch.clone());
                self.suspended(term, true, move || {
                    let tree = actions::new_tree(&site, &branch, None)?;
                    let trees = trees::list(&site)?;
                    let main = trees.iter().find(|t| t.is_main).context("no main worktree")?;
                    let tree = trees.iter().find(|t| t.root == tree.root).unwrap_or(&tree);
                    if clone {
                        println!("{}", actions::copy_untracked(&site, main, tree, false)?);
                    } else {
                        actions::setup(&site, main, tree)?;
                    }
                    Ok(format!("{} is ready: ⏎ serves it, i gives it its own database", tree.label()))
                })?;
            }
            None => {}
        }
        Ok(())
    }

    /// Draws a "working" box at once, before a slow action blocks the loop.
    fn show_busy(&mut self, term: &mut DefaultTerminal, text: String) {
        self.busy = Some(text);
        let _ = term.draw(|f| self.draw(f));
    }

    /// The third choice (b) on a dialog that has one.
    fn confirm_alt(&mut self, term: &mut DefaultTerminal) -> Result<()> {
        if let Some(Modal::Confirm { text, alt: Some(alt), .. }) = self.modal.take() {
            self.modal = Some(Modal::Confirm { text, then: alt, alt: None });
            return self.confirm(term);
        }
        Ok(())
    }

    /// Writes the add-a-site form to the config. Re-detects copy/clone/db when the repo changed.
    fn save_site(&self, draft: &mut Draft, fields: &[String]) -> Result<String> {
        let split = |s: &str| s.split(';').map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect();
        let repo = fields[1].trim().to_string();
        if repo != draft.repo {
            let fresh = detect::detect(&self.cfg, &crate::config::expand(&repo))?;
            draft.copy = fresh.copy;
            draft.clone = fresh.clone;
            draft.built = fresh.built;
            draft.db = fresh.db;
            draft.linked = fresh.linked;
        }
        draft.name = fields[0].trim().to_string();
        draft.repo = repo;
        draft.app = if fields[2].trim().is_empty() { ".".into() } else { fields[2].trim().to_string() };
        draft.url = fields[3].trim().to_string();
        draft.install = split(&fields[4]);
        draft.build = split(&fields[5]);
        detect::append(draft)?;
        Ok(draft.name.clone())
    }

    fn main(&self) -> Result<Tree> {
        self.rows
            .iter()
            .find(|r| r.tree.is_main)
            .map(|r| r.tree.clone())
            .ok_or_else(|| anyhow::anyhow!("no main worktree"))
    }

    fn open(&mut self, url: String) {
        self.msg = match actions::open(&url) {
            Ok(()) => (format!("opened {url}"), Color::DarkGray),
            Err(e) => (format!("{e:#}"), Color::Red),
        };
    }

    fn switch(&mut self, i: usize) {
        let site = self.site();
        let (tree, info) = (&self.rows[i].tree, &self.rows[i].info);
        self.msg = match crate::switch(&self.cfg, &site, tree) {
            Ok(sw) => {
                let mut m = crate::describe(&self.cfg, &site, tree, &sw);
                let missing = info.missing();
                if missing.is_empty() {
                    (m, Color::Green)
                } else {
                    m += &format!("  ·  missing {}: press s to set it up", missing.join(", "));
                    (m, Color::Yellow)
                }
            }
            Err(e) => (format!("{e:#}"), Color::Red),
        };
        self.read_target();
    }

    /// Leaves the TUI to run `f` with its output in the terminal, then comes back.
    fn suspended(&mut self, term: &mut DefaultTerminal, wait: bool, f: impl FnOnce() -> Result<String>) -> Result<()> {
        disable_raw_mode()?;
        execute!(stdout(), DisableMouseCapture, LeaveAlternateScreen, crossterm::cursor::Show)?;
        let res = f();
        if wait {
            match &res {
                Ok(_) => println!("\n\x1b[32m✓ done\x1b[0m  press Enter to go back"),
                Err(e) => println!("\n\x1b[31m✗ {e:#}\x1b[0m\npress Enter to go back"),
            }
            let mut s = String::new();
            let _ = std::io::stdin().read_line(&mut s);
        }
        enable_raw_mode()?;
        execute!(stdout(), EnterAlternateScreen, EnableMouseCapture)?;
        term.clear()?;
        self.msg = match res {
            Ok(m) if m.is_empty() => (String::new(), Color::Reset),
            Ok(m) => (m, Color::Green),
            Err(e) => (format!("{e:#}"), Color::Red),
        };
        self.load();
        Ok(())
    }

    /// `suspended` for a helper that works on the selected tree.
    fn with_tree(
        &mut self,
        term: &mut DefaultTerminal,
        wait: bool,
        f: impl FnOnce(&Site, &Tree, &Tree) -> Result<()>,
    ) -> Result<()> {
        let site = self.site();
        let tree = self.rows[self.sel].tree.clone();
        let main = self.main();
        self.suspended(term, wait, move || {
            f(&site, &main?, &tree)?;
            Ok(if wait { format!("{}: done", tree.label()) } else { String::new() })
        })
    }

    fn draw(&mut self, f: &mut Frame) {
        let site = self.site();
        let [top, link, list, detail, msg, help] =
            Layout::vertical([Length(1), Length(2), Min(5), Length(5), Length(1), Length(2)]).areas(f.area());

        // Sites
        let [name, tabs] = Layout::horizontal([Length(5), Min(0)]).areas(top);
        f.render_widget(Span::styled(" hop", Style::new().bold().fg(Color::Cyan)), name);
        let titles: Vec<String> =
            self.cfg.sites.iter().enumerate().map(|(i, s)| format!(" {} {} ", i + 1, s.name)).collect();
        self.hits.tabs.clear();
        let mut x = tabs.x;
        for (i, t) in titles.iter().enumerate() {
            let w = Span::raw(t.as_str()).width() as u16;
            self.hits.tabs.push((Rect::new(x, tabs.y, w, 1).intersection(tabs), i));
            x = x.saturating_add(w + 1); // + the " " divider
        }
        f.render_widget(
            Tabs::new(titles)
                .select(self.site)
                .style(Style::new().fg(Color::Gray))
                .highlight_style(Style::new().fg(Color::Black).bg(Color::Cyan).bold())
                .divider(" ")
                .padding("", ""),
            tabs,
        );

        // What the site serves now
        let dim = Style::new().fg(Color::DarkGray);
        let host = format!(" {}.{} ", site.name, self.cfg.tld);
        let mut line = vec![Span::styled(host, Style::new().bold()), Span::raw("→ ")];
        match (&self.target, self.active) {
            (None, _) => line.push(Span::styled("not linked in Herd yet", Style::new().fg(Color::Yellow))),
            (Some(_), Some(i)) => {
                let t = &self.rows[i].tree;
                line.push(Span::styled(t.label(), Style::new().fg(Color::Green).bold()));
                line.push(Span::styled(format!("  {}", t.branch_label()), Style::new().fg(Color::Gray)));
            }
            (Some(p), None) => {
                line.push(Span::styled(tilde(p), Style::new().fg(Color::Yellow)));
                line.push(Span::styled("  (not one of these worktrees)", dim));
            }
        }
        let mut second = vec![Span::styled(format!(" {}", site.open_url(&self.cfg.tld)), dim)];
        if !self.orphans.is_empty() {
            second.push(Span::styled(
                format!(
                    "   ⚠ {} database(s) of removed worktrees: X drops them",
                    self.orphans.len()
                ),
                Style::new().fg(Color::Yellow),
            ));
        }
        f.render_widget(Paragraph::new(vec![Line::from(line), Line::from(second)]), link);

        // Worktrees
        let block = Block::bordered().title(" worktrees ").border_style(dim);
        let inner = list.inner(Margin::new(1, 1));
        self.hits.rows = Rect { y: inner.y + 1, height: inner.height.saturating_sub(1), ..inner };
        if let Some(err) = &self.error {
            f.render_widget(Paragraph::new(err.as_str()).fg(Color::Red).block(block), list);
            self.hits.rows = Rect::default();
        } else {
            let flag = |v: Option<bool>| match v {
                Some(true) => Cell::from(" ✓").fg(Color::Green),
                Some(false) => Cell::from(" ✗").fg(Color::Red),
                None => Cell::from(" –").fg(Color::DarkGray),
            };
            let rows = self.rows.iter().enumerate().map(|(i, r)| {
                let active = self.active == Some(i);
                let mut label = Line::from(Span::styled(
                    r.tree.label(),
                    if active { Style::new().fg(Color::Green).bold() } else { Style::new() },
                ));
                if r.tree.is_main {
                    label.push_span(Span::styled(" main", Style::new().fg(Color::Cyan)));
                }
                let changes = match r.info.changes {
                    0 => Cell::from("–").fg(Color::DarkGray),
                    c => Cell::from(c.to_string()).fg(Color::Yellow),
                };
                let db = match &r.db {
                    DbView::Off | DbView::NoFile => Cell::from("–").fg(Color::DarkGray),
                    DbView::Main => Cell::from("main").fg(Color::DarkGray),
                    DbView::Own(_) => Cell::from("own").fg(Color::Cyan),
                    DbView::Missing(_) => Cell::from("gone").fg(Color::Red),
                    DbView::Other(_) => Cell::from("other").fg(Color::Yellow),
                };
                Row::new(vec![
                    Cell::from(if active { "●" } else { " " }).fg(Color::Green),
                    Cell::from(label),
                    Cell::from(r.tree.branch_label()).fg(Color::Gray),
                    flag(Some(r.info.env)),
                    flag(r.info.vendor),
                    flag(r.info.node),
                    flag(r.info.built),
                    db,
                    changes,
                    Cell::from(r.info.age.clone()).fg(Color::DarkGray),
                ])
            });
            let header = Row::new(["", "tree", "branch", "env", "vendor", "node", "built", "db", "chg", "commit"])
                .style(dim);
            let widths = [
                Length(1),
                Min(16),
                Min(16),
                Length(3),
                Length(6),
                Length(4),
                Length(5),
                Length(5),
                Length(4),
                Length(12),
            ];
            let table = Table::new(rows, widths)
                .header(header)
                .block(block)
                .column_spacing(1)
                .row_highlight_style(Style::new().bg(Color::Rgb(45, 50, 62)))
                .highlight_symbol("› ");
            let mut state = TableState::new().with_offset(self.offset).with_selected(Some(self.sel));
            f.render_stateful_widget(table, list, &mut state);
            self.offset = state.offset();
        }

        // Selected tree
        let details = match self.rows.get(self.sel) {
            Some(r) => {
                let app = r.tree.app.as_deref().map(tilde).unwrap_or_else(|| "no app folder".into());
                let head = &r.tree.head[..r.tree.head.len().min(7)];
                let main = self.db_main.clone().unwrap_or_default();
                let file = site.db.as_ref().map(|d| d.file.clone()).unwrap_or_default();
                let db_line = match (&self.db_err, &r.db) {
                    (_, DbView::Off) => Line::from(Span::styled("database: not managed (no [site.db] in the hop config)", dim)),
                    (_, DbView::NoFile) => Line::from(Span::styled(format!("database: no {file} yet (s sets the tree up)"), dim)),
                    (Some(e), _) => Line::from(Span::styled(format!("database: {e}"), Style::new().fg(Color::Red))),
                    (_, DbView::Main) => Line::from(vec![
                        Span::styled("database ", dim),
                        Span::raw(main),
                        Span::styled(if r.tree.is_main { "" } else { "  (shared with main · i gives it its own)" }, dim),
                    ]),
                    (_, DbView::Own(n)) => Line::from(vec![
                        Span::styled("database ", dim),
                        Span::styled(n.clone(), Style::new().fg(Color::Cyan)),
                        Span::styled(format!("  (own copy of {main} · I shares main again)"), dim),
                    ]),
                    (_, DbView::Missing(n)) => Line::from(vec![
                        Span::styled("database ", dim),
                        Span::styled(n.clone(), Style::new().fg(Color::Red)),
                        Span::styled("  (missing on the server · i copies main into it)", dim),
                    ]),
                    (_, DbView::Other(n)) => Line::from(vec![Span::styled("database ", dim), Span::raw(n.clone())]),
                };
                vec![
                    Line::from(vec![Span::styled("serves ", dim), Span::raw(app)]),
                    Line::from(vec![
                        Span::styled(format!("{head} "), Style::new().fg(Color::Yellow)),
                        Span::raw(r.info.subject.clone()),
                    ]),
                    db_line,
                ]
            }
            None => vec![],
        };
        f.render_widget(Paragraph::new(details).block(Block::bordered().border_style(dim)), detail);

        f.render_widget(Span::styled(format!(" {}", self.msg.0), Style::new().fg(self.msg.1)), msg);

        // Bottom bar: every item is a button
        let git_app = self.cfg.git_app.to_lowercase();
        self.hits.bar.clear();
        for (row, items) in BAR.iter().enumerate() {
            let y = help.y + row as u16;
            if y >= help.bottom() {
                break;
            }
            let mut spans = vec![];
            let mut x = help.x;
            for &(k, label, act) in items.iter() {
                let label = if act == Act::GitApp { git_app.as_str() } else { label };
                let key_style = if act == Act::DropOrphans && !self.orphans.is_empty() {
                    Style::new().fg(Color::Yellow).bold()
                } else {
                    Style::new().fg(Color::Cyan).bold()
                };
                let key = Span::styled(format!(" {k} "), key_style);
                let text = Span::styled(label, dim);
                let w = (key.width() + text.width()) as u16;
                self.hits.bar.push((Rect::new(x, y, w, 1).intersection(help), act));
                x = x.saturating_add(w);
                spans.push(key);
                spans.push(text);
            }
            f.render_widget(Line::from(spans), Rect { y, height: 1, ..help });
        }

        self.draw_modal(f);
    }

    fn draw_modal(&mut self, f: &mut Frame) {
        if let Some(text) = &self.busy {
            let area = f.area();
            let width = (Span::raw(text.as_str()).width() as u16 + 6).min(area.width.saturating_sub(4)).max(20);
            let r = Rect::new(area.x + (area.width.saturating_sub(width)) / 2, area.y + area.height.saturating_sub(5) / 2, width, 5.min(area.height));
            f.render_widget(Clear, r);
            let block = Block::bordered().title(" working ").border_style(Style::new().fg(Color::Yellow));
            let inner = block.inner(r);
            f.render_widget(block, r);
            f.render_widget(Paragraph::new(format!("\n {text}")).wrap(Wrap { trim: false }), inner);
            self.hits.yes = Rect::default();
            self.hits.no = Rect::default();
            self.hits.alt = Rect::default();
            return;
        }
        let Some(modal) = &self.modal else {
            self.hits.yes = Rect::default();
            self.hits.no = Rect::default();
            return;
        };
        if let Modal::Add { draft, fields, focus, error } = modal {
            let (draft, fields, focus, error) = (draft.clone(), fields.clone(), *focus, error.clone());
            self.draw_add(f, &draft, &fields, focus, error.as_deref());
            return;
        }
        self.hits.fields.clear();
        let site = self.site();
        let mut alt_label: Option<&str> = None;
        let (title, body, yes, no) = match modal {
            Modal::Confirm { text, alt: Some(_), .. } => {
                alt_label = Some(" b  delete branch too ");
                (" confirm ".to_string(), text.clone(), " y  keep branch ", " n  cancel ")
            }
            Modal::Confirm { text, .. } => (" confirm ".to_string(), text.clone(), " y  yes ", " n  no "),
            Modal::Add { .. } => unreachable!(),
            Modal::Input { value, clone } => {
                let base = actions::default_base(&site).unwrap_or_else(|| "HEAD".into());
                let then = if *clone {
                    "then copies every gitignored file of the main checkout into it\n(vendor, node_modules, .env, storage…), so it needs no setup"
                } else {
                    "then gets set up (config, dependencies, build)"
                };
                let (hint, ok) = actions::branch_hint(&site, value);
                let hint = if value.trim().is_empty() { format!("a new branch starts from {base}") } else { hint };
                let mark = if ok { "" } else { "✗ " };
                (
                    format!(" {} {} worktree ", if *clone { "clone a" } else { "new" }, site.name),
                    format!("branch: {value}█\n{mark}{hint}\n\nthe worktree {then}"),
                    " ⏎  create ",
                    " esc  cancel ",
                )
            }
        };
        let area = f.area();
        let width = area.width.saturating_sub(4).min(76);
        // Count wrapped lines too, so the text never pushes into the buttons.
        let inner_w = width.saturating_sub(2).max(1) as usize;
        let lines: u16 = body.lines().map(|l| Span::raw(l).width().max(1).div_ceil(inner_w) as u16).sum();
        let height = (lines + 4).min(area.height);
        let r = Rect::new(area.x + (area.width - width) / 2, area.y + (area.height.saturating_sub(height)) / 2, width, height);
        f.render_widget(Clear, r);
        let block = Block::bordered().title(title).border_style(Style::new().fg(Color::Cyan));
        let inner = block.inner(r);
        f.render_widget(block, r);
        let [text, buttons] = Layout::vertical([Min(1), Length(1)]).areas(inner);
        f.render_widget(Paragraph::new(body).wrap(Wrap { trim: false }), text);
        let yes_w = Span::raw(yes).width() as u16;
        let no_w = Span::raw(no).width() as u16;
        let mut x = buttons.x + 1;
        self.hits.yes = Rect::new(x, buttons.y, yes_w, 1).intersection(buttons);
        x += yes_w + 2;
        self.hits.alt = Rect::default();
        if let Some(a) = alt_label {
            let w = Span::raw(a).width() as u16;
            self.hits.alt = Rect::new(x, buttons.y, w, 1).intersection(buttons);
            f.render_widget(Span::styled(a, Style::new().fg(Color::Black).bg(Color::Yellow).bold()), self.hits.alt);
            x += w + 2;
        }
        self.hits.no = Rect::new(x, buttons.y, no_w, 1).intersection(buttons);
        f.render_widget(Span::styled(yes, Style::new().fg(Color::Black).bg(Color::Cyan).bold()), self.hits.yes);
        f.render_widget(Span::styled(no, Style::new().fg(Color::Black).bg(Color::Gray)), self.hits.no);
    }

    fn draw_add(&mut self, f: &mut Frame, draft: &Draft, fields: &[String], focus: usize, error: Option<&str>) {
        let area = f.area();
        let width = area.width.saturating_sub(4).min(96);
        let height = (ADD_FIELDS.len() as u16 + 9).min(area.height);
        let r = Rect::new(area.x + (area.width - width) / 2, area.y + area.height.saturating_sub(height) / 2, width, height);
        f.render_widget(Clear, r);
        let block = Block::bordered().title(" add a site ").border_style(Style::new().fg(Color::Cyan));
        let inner = block.inner(r);
        f.render_widget(block, r);
        let dim = Style::new().fg(Color::DarkGray);
        self.hits.fields.clear();
        for (i, label) in ADD_FIELDS.iter().enumerate() {
            let y = inner.y + i as u16;
            if y >= inner.bottom() {
                break;
            }
            let row = Rect::new(inner.x, y, inner.width, 1);
            self.hits.fields.push(row);
            let focused = i == focus;
            let value = if focused { format!("{}█", fields[i]) } else { fields[i].clone() };
            let hint = match (*label, fields[i].is_empty()) {
                ("url", true) => "  optional, e.g. your tunnel; default https://<name>.test",
                ("name", _) if draft.linked => "  (Herd link exists)",
                _ => "",
            };
            let style = if focused { Style::new().bg(Color::Rgb(45, 50, 62)) } else { Style::new() };
            f.render_widget(
                Line::from(vec![
                    Span::styled(format!(" {label:<8} "), if focused { Style::new().fg(Color::Cyan).bold() } else { dim }),
                    Span::raw(value),
                    Span::styled(hint, dim),
                ])
                .style(style),
                row,
            );
        }
        let mut also = vec![];
        if !draft.copy.is_empty() {
            also.push(format!("copies {}", draft.copy.join(", ")));
        }
        if !draft.clone.is_empty() {
            also.push(format!("clones {}", draft.clone.join(", ")));
        }
        also.push(match &draft.db {
            Some(d) => format!("database: {} in {}", d.name, d.file),
            None => "no database settings found (add [site.db] later)".into(),
        });
        let y = inner.y + ADD_FIELDS.len() as u16 + 1;
        let notes = vec![
            Line::from(Span::styled(format!(" also {}", also.join(" · ")), dim)),
            Line::from(Span::styled(" ⇥/↑↓ move between fields · install and build take several commands split by ;", dim)),
            match error {
                Some(e) => Line::from(Span::styled(format!(" {e}"), Style::new().fg(Color::Red))),
                None => Line::from(""),
            },
        ];
        f.render_widget(Paragraph::new(notes).wrap(Wrap { trim: false }), Rect::new(inner.x, y, inner.width, 3).intersection(inner));
        let by = inner.bottom().saturating_sub(1);
        let (yes, no) = (" ⏎  save ", " esc  cancel ");
        let yes_w = Span::raw(yes).width() as u16;
        let no_w = Span::raw(no).width() as u16;
        self.hits.yes = Rect::new(inner.x + 1, by, yes_w, 1).intersection(inner);
        self.hits.no = Rect::new(inner.x + 3 + yes_w, by, no_w, 1).intersection(inner);
        f.render_widget(Span::styled(yes, Style::new().fg(Color::Black).bg(Color::Cyan).bold()), self.hits.yes);
        f.render_widget(Span::styled(no, Style::new().fg(Color::Black).bg(Color::Gray)), self.hits.no);
    }
}
