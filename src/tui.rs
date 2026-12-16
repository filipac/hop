use crate::actions;
use crate::config::{tilde, Config, Site};
use crate::herd;
use crate::trees::{self, Info, Tree};
use anyhow::Result;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::layout::Constraint::{Length, Min};
use ratatui::layout::{Margin, Position};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Cell, Paragraph, Row, Table, TableState, Tabs};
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
    let res = App::new(cfg).run(&mut term);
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
    Open,
    OpenLocal,
    GitApp,
    Shell,
    Refresh,
    NextSite,
    Quit,
}

/// The bottom bar: key, label, action. Each item is also a button.
const BAR: &[(&str, &str, Act)] = &[
    ("⏎", "switch", Act::Switch),
    ("m", "main", Act::Main),
    ("s", "setup", Act::Setup),
    ("e", "env", Act::Env),
    ("d", "deps", Act::Deps),
    ("b", "build", Act::Build),
    ("o", "open", Act::Open),
    ("O", ".test", Act::OpenLocal),
    ("f", "", Act::GitApp), // label: the git app's name
    ("t", "shell", Act::Shell),
    ("r", "refresh", Act::Refresh),
    ("⇥", "site", Act::NextSite),
    ("q", "quit", Act::Quit),
];

struct Entry {
    tree: Tree,
    info: Info,
    app: Option<PathBuf>, // canonical, to compare with the link target
}

/// Where things were drawn in the last frame, for mouse clicks.
#[derive(Default)]
struct Hits {
    tabs: Vec<(Rect, usize)>,
    rows: Rect,
    bar: Vec<(Rect, Act)>,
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
    msg: (String, Color),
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
            msg: ("double-click a tree to switch to it".into(), Color::DarkGray),
            hits: Hits::default(),
            last_click: None,
            quit: false,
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
                        Entry { tree, info, app }
                    })
                    .collect();
                self.error = None;
            }
            Err(e) => {
                self.rows.clear();
                self.error = Some(format!("{e:#}"));
            }
        }
        self.read_target();
        self.sel = keep
            .and_then(|k| self.rows.iter().position(|r| r.tree.root == k))
            .or(self.active)
            .unwrap_or(0);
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
                match event::read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => self.key(k, term)?,
                    Event::Mouse(m) => self.mouse(m, term)?,
                    _ => {}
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
        let n = self.rows.len();
        let sites = self.cfg.sites.len();
        let act = match k.code {
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => Act::Quit,
            KeyCode::Char('q') | KeyCode::Esc => Act::Quit,
            KeyCode::Enter => Act::Switch,
            KeyCode::Char('m') => Act::Main,
            KeyCode::Char('s') => Act::Setup,
            KeyCode::Char('e') => Act::Env,
            KeyCode::Char('d') => Act::Deps,
            KeyCode::Char('b') => Act::Build,
            KeyCode::Char('o') => Act::Open,
            KeyCode::Char('O') => Act::OpenLocal,
            KeyCode::Char('f') => Act::GitApp,
            KeyCode::Char('t') => Act::Shell,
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

    /// Wheel moves the selection; a click selects a tree, a double-click switches to it;
    /// clicks on a site tab or a bottom-bar item do what their key does.
    fn mouse(&mut self, m: MouseEvent, term: &mut DefaultTerminal) -> Result<()> {
        let n = self.rows.len();
        let pos = Position::new(m.column, m.row);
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
            _ if self.rows.is_empty() => {}
            Act::Switch => self.switch(self.sel),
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
        }
        Ok(())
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

    /// Leaves the TUI to run a helper with its output in the terminal, then comes back.
    fn with_tree(
        &mut self,
        term: &mut DefaultTerminal,
        wait: bool,
        f: impl FnOnce(&Site, &Tree, &Tree) -> Result<()>,
    ) -> Result<()> {
        let site = self.site();
        let tree = self.rows[self.sel].tree.clone();
        let main = self.main();
        disable_raw_mode()?;
        execute!(stdout(), DisableMouseCapture, LeaveAlternateScreen, crossterm::cursor::Show)?;
        let res = main.and_then(|main| f(&site, &main, &tree));
        if wait {
            match &res {
                Ok(()) => println!("\n\x1b[32m✓ done\x1b[0m  press Enter to go back"),
                Err(e) => println!("\n\x1b[31m✗ {e:#}\x1b[0m\npress Enter to go back"),
            }
            let mut s = String::new();
            let _ = std::io::stdin().read_line(&mut s);
        }
        enable_raw_mode()?;
        execute!(stdout(), EnterAlternateScreen, EnableMouseCapture)?;
        term.clear()?;
        self.msg = match res {
            Ok(()) if wait => (format!("{}: done", tree.label()), Color::Green),
            Ok(()) => (String::new(), Color::Reset),
            Err(e) => (format!("{e:#}"), Color::Red),
        };
        self.load();
        Ok(())
    }

    fn draw(&mut self, f: &mut Frame) {
        let site = self.site();
        let [top, link, list, detail, msg, help] =
            Layout::vertical([Length(1), Length(2), Min(5), Length(4), Length(1), Length(1)]).areas(f.area());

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
                line.push(Span::styled("  (not one of these worktrees)", Style::new().fg(Color::DarkGray)));
            }
        }
        let url = Line::from(Span::styled(
            format!(" {}", site.open_url(&self.cfg.tld)),
            Style::new().fg(Color::DarkGray),
        ));
        f.render_widget(Paragraph::new(vec![Line::from(line), url]), link);

        // Worktrees
        let block = Block::bordered().title(" worktrees ").border_style(Style::new().fg(Color::DarkGray));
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
                Row::new(vec![
                    Cell::from(if active { "●" } else { " " }).fg(Color::Green),
                    Cell::from(label),
                    Cell::from(r.tree.branch_label()).fg(Color::Gray),
                    flag(Some(r.info.env)),
                    flag(r.info.vendor),
                    flag(r.info.node),
                    flag(r.info.built),
                    changes,
                    Cell::from(r.info.age.clone()).fg(Color::DarkGray),
                ])
            });
            let header = Row::new(["", "tree", "branch", "env", "vendor", "node", "built", "chg", "commit"])
                .style(Style::new().fg(Color::DarkGray));
            let widths = [Length(1), Min(16), Min(16), Length(3), Length(6), Length(4), Length(5), Length(4), Length(12)];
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
        let dim = Style::new().fg(Color::DarkGray);
        let details = match self.rows.get(self.sel) {
            Some(r) => {
                let app = r.tree.app.as_deref().map(tilde).unwrap_or_else(|| "no app folder".into());
                let head = &r.tree.head[..r.tree.head.len().min(7)];
                vec![
                    Line::from(vec![Span::styled("serves ", dim), Span::raw(app)]),
                    Line::from(vec![
                        Span::styled(format!("{head} "), Style::new().fg(Color::Yellow)),
                        Span::raw(r.info.subject.clone()),
                    ]),
                ]
            }
            None => vec![],
        };
        f.render_widget(
            Paragraph::new(details).block(Block::bordered().border_style(Style::new().fg(Color::DarkGray))),
            detail,
        );

        f.render_widget(Span::styled(format!(" {}", self.msg.0), Style::new().fg(self.msg.1)), msg);

        // Bottom bar: every item is a button
        let git_app = self.cfg.git_app.to_lowercase();
        let mut spans = vec![];
        self.hits.bar.clear();
        let mut x = help.x;
        for &(k, label, act) in BAR {
            let label = if act == Act::GitApp { git_app.as_str() } else { label };
            let key = Span::styled(format!(" {k} "), Style::new().fg(Color::Cyan).bold());
            let text = Span::styled(label, dim);
            let w = (key.width() + text.width()) as u16;
            self.hits.bar.push((Rect::new(x, help.y, w, 1).intersection(help), act));
            x = x.saturating_add(w);
            spans.push(key);
            spans.push(text);
        }
        f.render_widget(Line::from(spans), help);
    }
}
