//! `lyon-ctl` with no command: an interactive interface over all VMs, after
//! reims-ctl's. A list of the VMs and the selected one's details; keys start,
//! stop, open and edit them. Starting, stopping, creating and the like run on
//! threads of their own and report their steps (`report::to`), so the
//! interface never waits on them; the VMs' states are read again every second.

use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Clear, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};

use crate::config::{DisplayKind, InstallState, VmConfig, refresh_label};
use crate::edition::Edition;
use crate::form::{Field, Form, Outcome, wrap_count};
use crate::paths::{self, Paths};
use crate::settings::{self, Change, NewVm};
use crate::{doctor, report, vm};

pub fn run(paths: Paths) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!(
            "lyon-ctl without a command opens an interactive interface, which needs a terminal; \
             `lyon-ctl --help` lists the commands"
        );
    }
    let mut app = App::new(paths);
    let mut terminal = ratatui::init();
    let result = app.run(&mut terminal);
    ratatui::restore();
    app.wait_for_works();
    result
}

/// A VM as the list shows it.
struct VmRow {
    name: String,
    cfg: Result<VmConfig, String>,
    pid: Option<i32>,
    /// The refresh rate its display was given at its start, while it runs.
    refresh: Option<u32>,
    /// Its disk's size on the host.
    disk_bytes: Option<u64>,
}

/// What a thread of the interface does with a VM.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Job {
    Create,
    Start,
    /// Waits for Windows Setup to finish in a running VM, then takes the
    /// install media out (`vm::start` on a running VM).
    Setup,
    View,
    Stop,
    PowerOff,
    GuestTools,
    Eject,
}

impl Job {
    fn label(self) -> &'static str {
        match self {
            Job::Create => "creating…",
            Job::Start => "starting…",
            Job::Setup => "Windows Setup",
            Job::View => "opening window…",
            Job::Stop => "shutting down…",
            Job::PowerOff => "powering off…",
            Job::GuestTools => "installing tools…",
            Job::Eject => "ejecting…",
        }
    }

    /// Whether quitting waits for it, as it changes the VM's files or
    /// starts its processes: stopped half-way it would leave them half done.
    /// The others only wait on the VM, which goes on without lyon-ctl.
    fn waited_for(self) -> bool {
        !matches!(self, Job::Setup | Job::Stop | Job::PowerOff)
    }
}

struct Work {
    vm: String,
    job: Job,
    handle: Option<JoinHandle<()>>,
}

enum Msg {
    Step { id: u64, line: String },
    Done { id: u64, result: Result<(), String> },
    Guest { vm: String, os: Result<String, String> },
}

/// What can be done with a VM, each with its key, in its menu's order.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Command {
    Start,
    View,
    Stop,
    PowerOff,
    Edit,
    GuestTools,
    Eject,
    Logs,
    Script,
}

const COMMANDS: [(Command, char, &str); 9] = [
    (Command::Start, 's', "Start"),
    (Command::View, 'v', "Open its window"),
    (Command::Stop, 'x', "Shut down"),
    (Command::PowerOff, 'K', "Power off…"),
    (Command::Edit, 'e', "Edit settings…"),
    (Command::GuestTools, 'g', "Install guest tools"),
    (Command::Eject, 'E', "Take the install media out…"),
    (Command::Logs, 'l', "Logs"),
    (Command::Script, 'c', "Show its QEMU command"),
];

impl Command {
    fn of_key(k: char) -> Option<Command> {
        COMMANDS.iter().find(|c| c.1 == k).map(|c| c.0)
    }

    /// Whether it runs on a thread: then one per VM at a time.
    fn is_work(self) -> bool {
        !matches!(self, Command::Edit | Command::Logs | Command::Script)
    }
}

/// Whether `cmd` can be done with the VM as it is, or why not.
fn available(row: &VmRow, cmd: Command) -> Result<(), String> {
    let name = &row.name;
    let running = row.pid.is_some();
    let cfg = match (&row.cfg, cmd) {
        (_, Command::Logs) => return Ok(()),
        (Err(e), _) => return Err(format!("{name}'s settings do not load: {e}")),
        (Ok(cfg), _) => cfg,
    };
    let need_running = || if running { Ok(()) } else { Err(format!("{name} is not running")) };
    match cmd {
        Command::Start if running => Err(format!("{name} is already running")),
        Command::View => {
            need_running()?;
            if cfg.display.kind != DisplayKind::Lyon {
                return Err(format!("{name} runs with display {:?}, which has no lyon window", cfg.display.kind));
            }
            Ok(())
        }
        Command::Stop | Command::PowerOff => need_running(),
        Command::GuestTools => {
            need_running()?;
            if cfg.install != InstallState::Installed {
                return Err(format!("Windows is not set up in {name} yet: Setup puts the guest tools in"));
            }
            Ok(())
        }
        Command::Eject if cfg.installer.is_none() && cfg.setup_media.is_none() => {
            Err(format!("{name} has no install media"))
        }
        _ => Ok(()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Level {
    Info,
    Ok,
    Warn,
    Error,
}

enum FormKind {
    Create,
    /// The settings as the form opened with them.
    Edit { vm: String, was: Change },
}

enum Action {
    Quit,
    PowerOff(String),
    Eject(String),
}

enum Overlay {
    Form(FormKind, Form),
    /// Help, a script, the doctor's checks, or a VM's logs (`logs`: the VM,
    /// its log files and which shows), scrolled to `scroll`.
    Text { title: String, lines: Vec<String>, scroll: usize, logs: Option<(String, Vec<PathBuf>, usize)> },
    Confirm { title: String, body: Vec<String>, yes: &'static str, choice: usize, action: Action },
    Menu { vm: String, choice: usize },
}

struct App {
    paths: Paths,
    rows: Vec<VmRow>,
    table: TableState,
    overlay: Option<Overlay>,
    status: Option<(String, Level)>,
    works: BTreeMap<u64, Work>,
    next_id: u64,
    /// Each VM's last work's steps.
    steps: BTreeMap<String, Vec<String>>,
    /// Each running VM's Windows, as its guest agent last named it.
    guest: BTreeMap<String, (Instant, Result<String, String>)>,
    probing: BTreeSet<String>,
    /// The VMs whose Setup this run of the interface has waited for: once each.
    watched: BTreeSet<String>,
    /// A new VM's form as last submitted, to open again if creating fails.
    last_new: Option<(NewVm, bool)>,
    host_stack: Result<(), String>,
    qemu: Option<String>,
    hostname: String,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    last_reload: Instant,
    /// The rows a text view showed last, its page, and the rows of its text.
    text_rows: usize,
    text_total: usize,
    select: Option<String>,
    quit: bool,
}

impl App {
    fn new(paths: Paths) -> App {
        let (tx, rx) = channel();
        let mut app = App {
            host_stack: vm::check_host_stack(&paths).map_err(|e| format!("{e:#}")),
            qemu: vm::qemu_version(&paths),
            hostname: std::fs::read_to_string("/proc/sys/kernel/hostname")
                .map(|h| h.trim().to_string())
                .unwrap_or_default(),
            paths,
            rows: Vec::new(),
            table: TableState::default(),
            overlay: None,
            status: None,
            works: BTreeMap::new(),
            next_id: 1,
            steps: BTreeMap::new(),
            guest: BTreeMap::new(),
            probing: BTreeSet::new(),
            watched: BTreeSet::new(),
            last_new: None,
            tx,
            rx,
            last_reload: Instant::now(),
            text_rows: 20,
            text_total: 0,
            select: None,
            quit: false,
        };
        app.reload();
        app
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            terminal.draw(|f| self.draw(f))?;
            if event::poll(Duration::from_millis(200))?
                && let Event::Key(k) = event::read()?
                && k.kind == KeyEventKind::Press
            {
                self.key(k);
            }
            self.drain();
            if self.last_reload.elapsed() >= Duration::from_secs(1) {
                self.reload();
            }
        }
        Ok(())
    }

    fn drain(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            self.message(m);
        }
    }

    // -----------------------------------------------------------------------
    // State

    fn read_row(&self, name: String) -> VmRow {
        let dir = self.paths.vm_dir(&name);
        let cfg = VmConfig::load(&dir).map_err(|e| format!("{e:#}"));
        let disk_bytes = cfg
            .as_ref()
            .ok()
            .and_then(|c| std::fs::metadata(dir.join(&c.disk)).ok())
            .map(|m| m.blocks() * 512);
        let pid = vm::running_pid(&self.paths, &name);
        let refresh = pid.and_then(|_| vm::running_refresh(&self.paths, &name));
        VmRow { name, cfg, pid, refresh, disk_bytes }
    }

    /// Reads the VMs again, keeping the selection on the same VM, and starts
    /// what runs by itself: the wait for Windows Setup in each running VM
    /// that has not finished it, and asking each running guest its Windows.
    fn reload(&mut self) {
        let selected = self.selected().map(|r| r.name.clone());
        let index = self.table.selected().unwrap_or(0);
        self.rows = vm::names(&self.paths).into_iter().map(|n| self.read_row(n)).collect();
        let want = self.select.take().or(selected);
        let i = want
            .and_then(|w| self.rows.iter().position(|r| r.name == w))
            .or((!self.rows.is_empty()).then(|| index.min(self.rows.len() - 1)));
        self.table.select(i);
        self.last_reload = Instant::now();

        // A thread that ended without saying so (it panicked).
        let dead: Vec<u64> = self
            .works
            .iter()
            .filter(|(_, w)| w.handle.as_ref().is_some_and(|h| h.is_finished()))
            .map(|(id, _)| *id)
            .collect();
        for id in dead {
            self.drain();
            if self.works.contains_key(&id) {
                self.message(Msg::Done { id, result: Err("lyon-ctl's work stopped unexpectedly".into()) });
            }
        }

        let running: Vec<(String, bool)> = self
            .rows
            .iter()
            .filter(|r| r.pid.is_some())
            .filter_map(|r| r.cfg.as_ref().ok().map(|c| (r.name.clone(), c.install != InstallState::Installed)))
            .collect();
        self.guest.retain(|n, _| running.iter().any(|(r, _)| r == n));
        for (name, setting_up) in running {
            if self.has_work(&name) {
                continue;
            }
            if setting_up && !self.watched.contains(&name) {
                self.watched.insert(name.clone());
                let n = name.clone();
                self.spawn(&name, Job::Setup, move |p| {
                    vm::start(p, &n, &vm::StartOptions { wait_for_install: true })
                });
            } else if !setting_up
                && !self.probing.contains(&name)
                && self.guest.get(&name).is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(30))
            {
                self.probe(&name);
            }
        }
    }

    /// Asks a running guest's agent for its Windows, on a thread.
    fn probe(&mut self, name: &str) {
        self.probing.insert(name.to_string());
        let (tx, paths, vm) = (self.tx.clone(), self.paths.clone(), name.to_string());
        std::thread::spawn(move || {
            let os = vm::guest_os(&paths, &vm, Duration::from_secs(2)).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Guest { vm, os });
        });
    }

    fn selected(&self) -> Option<&VmRow> {
        self.table.selected().and_then(|i| self.rows.get(i))
    }

    fn row(&self, name: &str) -> Option<&VmRow> {
        self.rows.iter().find(|r| r.name == name)
    }

    fn has_work(&self, name: &str) -> bool {
        self.works.values().any(|w| w.vm == name)
    }

    /// The work that keeps another from starting on the VM: any but the wait
    /// for Setup, which a stop may end.
    fn busy(&self, name: &str) -> Option<Job> {
        self.works.values().find(|w| w.vm == name && w.job != Job::Setup).map(|w| w.job)
    }

    fn set_status(&mut self, s: impl Into<String>, level: Level) {
        self.status = Some((s.into(), level));
    }

    // -----------------------------------------------------------------------
    // Work on threads

    fn spawn(&mut self, name: &str, job: Job, f: impl FnOnce(&Paths) -> Result<()> + Send + 'static) {
        let id = self.next_id;
        self.next_id += 1;
        if job != Job::Setup {
            self.steps.insert(name.to_string(), Vec::new());
        }
        let (tx, paths) = (self.tx.clone(), self.paths.clone());
        let handle = std::thread::Builder::new()
            .name(format!("{name} {job:?}"))
            .spawn(move || {
                let steps = tx.clone();
                report::to(move |line| {
                    let _ = steps.send(Msg::Step { id, line: line.to_string() });
                });
                let result = f(&paths).map_err(|e| format!("{e:#}"));
                let _ = tx.send(Msg::Done { id, result });
            });
        match handle {
            Ok(h) => {
                self.works.insert(id, Work { vm: name.to_string(), job, handle: Some(h) });
                if job != Job::Setup {
                    self.set_status(format!("{name}: {}", job.label()), Level::Info);
                }
            }
            Err(e) => self.set_status(format!("{name}: could not start a thread: {e}"), Level::Error),
        }
    }

    fn message(&mut self, m: Msg) {
        match m {
            Msg::Step { id, line } => {
                let Some(w) = self.works.get(&id) else { return };
                let vm = w.vm.clone();
                let steps = self.steps.entry(vm.clone()).or_default();
                steps.push(line.clone());
                if steps.len() > 200 {
                    steps.remove(0);
                }
                self.set_status(format!("{vm}: {line}"), Level::Info);
            }
            Msg::Done { id, result } => {
                let Some(mut w) = self.works.remove(&id) else { return };
                if let Some(h) = w.handle.take() {
                    let _ = h.join();
                }
                self.reload();
                match result {
                    Ok(()) => {
                        let last = self.steps.get(&w.vm).and_then(|s| s.last()).cloned();
                        let text = match w.job {
                            Job::Create if !self.row(&w.vm).is_some_and(|r| r.pid.is_some()) => {
                                format!("Created {}; s starts it", w.vm)
                            }
                            _ => last.unwrap_or_else(|| format!("{}: done", w.vm)),
                        };
                        self.set_status(text, Level::Ok);
                    }
                    Err(e) => {
                        self.steps.entry(w.vm.clone()).or_default().push(e.clone());
                        self.set_status(format!("{}: {e}", w.vm), Level::Error);
                        // A new VM's form opens again, to fix what failed.
                        if w.job == Job::Create
                            && self.overlay.is_none()
                            && self.row(&w.vm).is_none()
                            && let Some((new, start)) = self.last_new.clone()
                        {
                            let mut form = create_form(&new, start);
                            form.error = Some(e);
                            self.overlay = Some(Overlay::Form(FormKind::Create, form));
                        }
                    }
                }
            }
            Msg::Guest { vm, os } => {
                self.probing.remove(&vm);
                self.guest.insert(vm, (Instant::now(), os));
            }
        }
    }

    /// After the interface ends: waits for the works that must not stop
    /// half-way, printing their steps.
    fn wait_for_works(&mut self) {
        let waited = |works: &BTreeMap<u64, Work>| works.values().any(|w| w.job.waited_for());
        if !waited(&self.works) {
            return;
        }
        for w in self.works.values().filter(|w| w.job.waited_for()) {
            println!("Waiting for {}: {}", w.vm, w.job.label());
        }
        println!("(Ctrl-C stops waiting, and leaves that half done)");
        while waited(&self.works) {
            let Ok(m) = self.rx.recv_timeout(Duration::from_millis(500)) else {
                // A thread that ended without saying so.
                self.works.retain(|_, w| !w.handle.as_ref().is_some_and(|h| h.is_finished()));
                continue;
            };
            match m {
                Msg::Step { id, line } => {
                    if let Some(w) = self.works.get(&id) {
                        println!("  {}: {line}", w.vm);
                    }
                }
                Msg::Done { id, result } => {
                    if let Some(w) = self.works.remove(&id) {
                        match result {
                            Ok(()) => println!("{}: done", w.vm),
                            Err(e) => println!("{}: {e}", w.vm),
                        }
                    }
                }
                Msg::Guest { .. } => {}
            }
        }
    }

    // -----------------------------------------------------------------------
    // Keys

    fn key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.overlay = None;
            self.ask_quit();
            return;
        }
        match self.overlay.take() {
            Some(o) => self.overlay_key(o, k),
            None => self.main_key(k),
        }
    }

    fn main_key(&mut self, k: KeyEvent) {
        let n = self.rows.len();
        let i = self.table.selected().unwrap_or(0);
        match k.code {
            KeyCode::Char('q') | KeyCode::Esc => self.ask_quit(),
            KeyCode::Down | KeyCode::Char('j') if n > 0 => self.table.select(Some((i + 1).min(n - 1))),
            KeyCode::Up | KeyCode::Char('k') if n > 0 => self.table.select(Some(i.saturating_sub(1))),
            KeyCode::Home if n > 0 => self.table.select(Some(0)),
            KeyCode::End if n > 0 => self.table.select(Some(n - 1)),
            KeyCode::Char('?') | KeyCode::Char('h') | KeyCode::F(1) => {
                self.overlay = Some(text(" lyon-ctl  (Esc close) ", HELP.lines().map(String::from).collect()));
            }
            KeyCode::Char('n') => {
                let new = self.last_new.as_ref().map(|(n, _)| n.clone()).unwrap_or_default();
                let start = self.last_new.as_ref().is_none_or(|(_, s)| *s);
                self.overlay = Some(Overlay::Form(FormKind::Create, create_form(&new, start)));
            }
            KeyCode::Char('r') => {
                self.host_stack = vm::check_host_stack(&self.paths).map_err(|e| format!("{e:#}"));
                self.qemu = vm::qemu_version(&self.paths);
                self.guest.clear();
                self.reload();
                self.set_status("Read the VMs again", Level::Info);
            }
            KeyCode::Char('D') => {
                let lines = doctor::checks(&self.paths)
                    .into_iter()
                    .map(|c| format!("{:<5} {}: {}", c.mark.label(), c.what, c.detail))
                    .collect();
                self.overlay = Some(text(" lyon-ctl doctor  (Esc close) ", lines));
            }
            KeyCode::Enter => match self.selected() {
                Some(r) => self.overlay = Some(Overlay::Menu { vm: r.name.clone(), choice: 0 }),
                None => self.set_status("No VMs yet: n creates one", Level::Warn),
            },
            KeyCode::Char(c) => {
                if let Some(cmd) = Command::of_key(c) {
                    self.command(cmd);
                }
            }
            _ => {}
        }
    }

    fn command(&mut self, cmd: Command) {
        let Some(row) = self.selected() else {
            self.set_status("No VMs yet: n creates one", Level::Warn);
            return;
        };
        let name = row.name.clone();
        if let Err(why) = available(row, cmd) {
            self.set_status(why, Level::Warn);
            return;
        }
        if cmd.is_work()
            && let Some(job) = self.busy(&name)
        {
            self.set_status(format!("{name} is busy: {}", job.label()), Level::Warn);
            return;
        }
        let cfg = row.cfg.as_ref().ok().cloned();
        let running = row.pid.is_some();
        let n = name.clone();
        match cmd {
            Command::Start => {
                self.watched.remove(&name);
                self.spawn(&name, Job::Start, move |p| {
                    vm::start(p, &n, &vm::StartOptions { wait_for_install: false })
                });
            }
            Command::View => self.spawn(&name, Job::View, move |p| vm::view(p, &n, None)),
            Command::Stop => self.spawn(&name, Job::Stop, move |p| vm::stop(p, &n, false, None)),
            Command::GuestTools => self.spawn(&name, Job::GuestTools, move |p| vm::guest_tools(p, &n)),
            Command::PowerOff => {
                self.overlay = Some(Overlay::Confirm {
                    title: format!(" Power {name} off? "),
                    body: vec![
                        format!("This cuts {name}'s power at once, like pulling the plug: what is not"),
                        "saved in Windows is lost, and Windows may have to repair its disk.".into(),
                        String::new(),
                        "x shuts Windows down properly instead.".into(),
                    ],
                    yes: "Power off",
                    choice: 1,
                    action: Action::PowerOff(name),
                });
            }
            Command::Eject => {
                let mut body = vec![format!("Takes the Windows installer and setup media out of {name}.")];
                if cfg.as_ref().is_some_and(|c| c.install != InstallState::Installed) {
                    body.push(String::new());
                    body.push("Windows is not set up yet: Setup needs them, and cannot go on without.".into());
                }
                self.overlay = Some(Overlay::Confirm {
                    title: format!(" Eject {name}'s install media? "),
                    body,
                    yes: "Eject",
                    choice: 1,
                    action: Action::Eject(name),
                });
            }
            Command::Edit => {
                if let Some(cfg) = cfg {
                    let was = Change::of(&cfg);
                    let form = edit_form(&name, &was, running);
                    self.overlay = Some(Overlay::Form(FormKind::Edit { vm: name, was }, form));
                }
            }
            Command::Logs => {
                let dir = self.paths.vm_dir(&name).join("logs");
                let files: Vec<PathBuf> = LOGS.iter().map(|f| dir.join(f)).filter(|p| p.exists()).collect();
                if files.is_empty() {
                    self.set_status(format!("{name} has no logs yet"), Level::Warn);
                } else {
                    self.overlay = Some(log_view(&name, files, 0));
                }
            }
            Command::Script => match vm::command_script(&self.paths, &name) {
                Ok(s) => {
                    self.overlay = Some(text(
                        &format!(" {name}: what start runs  (Esc close) "),
                        s.lines().map(String::from).collect(),
                    ))
                }
                Err(e) => self.set_status(format!("{name}: {e:#}"), Level::Error),
            },
        }
    }

    fn ask_quit(&mut self) {
        if self.works.is_empty() {
            self.quit = true;
            return;
        }
        let mut body = Vec::new();
        for w in self.works.values() {
            let then = match w.job {
                Job::Setup => "Setup goes on in Windows; start, or this interface, waits for it again",
                j if j.waited_for() => "lyon-ctl finishes it first",
                _ => "it goes on without lyon-ctl",
            };
            body.push(format!("{}: {} ({then})", w.vm, w.job.label()));
        }
        self.overlay = Some(Overlay::Confirm {
            title: " Quit lyon-ctl? ".into(),
            body,
            yes: "Quit",
            choice: 0,
            action: Action::Quit,
        });
    }

    fn overlay_key(&mut self, o: Overlay, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match o {
            Overlay::Form(kind, mut form) => match form.key(k) {
                Outcome::Stay => self.overlay = Some(Overlay::Form(kind, form)),
                Outcome::Cancel => {}
                Outcome::Submit => self.submit(kind, form),
            },
            Overlay::Text { title, lines, mut scroll, logs } => {
                let page = self.text_rows.max(1);
                let max = self.text_total.saturating_sub(page);
                scroll = scroll.min(max);
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => return,
                    KeyCode::Down | KeyCode::Char('j') => scroll = (scroll + 1).min(max),
                    KeyCode::Up | KeyCode::Char('k') => scroll = scroll.saturating_sub(1),
                    KeyCode::PageDown | KeyCode::Char(' ') => scroll = (scroll + page).min(max),
                    KeyCode::Char('d') if ctrl => scroll = (scroll + page / 2).min(max),
                    KeyCode::PageUp => scroll = scroll.saturating_sub(page),
                    KeyCode::Char('u') if ctrl => scroll = scroll.saturating_sub(page / 2),
                    KeyCode::Home | KeyCode::Char('g') => scroll = 0,
                    KeyCode::End | KeyCode::Char('G') => scroll = max,
                    KeyCode::Tab | KeyCode::Right | KeyCode::BackTab | KeyCode::Left | KeyCode::Char('r')
                        if logs.is_some() =>
                    {
                        let (vm, files, i) = logs.expect("logs");
                        let n = files.len();
                        let i = match k.code {
                            KeyCode::Tab | KeyCode::Right => (i + 1) % n,
                            KeyCode::BackTab | KeyCode::Left => (i + n - 1) % n,
                            _ => i,
                        };
                        self.overlay = Some(log_view(&vm, files, i));
                        return;
                    }
                    _ => {}
                }
                self.overlay = Some(Overlay::Text { title, lines, scroll, logs });
            }
            Overlay::Confirm { title, body, yes, mut choice, action } => match k.code {
                KeyCode::Esc | KeyCode::Char('n') => {}
                KeyCode::Char('y') => self.confirmed(action),
                KeyCode::Enter if choice == 0 => self.confirmed(action),
                KeyCode::Enter => {}
                KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('h' | 'l') => {
                    choice = 1 - choice;
                    self.overlay = Some(Overlay::Confirm { title, body, yes, choice, action });
                }
                _ => self.overlay = Some(Overlay::Confirm { title, body, yes, choice, action }),
            },
            Overlay::Menu { vm, mut choice } => {
                let Some(row) = self.row(&vm) else { return };
                let items = menu_items(row);
                if items.is_empty() {
                    return;
                }
                choice = choice.min(items.len() - 1);
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => {}
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.overlay = Some(Overlay::Menu { vm, choice: (choice + 1) % items.len() })
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.overlay =
                            Some(Overlay::Menu { vm, choice: (choice + items.len() - 1) % items.len() })
                    }
                    KeyCode::Enter => self.command(items[choice].0),
                    KeyCode::Char(c) => match Command::of_key(c) {
                        Some(cmd) => self.command(cmd),
                        None => self.overlay = Some(Overlay::Menu { vm, choice }),
                    },
                    _ => self.overlay = Some(Overlay::Menu { vm, choice }),
                }
            }
        }
    }

    fn confirmed(&mut self, action: Action) {
        match action {
            Action::Quit => self.quit = true,
            Action::PowerOff(name) => {
                if let Some(job) = self.busy(&name).filter(|j| *j != Job::Stop) {
                    self.set_status(format!("{name} is busy: {}", job.label()), Level::Warn);
                    return;
                }
                let n = name.clone();
                self.spawn(&name, Job::PowerOff, move |p| vm::stop(p, &n, true, None));
            }
            Action::Eject(name) => {
                let n = name.clone();
                self.spawn(&name, Job::Eject, move |p| vm::eject(p, &n));
            }
        }
    }

    fn submit(&mut self, kind: FormKind, mut form: Form) {
        match kind {
            FormKind::Create => {
                let (new, start) = new_vm_of(&form);
                self.last_new = Some((new.clone(), start));
                let opts = new.options().and_then(|o| {
                    if self.paths.vm_dir(&o.name).exists() {
                        bail!("{} already exists; pick another name", o.name);
                    }
                    Ok(o)
                });
                match opts {
                    Err(e) => {
                        form.error = Some(format!("{e:#}"));
                        self.overlay = Some(Overlay::Form(FormKind::Create, form));
                    }
                    Ok(opts) => {
                        let name = opts.name.clone();
                        self.select = Some(name.clone());
                        self.watched.remove(&name);
                        let n = name.clone();
                        self.spawn(&name, Job::Create, move |p| {
                            vm::create(p, &opts)?;
                            if start {
                                vm::start(p, &n, &vm::StartOptions { wait_for_install: false })?;
                            }
                            Ok(())
                        });
                    }
                }
            }
            FormKind::Edit { vm, was } => {
                let change = change_of(&form).since(&was);
                if change.is_empty() {
                    self.set_status(format!("Nothing changed in {vm}'s settings"), Level::Info);
                    return;
                }
                let dir = self.paths.vm_dir(&vm);
                let saved = VmConfig::load(&dir).and_then(|mut cfg| {
                    change.apply(&mut cfg)?;
                    cfg.save(&dir)
                });
                match saved {
                    Err(e) => {
                        form.error = Some(format!("{e:#}"));
                        self.overlay = Some(Overlay::Form(FormKind::Edit { vm, was }, form));
                    }
                    Ok(()) => {
                        let running = self.row(&vm).is_some_and(|r| r.pid.is_some());
                        self.reload();
                        self.set_status(
                            format!(
                                "Saved {vm}'s settings{}",
                                if running { "; they apply at its next start" } else { "" }
                            ),
                            Level::Ok,
                        );
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Drawing

    fn draw(&mut self, f: &mut Frame) {
        let area = f.area();
        let width = area.width as usize;
        let status_rows = match &self.status {
            Some((s, _)) if s.chars().count() + 1 > width => 2,
            _ => 1,
        };
        let hints = key_hints();
        let hint_rows = if hints.width() > width { 2 } else { 1 };
        let [header, body, status, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(status_rows),
            Constraint::Length(hint_rows),
        ])
        .areas(area);
        self.draw_header(f, header);
        let [list, detail] = if area.width >= 100 {
            Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(body)
        } else {
            Layout::vertical([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(body)
        };
        self.draw_list(f, list);
        self.draw_detail(f, detail);
        self.draw_status(f, status);
        f.render_widget(Paragraph::new(hints).wrap(Wrap { trim: false }), keys);

        let mut text_rows = None;
        match &mut self.overlay {
            Some(Overlay::Form(_, form)) => form.render(f, area),
            Some(Overlay::Text { title, lines, scroll, .. }) => {
                text_rows = Some(draw_text(f, area, title, lines, scroll));
            }
            Some(Overlay::Confirm { title, body, yes, choice, .. }) => {
                draw_confirm(f, area, title, body, yes, *choice)
            }
            Some(Overlay::Menu { vm, choice }) => match self.rows.iter().find(|r| &r.name == vm) {
                Some(row) => draw_menu(f, area, vm, &menu_items(row), *choice),
                None => self.overlay = None,
            },
            None => {}
        }
        if let Some((rows, total)) = text_rows {
            self.text_rows = rows;
            self.text_total = total;
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let mut spans = vec![
            Span::styled(" lyon-ctl ", Style::new().fg(Color::Black).bg(Color::Cyan).bold()),
            Span::raw(format!("  {} · Windows VMs · ", self.hostname)),
        ];
        spans.push(match (&self.host_stack, &self.qemu) {
            (Ok(()), Some(q)) => Span::styled(q.clone(), Style::new().fg(Color::Green)),
            (Ok(()), None) => Span::styled("QEMU does not run", Style::new().fg(Color::Red).bold()),
            (Err(_), _) => {
                Span::styled("host stack not installed: scripts/install-host.sh", Style::new().fg(Color::Red).bold())
            }
        });
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn draw_list(&mut self, f: &mut Frame, area: Rect) {
        let rows: Vec<Row> = self
            .rows
            .iter()
            .map(|r| {
                let work = self.works.values().filter(|w| w.vm == r.name).map(|w| w.job).min_by_key(|j| *j == Job::Setup);
                let (state, style) = match (work, r.pid, &r.cfg) {
                    (Some(j), ..) => (j.label().to_string(), Style::new().fg(Color::Yellow)),
                    (None, _, Err(_)) => ("broken".into(), Style::new().fg(Color::Red)),
                    (None, Some(_), _) => ("running".into(), Style::new().fg(Color::Green)),
                    (None, None, _) => ("stopped".into(), Style::new().dim()),
                };
                let (windows, cpus, mem) = match &r.cfg {
                    Ok(c) => (vm::install_label(c.install), c.cpus.to_string(), settings::size_label(c.memory_mib)),
                    Err(_) => ("", String::new(), String::new()),
                };
                Row::new(vec![
                    Cell::from(r.name.clone()),
                    Cell::from(state).style(style),
                    Cell::from(windows),
                    Cell::from(cpus),
                    Cell::from(mem),
                ])
            })
            .collect();
        let empty = rows.is_empty();
        let table = Table::new(
            rows,
            [
                Constraint::Min(8),
                Constraint::Length(18),
                Constraint::Length(10),
                Constraint::Length(4),
                Constraint::Length(6),
            ],
        )
        .header(Row::new(vec!["NAME", "STATE", "WINDOWS", "CPUS", "MEMORY"]).style(Style::new().bold().dim()))
        .block(Block::bordered().title(" VMs "))
        .row_highlight_style(Style::new().bg(Color::Indexed(237)).add_modifier(Modifier::BOLD))
        .highlight_symbol("› ");
        f.render_stateful_widget(table, area, &mut self.table);
        if empty {
            let inner = Rect {
                x: area.x + 2,
                y: area.y + 3,
                width: area.width.saturating_sub(4),
                height: 2.min(area.height.saturating_sub(4)),
            };
            f.render_widget(Paragraph::new("No VMs yet. Press n to create one.").dim(), inner);
        }
    }

    fn draw_detail(&self, f: &mut Frame, area: Rect) {
        let Some(r) = self.selected() else {
            f.render_widget(Paragraph::new("").block(Block::bordered().title(" details ")), area);
            return;
        };
        let mut lines: Vec<Line> = Vec::new();
        let dir = self.paths.vm_dir(&r.name);
        match &r.cfg {
            Err(e) => {
                lines.push(Line::from(Span::styled(e.clone(), Style::new().fg(Color::Red))));
                lines.push(Line::from(format!("folder {}", tilde(&dir))));
            }
            Ok(cfg) => {
                let guest = self.guest.get(&r.name).map(|(_, g)| g);
                for (k, v) in describe(r, cfg, guest, &dir) {
                    lines.push(Line::from(vec![Span::styled(format!("{k:<13} "), Style::new().dim()), Span::raw(v)]));
                }
                for (hint, warn) in hints(r, cfg, self.works.values().any(|w| w.vm == r.name && w.job == Job::Setup)) {
                    lines.push(Line::from(""));
                    let style = if warn { Style::new().fg(Color::Yellow) } else { Style::new().fg(Color::Cyan) };
                    lines.push(Line::from(Span::styled(hint, style)));
                }
            }
        }
        if let Err(e) = &self.host_stack {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(e.clone(), Style::new().fg(Color::Red))));
        }
        if let Some(steps) = self.steps.get(&r.name).filter(|s| !s.is_empty()) {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("last", Style::new().dim().bold())));
            for s in &steps[steps.len().saturating_sub(8)..] {
                lines.push(Line::from(Span::styled(s.clone(), Style::new().dim())));
            }
        }
        f.render_widget(
            Paragraph::new(lines)
                .block(Block::bordered().title(format!(" {} ", r.name)))
                .wrap(Wrap { trim: false }),
            area,
        );
    }

    fn draw_status(&self, f: &mut Frame, area: Rect) {
        let Some((s, level)) = &self.status else { return };
        let style = match level {
            Level::Info => Style::new(),
            Level::Ok => Style::new().fg(Color::Green),
            Level::Warn => Style::new().fg(Color::Yellow),
            Level::Error => Style::new().fg(Color::Red),
        };
        f.render_widget(Paragraph::new(Span::styled(format!(" {s}"), style)).wrap(Wrap { trim: true }), area);
    }
}

/// The selected VM's details: a key and its value each.
fn describe(r: &VmRow, cfg: &VmConfig, guest: Option<&Result<String, String>>, dir: &Path) -> Vec<(&'static str, String)> {
    let mut out = vec![(
        "state",
        match r.pid {
            Some(pid) => format!("running (QEMU pid {pid})"),
            None => "stopped".into(),
        },
    )];
    let windows = match (cfg.install, guest) {
        (InstallState::Installed, Some(Ok(os))) => os.clone(),
        (s, _) => vm::install_label(s).to_string(),
    };
    out.push(("Windows", windows));
    out.push(("CPUs", cfg.cpus.to_string()));
    out.push(("memory", settings::size_label(cfg.memory_mib)));
    if let Some(b) = r.disk_bytes {
        out.push(("disk", format!("{:.1} GiB on the host", b as f64 / (1u64 << 30) as f64)));
    }
    let rate = match (cfg.display.refresh_mhz, r.refresh) {
        (0, Some(now)) => format!("the host screen's rate ({} Hz now)", now as f64 / 1000.0),
        (0, None) => "the host screen's rate".into(),
        (m, _) => refresh_label(m),
    };
    let display = match cfg.display.kind {
        DisplayKind::Lyon => format!("lyon window, {} at {rate}", cfg.display.resolution),
        DisplayKind::Gtk => format!("QEMU's GTK window, {}", cfg.display.resolution),
        DisplayKind::Sdl => format!("QEMU's SDL window, {}", cfg.display.resolution),
        DisplayKind::None => "none (no window)".into(),
    };
    out.push(("display", display));
    if cfg.display.kind == DisplayKind::Lyon {
        out.push((
            "window",
            format!(
                "{}, clipboard {}",
                if cfg.display.borderless { "borderless" } else { "windowed" },
                if cfg.display.clipboard { "shared" } else { "kept apart" }
            ),
        ));
    }
    let onoff = |b: bool| if b { "on" } else { "off" };
    out.push((
        "GPU",
        format!(
            "D3D11/12 {}{}, Vulkan {}, {} host memory",
            onoff(cfg.gpu.neptune),
            if cfg.gpu.neptune && cfg.gpu.dxil { " (SM 6)" } else { "" },
            onoff(cfg.gpu.venus),
            settings::size_label(cfg.gpu.hostmem_mib)
        ),
    ));
    out.push((
        "audio",
        if cfg.audio.enabled { format!("on ({})", cfg.audio.backend) } else { "off".into() },
    ));
    if let Some(s) = &cfg.share {
        out.push((
            "shared folder",
            format!("{} as Z:{}", tilde(&s.path), if s.readonly { ", read-only" } else { "" }),
        ));
    }
    out.push(("stop timeout", format!("{} s", cfg.stop_timeout_secs)));
    for (k, v) in &cfg.env {
        out.push(("environment", format!("{k}={v}")));
    }
    if let Some(iso) = &cfg.installer {
        out.push(("installer", tilde(iso)));
    }
    out.push(("folder", tilde(dir)));
    out
}

/// What to do next with the VM, or what is wrong: each with whether it is a
/// warning.
fn hints(r: &VmRow, cfg: &VmConfig, watching_setup: bool) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let running = r.pid.is_some();
    match (cfg.install, running) {
        (InstallState::Pending, false) => out.push((
            "Windows is not set up yet: s starts it, and Setup installs Windows unattended in its \
             window (10 to 20 minutes)."
                .into(),
            false,
        )),
        (InstallState::Installing, false) => {
            out.push(("Windows Setup has not finished: s starts the VM again to go on.".into(), true))
        }
        (InstallState::Installed, _) => {}
        (_, true) if watching_setup => out.push((
            "Windows Setup is running in its window. lyon-ctl waits for its first logon, then takes \
             the install media out; Windows then restarts once."
                .into(),
            false,
        )),
        (_, true) => {}
    }
    if cfg.display.kind != DisplayKind::Lyon {
        out.push((
            format!(
                "Display {:?} has no lyon window: v, the shared clipboard and the mouse for games \
                 need display lyon (e)",
                cfg.display.kind
            ),
            true,
        ));
    }
    out
}

fn menu_items(row: &VmRow) -> Vec<(Command, char, &'static str)> {
    COMMANDS.into_iter().filter(|(c, ..)| available(row, *c).is_ok()).collect()
}

const LOGS: [&str; 6] = ["qemu.log", "viewer.log", "firstlogon.log", "swtpm.log", "qemu.prev.log", "viewer.prev.log"];

fn text(title: &str, lines: Vec<String>) -> Overlay {
    Overlay::Text { title: title.into(), lines, scroll: 0, logs: None }
}

/// A VM's log `files[i]`, its end in view.
fn log_view(vm: &str, files: Vec<PathBuf>, i: usize) -> Overlay {
    let file = &files[i];
    let content = std::fs::read(file).map(|b| String::from_utf8_lossy(&b).into_owned());
    let lines: Vec<String> = match content {
        Ok(t) => {
            let all: Vec<&str> = t.lines().collect();
            all[all.len().saturating_sub(5000)..].iter().map(|l| l.to_string()).collect()
        }
        Err(e) => vec![format!("{}: {e}", file.display())],
    };
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let title = format!(" {vm}: {name}  ({}/{} · Tab next · r again · Esc close) ", i + 1, files.len());
    Overlay::Text { title, lines, scroll: usize::MAX, logs: Some((vm.to_string(), files, i)) }
}

fn create_form(new: &NewVm, start: bool) -> Form {
    // The edition's one in ~/Downloads, for each edition with one there.
    let found: Vec<String> = [Edition::Iot, Edition::Pro]
        .into_iter()
        .filter_map(|e| {
            let what = if e == Edition::Pro { "Pro" } else { "LTSC" };
            settings::find_installer(e).ok().map(|p| format!("{what}: {}", tilde(&p)))
        })
        .collect();
    let found = if found.is_empty() { "none found in ~/Downloads: type its path".into() } else { found.join(" · ") };
    Form::new(
        "New Windows VM",
        "create",
        vec![
            Field::text("name", "Name", &new.name, "1 to 15 letters, digits and dashes. It is also Windows' computer name."),
            Field::text("iso", "Installer", &new.iso, "The Windows 11 Enterprise LTSC ISO (for the LTSC editions) or Windows 11 ISO (for Pro). Empty: the edition's one in ~/Downloads.")
                .placeholder(&found),
            Field::choice(
                "edition",
                "Edition",
                &Edition::ALL.map(|e| e.label()),
                Edition::ALL.iter().position(|e| *e == new.edition).unwrap_or(0),
                "The edition Setup installs. Pro comes from Microsoft's Windows 11 ISO and runs unactivated until you enter your own key.",
            ),
            Field::text("user", "Windows user", &new.user, "The Windows account Setup makes, which logs on by itself. Empty: your user name here.")
                .placeholder(&settings::default_user()),
            Field::text("password", "Password", &new.password, "The account's password. Empty: none.")
                .placeholder("none")
                .secret(),
            Field::text("cpus", "CPUs", &new.cpus, &format!("Virtual CPUs, 2 to {}.", settings::host_cpus())),
            Field::text("memory", "Memory", &new.memory, "e.g. 16G; at least 4G."),
            Field::text("disk", "Disk", &new.disk, "Its disk's size, e.g. 128G; at least 64G. It takes only what Windows writes on the host."),
            Field::text("resolution", "Resolution", &new.resolution, "WIDTHxHEIGHT: the size its window opens at. Windows follows the window's size."),
            Field::text("refresh", "Refresh rate", &new.refresh, "auto: the host screen's, read at each start; or Hz, e.g. 120."),
            Field::text("locale", "Language", &new.locale, "Windows' language and formats, e.g. en-US, en-GB, de-DE."),
            Field::text("keyboard", "Keyboard", &new.keyboard, "Windows' input locale, e.g. 0409:00000409 (US), 0809:00000809 (UK), 0407:00000407 (German)."),
            Field::toggle("gpu_driver", "GPU driver", new.gpu_driver, "viogpu3d, UTM's signed paravirtual GPU driver: D3D11, D3D12 and Vulkan on this host's GPU. Off: Microsoft Basic Display only."),
            Field::toggle("start", "Start it", start, "Start it once it is made: Setup installs Windows unattended in its window, 10 to 20 minutes."),
        ],
    )
}

fn new_vm_of(form: &Form) -> (NewVm, bool) {
    (
        NewVm {
            name: form.text("name"),
            iso: form.text("iso"),
            cpus: form.text("cpus"),
            memory: form.text("memory"),
            disk: form.text("disk"),
            resolution: form.text("resolution"),
            refresh: form.text("refresh"),
            user: form.text("user"),
            password: form.text("password"),
            locale: form.text("locale"),
            keyboard: form.text("keyboard"),
            edition: Edition::ALL[form.index("edition")],
            gpu_driver: form.on("gpu_driver"),
        },
        form.on("start"),
    )
}

const DISPLAYS: [(DisplayKind, &str); 4] = [
    (DisplayKind::Lyon, "lyon window"),
    (DisplayKind::Gtk, "QEMU's GTK window"),
    (DisplayKind::Sdl, "QEMU's SDL window"),
    (DisplayKind::None, "none"),
];

fn edit_form(name: &str, c: &Change, running: bool) -> Form {
    let s = |o: &Option<String>| o.clone().unwrap_or_default();
    let b = |o: Option<bool>| o.unwrap_or(false);
    let display = DISPLAYS.iter().position(|d| Some(d.0) == c.display).unwrap_or(0);
    Form::new(
        format!("{name}'s settings{}", if running { " (from its next start)" } else { "" }),
        "save",
        vec![
            Field::text("cpus", "CPUs", &s(&c.cpus), &format!("Virtual CPUs, 2 to {}.", settings::host_cpus())),
            Field::text("memory", "Memory", &s(&c.memory), "e.g. 16G; at least 4G."),
            Field::text("resolution", "Resolution", &s(&c.resolution), "WIDTHxHEIGHT: the size its window opens at. Windows follows the window's size."),
            Field::text("refresh", "Refresh rate", &s(&c.refresh), "auto: the host screen's, read at each start; or Hz, e.g. 120. Windows reads it only when it starts."),
            Field::choice(
                "display",
                "Display",
                &DISPLAYS.map(|d| d.1),
                display,
                "lyon window: lyon-view, at the screen's refresh rate, borderless or not, with the shared clipboard and the mouse for games. QEMU's windows have none of these.",
            ),
            Field::toggle("borderless", "Borderless", b(c.borderless), "The lyon window fills its screen with no border. Ctrl+Alt+Super+F in the window switches it meanwhile."),
            Field::toggle("clipboard", "Shared clipboard", b(c.clipboard), "Copy on one side, paste on the other: text and images, both ways (lyon-agent in Windows)."),
            Field::toggle("audio", "Audio", b(c.audio), "Windows' sound, through PipeWire."),
            Field::toggle("neptune", "D3D11/D3D12", b(c.neptune), "Neptune: Windows' D3D11 and D3D12 run on this host's DXVK and vkd3d-proton."),
            Field::toggle("dxil", "D3D12 shader model 6", b(c.dxil), "Windows' D3D12 programs get shader model 6 (DXIL shaders), which newer engines need; vkd3d-proton translates them."),
            Field::toggle("venus", "Vulkan", b(c.venus), "Venus: Windows' Vulkan runs on this host's Vulkan driver."),
            Field::text("hostmem", "GPU memory window", &s(&c.hostmem), "Host memory the GPU's resources map into Windows through, e.g. 8G."),
            Field::text("share", "Shared folder", &s(&c.share), "A host folder Windows sees as drive Z:, e.g. ~/Shared, or ~/Shared:ro to keep Windows from changing it; none for no share."),
            Field::text("stop_timeout", "Stop timeout", &s(&c.stop_timeout), "Seconds x waits for Windows to shut down."),
        ],
    )
}

fn change_of(form: &Form) -> Change {
    Change {
        cpus: Some(form.text("cpus")),
        memory: Some(form.text("memory")),
        resolution: Some(form.text("resolution")),
        refresh: Some(form.text("refresh")),
        display: Some(DISPLAYS[form.index("display")].0),
        borderless: Some(form.on("borderless")),
        clipboard: Some(form.on("clipboard")),
        audio: Some(form.on("audio")),
        hostmem: Some(form.text("hostmem")),
        neptune: Some(form.on("neptune")),
        venus: Some(form.on("venus")),
        dxil: Some(form.on("dxil")),
        stop_timeout: Some(form.text("stop_timeout")),
        share: Some(form.text("share")),
        env: Vec::new(),
    }
}

/// `path` with the home folder as `~`.
fn tilde(path: &Path) -> String {
    match paths::home().ok().and_then(|h| path.strip_prefix(h).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn key_hints() -> Line<'static> {
    let keys = [
        ("n", "new"),
        ("Enter", "menu"),
        ("s", "start"),
        ("v", "window"),
        ("x", "shut down"),
        ("e", "edit"),
        ("?", "help"),
        ("q", "quit"),
    ];
    // Non-breaking spaces inside each hint, so a narrow terminal wraps between hints only.
    let mut spans = Vec::new();
    for (k, what) in keys {
        if !spans.is_empty() {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(format!("\u{a0}{k}\u{a0}"), Style::new().fg(Color::Black).bg(Color::DarkGray)));
        spans.push(Span::raw(format!("\u{a0}{what}")));
    }
    Line::from(spans)
}

/// A scrolled text view, its long lines wrapped: the rows it shows (its
/// page) and the rows of all its text.
fn draw_text(f: &mut Frame, area: Rect, title: &str, lines: &[String], scroll: &mut usize) -> (usize, usize) {
    let popup = area.centered(
        Constraint::Length(area.width.saturating_sub(4).max(20)),
        Constraint::Length(area.height.saturating_sub(2).max(5)),
    );
    f.render_widget(Clear, popup);
    let block = Block::bordered().title(Line::from(title.to_string()).bold()).border_style(Style::new().fg(Color::Cyan));
    let inner = block.inner(popup);
    let rows = inner.height as usize;
    let wrapped = wrap_hard(lines, inner.width as usize);
    let total = wrapped.len();
    *scroll = (*scroll).min(total.saturating_sub(rows));
    let shown: Vec<Line> = wrapped.into_iter().skip(*scroll).take(rows).map(Line::from).collect();
    f.render_widget(Paragraph::new(shown).block(block), popup);
    (rows, total)
}

/// `lines` cut into rows of `width` characters at most.
fn wrap_hard(lines: &[String], width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for line in lines {
        let chars: Vec<char> = line.replace('\t', "    ").chars().collect();
        if chars.is_empty() {
            out.push(String::new());
        }
        out.extend(chars.chunks(width).map(|c| c.iter().collect::<String>()));
    }
    out
}

fn draw_confirm(f: &mut Frame, area: Rect, title: &str, body: &[String], yes: &str, choice: usize) {
    let width = body.iter().map(|l| l.chars().count()).max().unwrap_or(0).max(title.len()).max(30) as u16 + 6;
    let width = width.min(area.width.saturating_sub(2));
    let body_rows: usize = body.iter().map(|l| wrap_count(l, width.saturating_sub(4) as usize)).sum();
    let popup = area.centered(Constraint::Length(width), Constraint::Length(body_rows as u16 + 5));
    f.render_widget(Clear, popup);
    let block = Block::bordered().title(Line::from(title.to_string()).bold()).border_style(Style::new().fg(Color::Yellow));
    let inner = block.inner(popup);
    f.render_widget(block, popup);
    let [text_area, _, buttons] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1), Constraint::Length(1)]).areas(inner);
    let text_area = Rect { x: text_area.x + 1, width: text_area.width.saturating_sub(2), ..text_area };
    f.render_widget(
        Paragraph::new(body.iter().map(|l| Line::from(l.clone())).collect::<Vec<_>>()).wrap(Wrap { trim: false }),
        text_area,
    );
    let button = |label: &str, on: bool| {
        let style = if on { Style::new().fg(Color::Black).bg(Color::Yellow).bold() } else { Style::new() };
        Span::styled(format!(" {label} "), style)
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            button(&format!("{yes} (y)"), choice == 0),
            Span::raw("   "),
            button("Cancel (n)", choice == 1),
        ]))
        .centered(),
        buttons,
    );
}

fn draw_menu(f: &mut Frame, area: Rect, vm: &str, items: &[(Command, char, &str)], choice: usize) {
    let width = (items.iter().map(|i| i.2.len()).max().unwrap_or(10) as u16 + 10).max(vm.len() as u16 + 6);
    let popup = area.centered(Constraint::Length(width.min(area.width)), Constraint::Length(items.len() as u16 + 2));
    f.render_widget(Clear, popup);
    let lines: Vec<Line> = items
        .iter()
        .enumerate()
        .map(|(i, (_, key, label))| {
            let style = if i == choice { Style::new().bg(Color::Indexed(237)).bold() } else { Style::new() };
            Line::from(vec![
                Span::styled(format!(" {key}  "), style.fg(Color::Cyan)),
                Span::styled(format!("{label:<w$}", w = width as usize - 7), style),
            ])
        })
        .collect();
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(Line::from(format!(" {vm} ")).bold())
                .title_bottom(Line::from(" Esc close ").dim())
                .border_style(Style::new().fg(Color::Cyan)),
        ),
        popup,
    );
}

const HELP: &str = "\
lyon-ctl runs Windows 11 VMs on QEMU with lyon-vgpu: D3D11, D3D12 and Vulkan in Windows run
on this host's GPU, in a window at the host screen's refresh rate.

  ↑ ↓ / j k   choose a VM
  Enter       open its menu: what can be done with it now, each with its key
  n           create a VM: Windows 11 IoT Enterprise LTSC (or Enterprise LTSC, or Pro) from its
              ISO in ~/Downloads (or another), installed unattended with the GPU driver and lyon's guest tools. With
              Start it on, it starts once made and Setup runs in its window, 10 to 20 minutes;
              lyon-ctl waits for its first logon, then takes the install media out
  s           start it, with its window
  v           open its window again, after it was closed
  x           shut it down: Windows is asked to, as by its power button, and lyon-ctl waits
              (its stop timeout, e to change)
  K           power it off at once, like pulling the plug: what is not saved in Windows is
              lost. Asks first
  e           edit its settings: CPUs, memory, resolution, refresh rate, display, borderless,
              clipboard, audio, D3D and Vulkan. They apply at its next start.
              lyon-ctl set NAME --env KEY=VALUE sets QEMU's environment
  g           install or update lyon's guest tools in its Windows (the clipboard, the mouse
              for games, the 1 ms timer), while it runs
  E           take its install media out
  l           its logs: QEMU's (with DXVK's and vkd3d-proton's messages), the window's,
              Setup's first logon's. Tab shows the next
  c           show the script that starts it as s does
  D           check the host and the install (lyon-ctl doctor)
  r           read the VMs and the host again
  ? h F1      this help
  q Esc       quit. VMs run on after lyon-ctl ends; what lyon-ctl is doing for one (creating
              or starting it) finishes first

In the window
  Ctrl+Alt+Super     gives the desktop its shortcuts and the mouse back, until you click
                     the window again
  Ctrl+Alt+Super+F   borderless full screen on and off

Each command of the interface is also one of lyon-ctl's: lyon-ctl --help lists them.
lyon-ctl's VMs are its own: reims-ctl's macOS VMs run beside them, apart.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AudioSettings, DisplaySettings, GpuSettings};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A data folder of its own with VMs `names`, removed when dropped.
    struct Fixture {
        root: PathBuf,
        paths: Paths,
    }

    impl Fixture {
        fn new(names: &[&str]) -> Fixture {
            static N: AtomicU32 = AtomicU32::new(0);
            let root = std::env::temp_dir()
                .join(format!("lyon-tui-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            let paths = Paths { data: root.join("data"), runtime: root.join("run") };
            for name in names {
                let dir = paths.vm_dir(name);
                std::fs::create_dir_all(&dir).unwrap();
                cfg(name).save(&dir).unwrap();
            }
            Fixture { root, paths }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn cfg(name: &str) -> VmConfig {
        VmConfig {
            name: name.into(),
            cpus: 4,
            memory_mib: 8192,
            disk: "disk.qcow2".into(),
            install: InstallState::Pending,
            installer: Some("/nowhere/win.iso".into()),
            setup_media: Some("setup.iso".into()),
            mac: "52:54:00:00:00:01".into(),
            stop_timeout_secs: 120,
            display: DisplaySettings {
                kind: DisplayKind::Lyon,
                resolution: "1920x1080".into(),
                refresh_mhz: 0,
                borderless: false,
                clipboard: true,
            },
            gpu: GpuSettings { neptune: true, venus: true, hostmem_mib: 8192, dxil: true },
            audio: AudioSettings { enabled: true, backend: "pipewire".into() },
            share: None,
            env: Default::default(),
        }
    }

    fn screen(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(app: &mut App, code: KeyCode) {
        app.key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn ch(app: &mut App, c: char) {
        press(app, KeyCode::Char(c));
    }

    #[test]
    fn lists_the_vms_and_details_the_selected() {
        let fx = Fixture::new(&["alpha", "beta"]);
        let mut app = App::new(fx.paths.clone());
        assert_eq!(app.rows.len(), 2);
        let s = screen(&mut app, 120, 32);
        assert!(s.contains(" lyon-ctl "), "{s}");
        assert!(s.contains("host stack not installed"), "{s}");
        assert!(s.contains("› alpha"), "{s}");
        assert!(s.contains("stopped"), "{s}");
        assert!(s.contains("not set up"), "{s}");
        assert!(s.contains("D3D11/12 on (SM 6), Vulkan on, 8G host memory"), "{s}");
        assert!(s.contains("Windows is not set up yet: s starts it"), "{s}");
        ch(&mut app, 'j');
        let s = screen(&mut app, 120, 32);
        assert!(s.contains("› beta") && s.contains("┌ beta "), "{s}");
        // Narrow: stacked, still drawn.
        let s = screen(&mut app, 60, 30);
        assert!(s.contains("beta"), "{s}");
    }

    #[test]
    fn no_vms() {
        let fx = Fixture::new(&[]);
        let mut app = App::new(fx.paths.clone());
        let s = screen(&mut app, 100, 24);
        assert!(s.contains("No VMs yet. Press n to create one."), "{s}");
        ch(&mut app, 's');
        assert_eq!(app.status.as_ref().unwrap().1, Level::Warn);
        press(&mut app, KeyCode::Enter);
        assert!(app.overlay.is_none());
        ch(&mut app, 'q');
        assert!(app.quit);
    }

    #[test]
    fn the_menu_offers_what_can_be_done_now() {
        let fx = Fixture::new(&["alpha"]);
        let mut app = App::new(fx.paths.clone());
        press(&mut app, KeyCode::Enter);
        let s = screen(&mut app, 120, 32);
        assert!(s.contains("s  Start"), "{s}");
        assert!(s.contains("E  Take the install media out"), "{s}");
        assert!(!s.contains("Shut down"), "{s}");
        assert!(!s.contains("Install guest tools"), "{s}");
        press(&mut app, KeyCode::Esc);
        assert!(app.overlay.is_none());
        // A stopped VM cannot be stopped: said, and nothing runs.
        ch(&mut app, 'x');
        assert_eq!(app.status.as_ref().unwrap(), &("alpha is not running".to_string(), Level::Warn));
        assert!(app.works.is_empty());
    }

    #[test]
    fn editing_saves_only_what_changed() {
        let fx = Fixture::new(&["alpha"]);
        let mut app = App::new(fx.paths.clone());
        ch(&mut app, 'e');
        assert!(matches!(app.overlay, Some(Overlay::Form(FormKind::Edit { .. }, _))));
        let s = screen(&mut app, 120, 32);
        assert!(s.contains("alpha's settings"), "{s}");
        // CPUs: 4 -> 2.
        press(&mut app, KeyCode::Backspace);
        ch(&mut app, '2');
        // Meanwhile something else changes the stop timeout: the save keeps it.
        let dir = fx.paths.vm_dir("alpha");
        let mut c = VmConfig::load(&dir).unwrap();
        c.stop_timeout_secs = 300;
        c.save(&dir).unwrap();
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.overlay.is_none(), "{:?}", app.status);
        let c = VmConfig::load(&dir).unwrap();
        assert_eq!((c.cpus, c.stop_timeout_secs), (2, 300));
        assert_eq!(app.status.as_ref().unwrap().1, Level::Ok);

        // A bad value keeps the form open with why.
        ch(&mut app, 'e');
        press(&mut app, KeyCode::Down);
        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        ch(&mut app, 'x');
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        match &app.overlay {
            Some(Overlay::Form(_, form)) => assert!(form.error.is_some()),
            _ => panic!("the form closed"),
        }
        assert_eq!(VmConfig::load(&dir).unwrap().memory_mib, 8192);
    }

    #[test]
    fn a_new_vm_is_checked_before_anything_is_made() {
        let fx = Fixture::new(&["alpha"]);
        let mut app = App::new(fx.paths.clone());
        ch(&mut app, 'n');
        for c in "alpha".chars() {
            ch(&mut app, c);
        }
        press(&mut app, KeyCode::Down);
        for c in "/nowhere/win.iso".chars() {
            ch(&mut app, c);
        }
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        match &app.overlay {
            Some(Overlay::Form(FormKind::Create, form)) => {
                let e = form.error.as_deref().unwrap_or_default();
                assert!(e.contains("already exists"), "{e}");
            }
            _ => panic!("the form closed"),
        }
        assert!(app.works.is_empty());
        let s = screen(&mut app, 120, 34);
        assert!(s.contains("New Windows VM") && s.contains("already exists"), "{s}");
        press(&mut app, KeyCode::Esc);
        assert!(app.overlay.is_none());
    }

    #[test]
    fn long_lines_wrap() {
        let lines = vec!["abcdefg".to_string(), String::new(), "\tx".to_string()];
        assert_eq!(wrap_hard(&lines, 3), ["abc", "def", "g", "", "   ", " x"]);
    }

    #[test]
    fn views_scroll_and_close() {
        let fx = Fixture::new(&["alpha"]);
        let mut app = App::new(fx.paths.clone());
        ch(&mut app, '?');
        let s = screen(&mut app, 100, 20);
        assert!(s.contains("choose a VM"), "{s}");
        press(&mut app, KeyCode::End);
        let s = screen(&mut app, 100, 20);
        assert!(s.contains("apart."), "{s}");
        press(&mut app, KeyCode::Esc);
        assert!(app.overlay.is_none());

        let logs = fx.paths.vm_dir("alpha").join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let qemu: String = (1..=100).map(|i| format!("qemu line {i}\n")).collect();
        std::fs::write(logs.join("qemu.log"), qemu).unwrap();
        std::fs::write(logs.join("viewer.log"), "viewer says hello\n").unwrap();
        ch(&mut app, 'l');
        let s = screen(&mut app, 100, 20);
        assert!(s.contains("qemu line 100") && !s.contains("qemu line 1\n"), "{s}");
        press(&mut app, KeyCode::Tab);
        let s = screen(&mut app, 100, 20);
        assert!(s.contains("viewer says hello") && s.contains("2/2"), "{s}");
    }

    #[test]
    fn work_reports_and_quitting_asks_while_it_runs() {
        let fx = Fixture::new(&["alpha"]);
        let mut app = App::new(fx.paths.clone());
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        app.spawn("alpha", Job::GuestTools, move |_| {
            crate::say!("copying the tools");
            go_rx.recv().ok();
            crate::say!("installed");
            Ok(())
        });
        // Its step shows, and the list says it is busy.
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.steps.get("alpha").is_none_or(|s| s.is_empty()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            app.drain();
        }
        let s = screen(&mut app, 120, 32);
        assert!(s.contains("installing tools…") && s.contains("copying the tools"), "{s}");
        // Another work on the same VM waits its turn.
        ch(&mut app, 's');
        assert_eq!(app.status.as_ref().unwrap().0, "alpha is busy: installing tools…");
        assert_eq!(app.works.len(), 1);
        ch(&mut app, 'q');
        assert!(!app.quit);
        assert!(matches!(app.overlay, Some(Overlay::Confirm { action: Action::Quit, .. })));
        press(&mut app, KeyCode::Esc);
        go_tx.send(()).unwrap();
        while !app.works.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            app.drain();
        }
        assert_eq!(app.status.as_ref().unwrap(), &("installed".to_string(), Level::Ok));
        ch(&mut app, 'q');
        assert!(app.quit);
    }
}
