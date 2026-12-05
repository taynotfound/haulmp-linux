//! HaulMP Control: an unofficial Linux launcher for HaulMP (Euro Truck Simulator 2 multiplayer).
//! Made by Tay März (taymaerz.de). Not affiliated with HaulMP or haulmp.online.

mod core;
mod net;
mod sys;

use crate::core::{DiskKind, Install, LogTail, Sink};
use crate::sys::{Item, Kind};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Layout, Margin, Pos2, Rect, RichText, ScrollArea, Sense, Shape, Stroke, TextEdit, Ui,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const AUTHOR_URL: &str = "https://taymaerz.de";
const MAX_LOG: usize = 5000;

// ------------------------------------------------------------------ palette

// libadwaita's fills for status dots and icons; text colours depend on the theme (see good_fg).
const GOOD: Color32 = Color32::from_rgb(38, 162, 105);
const WARN: Color32 = Color32::from_rgb(229, 165, 10);
const BAD: Color32 = Color32::from_rgb(224, 27, 36);
const ADW_BLUE: Color32 = Color32::from_rgb(53, 132, 228);

fn kind_color(k: Kind) -> Color32 {
    match k {
        Kind::Good => GOOD,
        Kind::Warn => WARN,
        Kind::Bad => BAD,
    }
}

fn kind_label(k: Kind) -> &'static str {
    match k {
        Kind::Good => "OK",
        Kind::Warn => "Check",
        Kind::Bad => "Problem",
    }
}

fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

// ------------------------------------------------------------------ paths & state

fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(fallback))
}

pub fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share").join("haulmp-control")
}

fn state_file() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("haulmp-control/state.json")
}

#[derive(Serialize, Deserialize, Default)]
struct State {
    setup_done: bool,
    exe: Option<PathBuf>,
}

impl State {
    fn load() -> Self {
        std::fs::read(state_file()).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
    }
    fn save(&self) {
        let p = state_file();
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let _ = std::fs::write(p, serde_json::to_vec_pretty(self).unwrap_or_default());
    }
}

/// Adds the launcher to the desktop's app menu, pointing at the AppImage if run from one.
fn install_menu_entry() -> Result<(), String> {
    let exe = std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok()).ok_or("cannot find own path")?;
    let data = xdg("XDG_DATA_HOME", ".local/share");
    let icon = data.join("icons/hicolor/scalable/apps/haulmp-control.svg");
    let desktop = data.join("applications/haulmp-control.desktop");
    for p in [&icon, &desktop] {
        std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
    }
    std::fs::write(&icon, include_str!("../assets/haulmp-control.svg")).map_err(|e| e.to_string())?;
    std::fs::write(
        &desktop,
        format!(
            "[Desktop Entry]\nType=Application\nName=HaulMP Control\nGenericName=HaulMP Launcher\n\
             Comment=Set up, launch and watch HaulMP for Euro Truck Simulator 2 (unofficial)\n\
             Exec=\"{}\"\nIcon=haulmp-control\nTerminal=false\nCategories=Game;\n\
             Keywords=ETS2;Euro Truck Simulator;multiplayer;HaulMP;\nStartupWMClass=haulmp-control\n",
            exe.display()
        ),
    )
    .map_err(|e| e.to_string())
}

fn open_url(url: &str) {
    let _ = std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

// ------------------------------------------------------------------ messages

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Waiting,
    Running,
    Done,
    Warn,
    Failed,
}

enum Msg {
    Log(&'static str, String),
    Step(usize, Step, String),
    SetupFinished(bool),
    Bench(Item),
    BenchDone,
    Estimate(sys::Estimate),
    Live(Result<net::Live, String>),
    Events(Result<Vec<net::Event>, String>),
    Exe(PathBuf),
    Toast(String),
    TaskDone,
}

#[derive(Clone)]
struct Bus {
    tx: Sender<Msg>,
    ctx: egui::Context,
}

impl Bus {
    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
        self.ctx.request_repaint();
    }
    fn sink(&self, src: &'static str) -> Sink {
        let b = self.clone();
        Arc::new(move |line| b.send(Msg::Log(src, line)))
    }
}

// ------------------------------------------------------------------ app

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Play,
    Live,
    System,
    Community,
}

struct StorageRow {
    label: &'static str,
    path: PathBuf,
    kind: Option<DiskKind>,
    free: Option<u64>,
}

struct ProcRow {
    pid: i32,
    name: String,
    rss: u64,
    rate: f64,
}

const STEPS: [(&str, &str); 5] = [
    ("Find Steam and ETS2", "Looks through your Steam libraries and Proton versions."),
    ("Check your PC", "CPU, memory, GPU and a real speed test of your game drive."),
    ("Get HaulMP", "Downloads the official HaulMP-Setup.exe and checks its signature name."),
    ("Prepare ETS2", "Sets up ETS2's Proton prefix: WebView2, drive E:, DirectStorage fix."),
    ("Ready", "Add to the app menu and start driving."),
];

struct Onboarding {
    steps: [(Step, String); 5],
    running: bool,
    finished: Option<bool>,
    menu_entry: bool,
    page: usize,
}

struct App {
    bus: Bus,
    rx: Receiver<Msg>,
    state: State,
    inst: Result<Install, String>,
    storage: Vec<StorageRow>,
    tab: Tab,
    busy: Option<&'static str>,
    logs: VecDeque<(String, String)>,
    tails: Vec<LogTail>,
    tail_paths: HashSet<PathBuf>,
    filter: String,
    errors_only: bool,
    autoscroll: bool,
    procs: Vec<ProcRow>,
    io_prev: HashMap<i32, (u64, Instant)>,
    steam_up: bool,
    last_scan: Instant,
    last_tail: Instant,
    bench: Vec<Item>,
    bench_running: bool,
    estimate: Option<sys::Estimate>,
    launch_at: Option<Instant>,
    /// --screenshot: where to save the window, and whether it was requested yet
    shot: Option<(PathBuf, bool)>,
    live: Option<net::Live>,
    live_err: Option<String>,
    live_at: Option<Instant>,
    live_fetching: bool,
    events: Vec<net::Event>,
    events_err: Option<String>,
    onboarding: Option<Onboarding>,
    toast: Option<(String, Instant)>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        setup_style(&cc.egui_ctx);
        let (tx, rx) = channel();
        let state = State::load();
        let onboarding = (!state.setup_done).then(new_onboarding);
        let mut app = Self {
            bus: Bus { tx, ctx: cc.egui_ctx.clone() },
            rx,
            state,
            inst: Err(String::new()),
            storage: Vec::new(),
            tab: Tab::Play,
            busy: None,
            logs: VecDeque::new(),
            tails: Vec::new(),
            tail_paths: HashSet::new(),
            filter: String::new(),
            errors_only: false,
            autoscroll: true,
            procs: Vec::new(),
            io_prev: HashMap::new(),
            steam_up: false,
            last_scan: Instant::now() - Duration::from_secs(5),
            last_tail: Instant::now(),
            bench: Vec::new(),
            bench_running: false,
            estimate: None,
            launch_at: None,
            shot: None,
            live: None,
            live_err: None,
            live_at: None,
            live_fetching: false,
            events: Vec::new(),
            events_err: None,
            onboarding,
            toast: None,
        };
        app.tab = match std::env::args().skip_while(|a| a != "--tab").nth(1).as_deref() {
            Some("live") => Tab::Live,
            Some("system") => Tab::System,
            Some("community") => Tab::Community,
            _ => Tab::Play,
        };
        app.refresh();
        app.fetch_live();
        // for screenshots and support: --check runs the system check, --setup-page N opens a setup page
        let arg = |name: &str| std::env::args().skip_while(|a| a != name).nth(1);
        if std::env::args().any(|a| a == "--check") {
            app.run_bench();
        }
        app.shot = arg("--screenshot").map(|p| (PathBuf::from(p), false));
        if let Some(p) = arg("--setup-page").and_then(|p| p.parse().ok()) {
            let mut ob = new_onboarding();
            ob.page = p;
            app.onboarding = Some(ob);
        }
        app
    }

    fn refresh(&mut self) {
        self.inst = core::discover();
        self.storage.clear();
        if let Ok(inst) = &self.inst {
            for (label, path) in [("ETS2 game files", inst.ets2_dir.clone()), ("Proton prefix", inst.pfx()), ("HaulMP data", inst.haulmp_local())] {
                let exists = path.exists();
                self.storage.push(StorageRow {
                    label,
                    kind: exists.then(|| core::disk_kind(&path)),
                    free: if exists { core::free_bytes(&path) } else { None },
                    path,
                });
            }
            for p in core::known_logs(inst) {
                self.follow(p);
            }
        }
        if self.state.exe.as_ref().is_none_or(|p| !p.is_file()) {
            self.state.exe = self.find_exe();
        }
    }

    fn find_exe(&self) -> Option<PathBuf> {
        let mut c = vec![data_dir().join("HaulMP-Setup.exe")];
        if let Some(h) = std::env::var_os("HOME") {
            c.push(PathBuf::from(h).join("Downloads/HaulMP-Setup.exe"));
        }
        c.into_iter().find(|p| net::installer_ok(p))
    }

    fn follow(&mut self, p: PathBuf) {
        if self.tail_paths.insert(p.clone()) {
            self.tails.push(LogTail::new(p));
        }
    }

    fn push_log(&mut self, src: impl Into<String>, line: impl Into<String>) {
        self.logs.push_back((src.into(), line.into()));
        while self.logs.len() > MAX_LOG {
            self.logs.pop_front();
        }
    }

    fn toast(&mut self, t: impl Into<String>) {
        self.toast = Some((t.into(), Instant::now()));
    }

    fn hdd_rows(&self) -> Vec<&'static str> {
        self.storage.iter().filter(|r| r.kind == Some(DiskKind::Hdd)).map(|r| r.label).collect()
    }

    // -------------------------------------------------------------- background work

    fn spawn(&mut self, what: &'static str, f: impl FnOnce(Bus) + Send + 'static) {
        if let Some(b) = self.busy {
            self.toast(format!("Still busy: {b}"));
            return;
        }
        self.busy = Some(what);
        let bus = self.bus.clone();
        std::thread::spawn(move || {
            f(bus.clone());
            bus.send(Msg::TaskDone);
        });
    }

    fn launch(&mut self) {
        let Ok(inst) = self.inst.clone() else { return self.toast("ETS2 not found") };
        let Some(exe) = self.state.exe.clone() else { return self.toast("HaulMP is not downloaded yet: run setup") };
        if !self.procs.is_empty() {
            return self.toast("HaulMP is already running");
        }
        self.launch_at = Some(Instant::now());
        self.spawn("launching", move |bus| {
            let log = bus.sink("launcher");
            match core::launch(&inst, &exe, &log) {
                Ok(()) => bus.send(Msg::Toast("HaulMP is starting…".into())),
                Err(e) => {
                    log(format!("error: {e}"));
                    bus.send(Msg::Toast(e));
                }
            }
        });
    }

    fn repair(&mut self) {
        let Ok(inst) = self.inst.clone() else { return self.toast("ETS2 not found") };
        if !self.procs.is_empty() {
            return self.toast("Stop HaulMP before repairing");
        }
        self.spawn("repairing", move |bus| {
            let log = bus.sink("repair");
            let msg = match core::prepare(&inst, &log) {
                Ok(()) => "Repair finished".to_string(),
                Err(e) => {
                    log(format!("error: {e}"));
                    format!("Repair failed: {e}")
                }
            };
            bus.send(Msg::Toast(msg));
        });
    }

    fn stop(&mut self) {
        self.launch_at = None;
        let procs: Vec<core::Proc> = self.procs.iter().map(|p| core::Proc { pid: p.pid, name: p.name.clone() }).collect();
        let inst = self.inst.clone().ok();
        for p in &procs {
            self.push_log("launcher", format!("stopping {} ({})", p.name, p.pid));
        }
        std::thread::spawn(move || core::stop(inst.as_ref(), &procs));
        self.toast("Stopped. If Steam still shows ETS2 running, press Stop there too.");
    }

    fn run_bench(&mut self) {
        if self.bench_running {
            return;
        }
        self.bench.clear();
        self.estimate = None;
        self.bench_running = true;
        let inst = self.inst.clone().ok();
        let bus = self.bus.clone();
        std::thread::spawn(move || {
            let e = sys::run_all(inst.as_ref(), |it| bus.send(Msg::Bench(it)));
            bus.send(Msg::Estimate(e));
            bus.send(Msg::BenchDone);
        });
    }

    fn fetch_live(&mut self) {
        if self.live_fetching {
            return;
        }
        self.live_fetching = true;
        let bus = self.bus.clone();
        std::thread::spawn(move || {
            bus.send(Msg::Live(net::fetch_live()));
            bus.send(Msg::Events(net::fetch_events()));
        });
    }

    /// The whole first-time setup, run step by step without questions.
    fn run_setup(&mut self) {
        let Some(ob) = &mut self.onboarding else { return };
        if ob.running {
            return;
        }
        *ob = new_onboarding();
        ob.running = true;
        self.bench.clear();
        self.estimate = None;
        self.bench_running = true;
        let exe_known = self.state.exe.clone().filter(|p| net::installer_ok(p));
        let bus = self.bus.clone();
        std::thread::spawn(move || {
            let step = |i, s, note: &str| bus.send(Msg::Step(i, s, note.to_string()));
            let log = bus.sink("setup");

            step(0, Step::Running, "Searching…");
            let inst = match core::discover() {
                Ok(i) => i,
                Err(e) => {
                    step(0, Step::Failed, &e);
                    bus.send(Msg::BenchDone);
                    return bus.send(Msg::SetupFinished(false));
                }
            };
            match inst.proton() {
                Some(p) => step(0, Step::Done, &format!("ETS2 found · {}", p.file_name().unwrap_or_default().to_string_lossy())),
                None => {
                    step(0, Step::Failed, "No Proton installed. In Steam: Library › Tools › install \"Proton Experimental\", then retry.");
                    bus.send(Msg::BenchDone);
                    return bus.send(Msg::SetupFinished(false));
                }
            }

            step(1, Step::Running, "Testing CPU, memory, GPU and drives (about 20 seconds)…");
            let mut worst = Kind::Good;
            let mut problems = Vec::new();
            let est = sys::run_all(Some(&inst), |it| {
                if matches!(it.kind, Kind::Bad | Kind::Warn) {
                    problems.push(it.title.clone());
                    if it.kind == Kind::Bad || worst == Kind::Good {
                        worst = it.kind;
                    }
                }
                bus.send(Msg::Bench(it));
            });
            bus.send(Msg::Estimate(est));
            bus.send(Msg::BenchDone);
            if problems.is_empty() {
                step(1, Step::Done, "Everything looks good");
            } else {
                step(1, Step::Warn, &format!("Needs a look: {}. Details on the System tab.", problems.join(", ")));
            }

            step(2, Step::Running, "Looking for HaulMP-Setup.exe…");
            let exe = match exe_known {
                Some(p) => p,
                None => {
                    step(2, Step::Running, "Downloading HaulMP-Setup.exe from haulmp.com…");
                    let dest = data_dir().join("HaulMP-Setup.exe");
                    if let Err(e) = net::download_installer(&dest) {
                        step(2, Step::Failed, &e);
                        return bus.send(Msg::SetupFinished(false));
                    }
                    dest
                }
            };
            bus.send(Msg::Exe(exe.clone()));
            step(2, Step::Done, &format!("Signed by HaulMP's publisher · {}", exe.display()));

            step(3, Step::Running, "Preparing the Proton prefix (WebView2 can take a few minutes)…");
            match core::prepare(&inst, &log) {
                Ok(()) if !inst.documents().is_dir() => step(3, Step::Warn, "Done. Start ETS2 once from Steam to create a profile, then press Repair."),
                Ok(()) => step(3, Step::Done, "ETS2 is ready for HaulMP"),
                Err(e) => {
                    step(3, Step::Failed, &e);
                    return bus.send(Msg::SetupFinished(false));
                }
            }
            step(4, Step::Done, "All set");
            bus.send(Msg::SetupFinished(true));
        });
    }

    fn finish_setup(&mut self) {
        let menu = self.onboarding.as_ref().is_some_and(|o| o.menu_entry);
        if menu {
            if let Err(e) = install_menu_entry() {
                self.toast(format!("App menu entry failed: {e}"));
            }
        }
        self.state.setup_done = true;
        self.state.save();
        self.onboarding = None;
        self.tab = Tab::Play;
        self.refresh();
        self.toast("Setup complete. Press Launch to drive.");
    }

    // -------------------------------------------------------------- polling

    fn poll(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Log(src, line) => self.push_log(src, line),
                Msg::Step(i, s, note) => {
                    if let Some(ob) = &mut self.onboarding {
                        ob.steps[i] = (s, note);
                    }
                }
                Msg::SetupFinished(ok) => {
                    if let Some(ob) = &mut self.onboarding {
                        ob.running = false;
                        ob.finished = Some(ok);
                        if ok {
                            ob.page = 3;
                        }
                    }
                    self.refresh();
                }
                Msg::Bench(it) => self.bench.push(it),
                Msg::BenchDone => self.bench_running = false,
                Msg::Estimate(e) => self.estimate = Some(e),
                Msg::Live(r) => {
                    self.live_fetching = false;
                    self.live_at = Some(Instant::now());
                    match r {
                        Ok(l) => {
                            self.live = Some(l);
                            self.live_err = None;
                        }
                        Err(e) => self.live_err = Some(e),
                    }
                }
                Msg::Events(r) => match r {
                    Ok(e) => {
                        self.events = e;
                        self.events_err = None;
                    }
                    Err(e) => self.events_err = Some(e),
                },
                Msg::Exe(p) => {
                    self.state.exe = Some(p);
                    self.state.save();
                }
                Msg::Toast(t) => self.toast(t),
                Msg::TaskDone => {
                    self.busy = None;
                    self.refresh();
                }
            }
        }

        if self.last_tail.elapsed() >= Duration::from_millis(500) {
            self.last_tail = Instant::now();
            let mut new = Vec::new();
            for t in &mut self.tails {
                let name = t.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                for line in t.read() {
                    new.push((name.clone(), line));
                }
            }
            for (s, l) in new {
                self.push_log(s, l);
            }
        }

        if self.last_scan.elapsed() >= Duration::from_secs(1) {
            self.last_scan = Instant::now();
            let scan = core::scan();
            self.steam_up = scan.steam;
            let now = Instant::now();
            let mut rows = Vec::new();
            let mut logs = Vec::new();
            for p in scan.game {
                let Some((rss, rchar)) = core::proc_stats(p.pid) else { continue };
                let rate = self
                    .io_prev
                    .get(&p.pid)
                    .map(|(prev, t)| (rchar.saturating_sub(*prev)) as f64 / now.duration_since(*t).as_secs_f64() / 1e6)
                    .unwrap_or(0.0);
                self.io_prev.insert(p.pid, (rchar, now));
                logs.extend(core::open_logs(p.pid));
                rows.push(ProcRow { pid: p.pid, name: p.name, rss, rate });
            }
            self.procs = rows;
            for l in logs {
                self.follow(l);
            }
        }

        if self.live_at.is_some_and(|t| t.elapsed() > Duration::from_secs(60)) {
            self.fetch_live();
        }
    }
}

fn new_onboarding() -> Onboarding {
    Onboarding {
        steps: std::array::from_fn(|_| (Step::Waiting, String::new())),
        running: false,
        finished: None,
        menu_entry: true,
        page: 0,
    }
}

// ------------------------------------------------------------------ style

/// `key=value` from an INI file such as kdeglobals.
fn ini_value<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == section;
        } else if inside {
            if let Some(v) = line.strip_prefix(key).and_then(|r| r.strip_prefix('=')) {
                return Some(v.trim());
            }
        }
    }
    None
}

fn rgb(v: &str) -> Option<Color32> {
    let c: Vec<u8> = v.split(',').filter_map(|n| n.trim().parse().ok()).collect();
    (c.len() >= 3).then(|| Color32::from_rgb(c[0], c[1], c[2]))
}

fn kdeglobals() -> Option<String> {
    let kde = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().contains("KDE");
    kde.then(|| std::fs::read_to_string(xdg("XDG_CONFIG_HOME", ".config").join("kdeglobals")).ok()).flatten()
}

fn gsettings(key: &str) -> Option<String> {
    let o = std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.interface", key]).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_string())
}

/// Whether the desktop runs a dark theme: Plasma's window colour, else GNOME's preference; None = ask the window system.
fn desktop_dark(kde: Option<&str>) -> Option<bool> {
    if let Some(w) = kde.and_then(|g| ini_value(g, "[Colors:Window]", "BackgroundNormal")).and_then(rgb) {
        return Some(luminance(w) < 0.5);
    }
    let scheme = gsettings("color-scheme")?;
    if scheme.contains("dark") {
        Some(true)
    } else {
        std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().contains("GNOME").then_some(false)
    }
}

/// The desktop's accent: Plasma's selection colour or GNOME's accent-color, else Adwaita blue.
fn desktop_accent(kde: Option<&str>) -> Color32 {
    if let Some(c) = kde.and_then(|g| ini_value(g, "[Colors:Selection]", "BackgroundNormal")).and_then(rgb) {
        return c;
    }
    let c = Color32::from_rgb;
    match gsettings("accent-color").as_deref() {
        Some("teal") => c(33, 144, 164),
        Some("green") => c(58, 148, 74),
        Some("yellow") => c(200, 136, 0),
        Some("orange") => c(237, 91, 0),
        Some("red") => c(230, 45, 66),
        Some("pink") => c(213, 97, 153),
        Some("purple") => c(145, 65, 172),
        Some("slate") => c(111, 131, 150),
        _ => ADW_BLUE,
    }
}

fn luminance(c: Color32) -> f32 {
    (0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32) / 255.0
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

fn text_on(bg: Color32) -> Color32 {
    if luminance(bg) > 0.6 { Color32::BLACK } else { Color32::WHITE }
}

/// The desktop's UI font file via fontconfig, so text looks like other apps.
fn system_font(pattern: &str) -> Option<FontData> {
    let out = std::process::Command::new("fc-match").args(["-f", "%{file}\n%{index}", pattern]).output().ok()?;
    let out = String::from_utf8(out.stdout).ok()?;
    let mut lines = out.lines();
    let file = lines.next()?;
    let lower = file.to_lowercase();
    if ![".ttf", ".otf", ".ttc"].iter().any(|e| lower.ends_with(e)) {
        return None;
    }
    let mut data = FontData::from_owned(std::fs::read(file).ok()?);
    data.index = lines.next().and_then(|i| i.parse().ok()).unwrap_or(0);
    Some(data)
}

/// libadwaita 1.6's palette: window, card (also used for the header bar) and text.
fn adwaita(style: &mut egui::Style, dark: bool, accent: Color32, size: f32) {
    use egui::TextStyle::*;
    style.text_styles = [
        (Heading, FontId::new(size + 6.0, bold())),
        (Body, FontId::proportional(size)),
        (Button, FontId::proportional(size)),
        (Small, FontId::proportional(size - 1.5)),
        (Monospace, FontId::monospace(size - 1.5)),
    ]
    .into();
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.button_padding = vec2(14.0, 6.0);
    style.spacing.interact_size.y = 32.0;

    let c = Color32::from_rgb;
    let (window, card, text) = if dark { (c(34, 34, 38), c(46, 46, 50), c(255, 255, 255)) } else { (c(250, 250, 251), c(255, 255, 255), c(50, 50, 53)) };
    let v = &mut style.visuals;
    *v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    let hairline = mix(card, text, if dark { 0.1 } else { 0.12 });
    v.panel_fill = window;
    v.window_fill = card;
    v.extreme_bg_color = mix(window, text, 0.08);
    v.faint_bg_color = mix(card, text, 0.04);
    v.hyperlink_color = if dark { mix(accent, Color32::WHITE, 0.3) } else { accent };
    v.selection.bg_fill = accent;
    v.selection.stroke = Stroke::new(1.0, text_on(accent));
    v.warn_fg_color = if dark { c(248, 228, 92) } else { c(156, 110, 3) };
    v.error_fg_color = if dark { c(255, 123, 99) } else { c(192, 28, 40) };
    v.window_stroke = Stroke::new(1.0, hairline);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    let w = &mut v.widgets;
    for (state, fill) in [
        (&mut w.noninteractive, window),
        (&mut w.inactive, mix(window, text, 0.1)),
        (&mut w.hovered, mix(window, text, 0.15)),
        (&mut w.active, mix(window, text, 0.28)),
        (&mut w.open, mix(window, text, 0.28)),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::NONE;
        state.fg_stroke = Stroke::new(1.0, text);
        state.corner_radius = CornerRadius::same(6);
        state.expansion = 0.0;
    }
    // separators and frames use the non-interactive stroke
    w.noninteractive.bg_stroke = Stroke::new(1.0, hairline);
}

fn setup_style(ctx: &egui::Context) {
    let kde = kdeglobals();
    // KDE stores the UI font as "Family,10,…" in points; elsewhere ask fontconfig for the default
    let kde_font = kde.as_deref().and_then(|g| ini_value(g, "[General]", "font")).map(|f| f.split(',').collect::<Vec<_>>());
    let family = kde_font.as_ref().and_then(|f| f.first()).map(|f| f.to_string()).unwrap_or_else(|| "sans-serif".into());
    let size = kde_font.as_ref().and_then(|f| f.get(1)?.parse::<f32>().ok()).map(|pt| (pt * 4.0 / 3.0).clamp(12.0, 18.0)).unwrap_or(14.5);

    let mut fonts = FontDefinitions::default();
    let regular = system_font(&family).unwrap_or_else(|| FontData::from_static(include_bytes!("../assets/Inter-Regular.ttf")));
    let heavy = system_font(&format!("{family}:bold")).unwrap_or_else(|| FontData::from_static(include_bytes!("../assets/Inter-Bold.ttf")));
    fonts.font_data.insert("ui".into(), Arc::new(regular));
    fonts.font_data.insert("ui-bold".into(), Arc::new(heavy));
    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "ui".into());
    let mut b = vec!["ui-bold".to_string()];
    b.extend(fallback);
    fonts.families.insert(bold(), b);
    ctx.set_fonts(fonts);

    let accent = desktop_accent(kde.as_deref());
    ctx.style_mut_of(egui::Theme::Light, |s| adwaita(s, false, accent, size));
    ctx.style_mut_of(egui::Theme::Dark, |s| adwaita(s, true, accent, size));
    if let Some(dark) = desktop_dark(kde.as_deref()) {
        ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
    }
}

// ------------------------------------------------------------------ widgets

fn weak(ui: &Ui) -> Color32 {
    ui.visuals().weak_text_color()
}

fn accent(ui: &Ui) -> Color32 {
    ui.visuals().selection.bg_fill
}

fn hairline(ui: &Ui) -> Color32 {
    ui.visuals().widgets.noninteractive.bg_stroke.color
}

fn good_fg(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode { Color32::from_rgb(143, 240, 164) } else { Color32::from_rgb(27, 133, 83) }
}

fn kind_fg(ui: &Ui, k: Kind) -> Color32 {
    match k {
        Kind::Good => good_fg(ui),
        Kind::Warn => ui.visuals().warn_fg_color,
        Kind::Bad => ui.visuals().error_fg_color,
    }
}

fn bold_text(text: impl Into<String>) -> RichText {
    RichText::new(text).family(bold())
}

fn card<R>(ui: &mut Ui, margin: i8, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(ui.visuals().window_fill)
        .stroke(Stroke::new(1.0, hairline(ui)))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(margin))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

fn group_title(ui: &mut Ui, title: &str) {
    if !title.is_empty() {
        ui.label(bold_text(title));
        ui.add_space(2.0);
    }
}

/// A libadwaita preferences group: a heading over a boxed list of rows.
fn group<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    group_title(ui, title);
    let r = card(ui, 0, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui)
    });
    ui.add_space(18.0);
    r
}

/// A heading over a padded card, for free-form content.
fn panel<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    group_title(ui, title);
    let r = card(ui, 14, add);
    ui.add_space(18.0);
    r
}

/// One row of a boxed list: content on the left, a suffix on the right, a hairline above all but the first.
fn row_with(ui: &mut Ui, first: bool, left: impl FnOnce(&mut Ui), suffix: impl FnOnce(&mut Ui)) -> Rect {
    if !first {
        let r = ui.available_rect_before_wrap();
        ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, hairline(ui)));
    }
    Frame::new()
        .inner_margin(Margin::symmetric(14, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.spacing_mut().interact_size.y = 36.0;
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    suffix(ui);
                    ui.with_layout(Layout::top_down(Align::Min), left);
                });
            });
        })
        .response
        .rect
}

fn row(ui: &mut Ui, first: bool, title: impl Into<RichText>, subtitle: &str, suffix: impl FnOnce(&mut Ui)) -> Rect {
    let title = title.into();
    row_with(
        ui,
        first,
        |ui| {
            ui.add(egui::Label::new(title).wrap());
            if !subtitle.is_empty() {
                note(ui, subtitle);
            }
        },
        suffix,
    )
}

/// An activatable row that opens a web page.
fn link_row(ui: &mut Ui, first: bool, last: bool, title: &str, subtitle: &str, url: &str) {
    let rect = row(ui, first, title, subtitle, |ui| {
        ui.label(RichText::new(format!("{}  ↗", url.trim_start_matches("https://"))).color(weak(ui)).small());
    });
    let resp = ui.interact(rect, ui.scope_id().with(url), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(url);
    if resp.hovered() {
        let r = |on: bool| if on { 12 } else { 0 };
        let radius = CornerRadius { nw: r(first), ne: r(first), sw: r(last), se: r(last) };
        ui.painter().rect_filled(rect, radius, ui.visuals().text_color().gamma_multiply(0.05));
    }
    if resp.clicked() {
        open_url(url);
    }
}

fn note(ui: &mut Ui, text: impl Into<String>) {
    let c = weak(ui);
    ui.add(egui::Label::new(RichText::new(text.into()).color(c).small()).wrap());
}

fn dot(ui: &mut Ui, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    ui.painter().circle_filled(r.center(), 4.0, color);
}

/// libadwaita's suggested-action pill.
fn suggested(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    let a = accent(ui);
    let mut b = egui::Button::new(bold_text(text).color(if enabled { text_on(a) } else { weak(ui) }))
        .min_size(vec2(120.0, 38.0))
        .corner_radius(CornerRadius::same(19));
    if enabled {
        b = b.fill(a);
    }
    ui.add_enabled(enabled, b)
}

/// A GtkSwitch.
fn switch(ui: &mut Ui, on: &mut bool) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(48.0, 26.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let off = if resp.hovered() { ui.visuals().widgets.active.bg_fill } else { ui.visuals().widgets.hovered.bg_fill };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(13), mix(off, accent(ui), t));
    let x = egui::lerp(rect.left() + 13.0..=rect.right() - 13.0, t);
    p.circle_filled(pos2(x, rect.center().y), 10.0, Color32::WHITE);
    resp
}

fn link_text(ui: &mut Ui, text: &str, url: &str) {
    if ui.link(text).on_hover_text(url).clicked() {
        open_url(url);
    }
}

fn meter(ui: &mut Ui, frac: f32, width: f32) {
    let a = accent(ui);
    bar(ui, frac, width, a);
}

/// An AdwBanner-like message.
fn message(ui: &mut Ui, color: Color32, head: &str, body: &str) {
    Frame::new()
        .fill(color.gamma_multiply(0.15))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(bold_text(head));
            ui.add(egui::Label::new(body).wrap());
        });
    ui.add_space(14.0);
}

/// The app icon (assets/haulmp-control.svg), painted so no SVG renderer is needed.
fn logo(ui: &mut Ui, size: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    paint_logo(ui.painter(), r);
}

fn paint_logo(p: &egui::Painter, r: Rect) {
    let s = r.width() / 256.0;
    let at = |x: f32, y: f32| pos2(r.left() + x * s, r.top() + y * s);
    let cr = |v: f32| CornerRadius::same((v * s).round().clamp(0.0, 255.0) as u8);
    let (amber, dark) = (Color32::from_rgb(255, 176, 32), Color32::from_rgb(16, 19, 24));
    p.rect_filled(Rect::from_min_max(at(8.0, 8.0), at(248.0, 248.0)), cr(56.0), Color32::from_rgb(30, 34, 43));
    p.line_segment([at(40.0, 196.0), at(216.0, 196.0)], Stroke::new(10.0 * s, Color32::from_rgb(58, 65, 80)));
    p.rect_filled(Rect::from_min_max(at(38.0, 86.0), at(154.0, 164.0)), cr(10.0), amber);
    p.rect_filled(Rect::from_min_max(at(162.0, 112.0), at(226.0, 183.0)), cr(12.0), amber);
    p.rect_filled(Rect::from_min_max(at(174.0, 120.0), at(208.0, 140.0)), cr(4.0), dark.gamma_multiply(0.75));
    for x in [72.0, 122.0, 200.0] {
        p.circle_filled(at(x, 176.0), 15.0 * s, dark);
        p.circle_filled(at(x, 176.0), 6.0 * s, amber);
    }
    p.circle_filled(at(190.0, 86.0), 7.0 * s, amber);
    let arc = |radius: f32, alpha: f32| {
        let pts: Vec<Pos2> = (0..=12).map(|i| {
            let a = std::f32::consts::FRAC_PI_2 * i as f32 / 12.0;
            at(188.0 + radius * a.sin(), 88.0 - radius * a.cos())
        }).collect();
        Shape::line(pts, Stroke::new(8.0 * s, amber.gamma_multiply(alpha)))
    };
    p.add(arc(26.0, 1.0));
    p.add(arc(48.0, 0.55));
}

fn section(title: &str) -> usize {
    if title.starts_with("Drive") {
        1
    } else if ["CPU", "Memory", "GPU", "Video"].iter().any(|p| title.starts_with(p)) {
        0
    } else {
        2
    }
}

fn fps_color(ui: &Ui, fps: u32) -> Color32 {
    if fps >= 50 {
        good_fg(ui)
    } else if fps >= 30 {
        ui.visuals().warn_fg_color
    } else {
        ui.visuals().error_fg_color
    }
}

fn fps_card(ui: &mut Ui, title: &str, sub: &str, r: (u32, u32)) {
    let mid = (r.0 + r.1) / 2;
    let c = fps_color(ui, mid);
    Frame::new().fill(ui.visuals().faint_bg_color).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(14)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).color(weak(ui)));
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 42.0), Layout::left_to_right(Align::Max), |ui| {
            ui.label(RichText::new(format!("{}–{}", r.0, r.1)).font(FontId::new(34.0, bold())).color(c));
            ui.label(RichText::new("FPS").color(weak(ui)));
        });
        bar(ui, mid as f32 / 120.0, ui.available_width(), c);
        ui.add_space(4.0);
        note(ui, sub);
    });
}

/// "Label 17–25 FPS" for a right-to-left suffix.
fn fps_text(ui: &mut Ui, label: &str, r: (u32, u32)) {
    let c = fps_color(ui, (r.0 + r.1) / 2);
    ui.label(RichText::new(format!("{}–{} FPS", r.0, r.1)).color(c));
    ui.label(RichText::new(label).color(weak(ui)));
}

fn pill(ui: &mut Ui, text: &str) {
    let a = ui.visuals().hyperlink_color;
    Frame::new()
        .fill(accent(ui).gamma_multiply(0.2))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(9, 2))
        .show(ui, |ui| ui.label(bold_text(text).color(a).small()));
}

fn number_badge(ui: &mut Ui, n: usize) {
    let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
    let a = accent(ui);
    ui.painter().circle_filled(r.center(), 12.0, a.gamma_multiply(0.2));
    ui.painter().text(r.center(), Align2::CENTER_CENTER, n.to_string(), FontId::new(13.0, bold()), ui.visuals().hyperlink_color);
}

/// A column of `width` in the middle of the available space.
fn centered<R>(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let pad = ((ui.available_width() - width) / 2.0).max(0.0);
    ui.horizontal(|ui| {
        ui.add_space(pad);
        ui.vertical(|ui| {
            ui.set_width(ui.available_width().min(width));
            add(ui)
        })
        .inner
    })
    .inner
}

fn page_title(ui: &mut Ui, title: &str, sub: &str) {
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(title).font(FontId::new(26.0, bold())));
        ui.add_space(4.0);
        let c = weak(ui);
        ui.add(egui::Label::new(RichText::new(sub).color(c)).wrap());
    });
    ui.add_space(20.0);
}

/// Back on the left, the page's actions on the right. Returns whether Back was pressed.
fn wizard_footer(ui: &mut Ui, back: bool, right: impl FnOnce(&mut Ui)) -> bool {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let pressed = back && ui.add(egui::Button::new("Back").min_size(vec2(80.0, 38.0))).clicked();
        ui.with_layout(Layout::right_to_left(Align::Center), right);
        pressed
    })
    .inner
}

fn page_dots(ui: &mut Ui, current: usize, n: usize) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
    let total = (n - 1) as f32 * 14.0 + 22.0;
    let mut x = r.center().x - total / 2.0;
    for i in 0..n {
        let w = if i == current { 22.0 } else { 8.0 };
        let c = match i.cmp(&current) {
            std::cmp::Ordering::Equal => accent(ui),
            std::cmp::Ordering::Less => accent(ui).gamma_multiply(0.45),
            _ => ui.visuals().widgets.hovered.bg_fill,
        };
        ui.painter().rect_filled(Rect::from_min_size(pos2(x, r.top()), vec2(w, 8.0)), CornerRadius::same(4), c);
        x += w + 6.0;
    }
}

fn check_row(ui: &mut Ui, first: bool, state: Step, title: &str, sub: &str, action: Option<(&str, &str)>) {
    row_with(
        ui,
        first,
        |ui| {
            ui.horizontal(|ui| {
                step_icon(ui, state);
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(bold_text(title));
                    let c = match state {
                        Step::Failed => ui.visuals().error_fg_color,
                        Step::Warn => ui.visuals().warn_fg_color,
                        _ => weak(ui),
                    };
                    ui.add(egui::Label::new(RichText::new(sub).color(c).small()).wrap());
                });
            });
        },
        |ui| {
            if let Some((label, url)) = action {
                if ui.button(label).clicked() {
                    open_url(url);
                }
            }
        },
    );
}

#[derive(Clone, Copy)]
enum Icon {
    List,
    Gauge,
    Pulse,
}

/// A small accent-tinted illustration tile.
fn feature_icon(ui: &mut Ui, icon: Icon, size: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let a = accent(ui);
    let p = ui.painter();
    let s = size / 40.0;
    p.rect_filled(r, CornerRadius::same((size * 0.28) as u8), a.gamma_multiply(0.18));
    let c = r.center();
    let st = Stroke::new(2.4 * s, a);
    let at = |x: f32, y: f32| c + vec2(x * s, y * s);
    match icon {
        Icon::List => {
            for y in [-8.0, 0.0, 8.0] {
                p.line_segment([at(-11.0, y), at(-8.5, y + 2.5)], st);
                p.line_segment([at(-8.5, y + 2.5), at(-4.5, y - 2.5)], st);
                p.line_segment([at(0.0, y), at(11.0, y)], st);
            }
        }
        Icon::Gauge => {
            let centre = at(0.0, 5.0);
            let arc: Vec<Pos2> = (0..=20)
                .map(|i| {
                    let t = std::f32::consts::PI * (1.0 + i as f32 / 20.0);
                    centre + vec2(t.cos(), t.sin()) * 12.0 * s
                })
                .collect();
            p.add(Shape::line(arc, st));
            let t = std::f32::consts::PI * 1.72;
            p.line_segment([centre, centre + vec2(t.cos(), t.sin()) * 9.0 * s], st);
            p.circle_filled(centre, 2.6 * s, a);
        }
        Icon::Pulse => {
            let pts = [(-13.0, 2.0), (-6.0, 2.0), (-3.0, -8.0), (1.0, 10.0), (4.0, 2.0), (13.0, 2.0)];
            p.add(Shape::line(pts.iter().map(|(x, y)| at(*x, *y)).collect(), st));
        }
    }
}

#[derive(Clone, Copy)]
enum Mock {
    Launch,
    Login,
    Drive,
}

/// A tiny drawing of a window, for the "how it works" steps.
fn mock(ui: &mut Ui, m: Mock) {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, (w * 0.62).min(150.0)), Sense::hover());
    let v = ui.visuals();
    let (hair, a, text, field) = (hairline(ui), accent(ui), v.text_color(), v.widgets.inactive.bg_fill);
    let p = ui.painter();
    p.rect(r, CornerRadius::same(10), v.window_fill, Stroke::new(1.0, hair), egui::StrokeKind::Inside);
    let bar_y = r.top() + 20.0;
    p.hline(r.x_range(), bar_y, Stroke::new(1.0, hair));
    for i in 0..3 {
        p.circle_filled(pos2(r.right() - 12.0 - i as f32 * 11.0, r.top() + 10.0), 3.2, hair);
    }
    let body = Rect::from_min_max(pos2(r.left(), bar_y), r.max).shrink(12.0);
    let line = |x: f32, y: f32, len: f32, h: f32, c: Color32| {
        p.rect_filled(Rect::from_min_size(pos2(x, y), vec2(len, h)), CornerRadius::same((h / 2.0) as u8), c)
    };
    match m {
        Mock::Launch => {
            line(body.left(), body.top() + 2.0, body.width() * 0.45, 10.0, text.gamma_multiply(0.7));
            line(body.left(), body.top() + 18.0, body.width() * 0.65, 6.0, field);
            let pill = Rect::from_center_size(pos2(body.center().x, body.bottom() - 15.0), vec2(body.width() * 0.5, 28.0));
            p.rect_filled(pill, CornerRadius::same(14), a);
            p.text(pill.center(), Align2::CENTER_CENTER, "Launch", FontId::new(12.5, bold()), text_on(a));
        }
        Mock::Login => {
            p.text(pos2(body.center().x, body.top() + 4.0), Align2::CENTER_TOP, "HaulMP", FontId::new(12.5, bold()), text);
            let fw = body.width() * 0.7;
            for (i, y) in [24.0, 44.0].iter().enumerate() {
                let f = Rect::from_min_size(pos2(body.center().x - fw / 2.0, body.top() + y), vec2(fw, 14.0));
                p.rect_filled(f, CornerRadius::same(4), field);
                line(f.left() + 6.0, f.center().y - 2.0, fw * if i == 0 { 0.35 } else { 0.25 }, 4.0, text.gamma_multiply(0.35));
            }
            let b = Rect::from_center_size(pos2(body.center().x, body.top() + 78.0), vec2(fw * 0.6, 20.0));
            if b.bottom() < body.bottom() + 6.0 {
                p.rect_filled(b, CornerRadius::same(10), a);
                p.text(b.center(), Align2::CENTER_CENTER, "Log in", FontId::new(11.0, bold()), text_on(a));
            }
        }
        Mock::Drive => {
            let s = body.height().min(body.width());
            paint_logo(p, Rect::from_center_size(body.center(), vec2(s, s)));
        }
    }
}

fn bar(ui: &mut Ui, frac: f32, width: f32, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(3), ui.visuals().widgets.inactive.bg_fill);
    let mut f = r;
    f.set_width((r.width() * frac.clamp(0.0, 1.0)).max(6.0));
    p.rect_filled(f, CornerRadius::same(3), color);
}

fn step_icon(ui: &mut Ui, state: Step) {
    if state == Step::Running {
        ui.add(egui::Spinner::new().size(20.0));
        return;
    }
    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
    let (c, p) = (r.center(), ui.painter());
    let white = Stroke::new(2.0, Color32::WHITE);
    match state {
        Step::Done => {
            p.circle_filled(c, 10.0, GOOD);
            p.line_segment([c + vec2(-4.5, 0.0), c + vec2(-1.0, 3.5)], white);
            p.line_segment([c + vec2(-1.0, 3.5), c + vec2(5.0, -3.5)], white);
        }
        Step::Warn => {
            p.circle_filled(c, 10.0, WARN);
            p.line_segment([c + vec2(0.0, -5.0), c + vec2(0.0, 1.0)], white);
            p.circle_filled(c + vec2(0.0, 4.5), 1.3, Color32::WHITE);
        }
        Step::Failed => {
            p.circle_filled(c, 10.0, BAD);
            p.line_segment([c + vec2(-4.0, -4.0), c + vec2(4.0, 4.0)], white);
            p.line_segment([c + vec2(4.0, -4.0), c + vec2(-4.0, 4.0)], white);
        }
        _ => {
            p.circle_stroke(c, 9.0, Stroke::new(1.5, ui.visuals().weak_text_color()));
        }
    }
}

// ------------------------------------------------------------------ UI

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.poll();
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        let (window, header) = (ui.visuals().panel_fill, ui.visuals().window_fill);
        egui::Panel::top("header").frame(Frame::new().fill(header).inner_margin(Margin::symmetric(12, 6))).show(ui, |ui| self.header(ui));
        egui::Panel::bottom("status").frame(Frame::new().fill(window).inner_margin(Margin::symmetric(12, 4))).show(ui, |ui| self.footer(ui));
        egui::CentralPanel::default().frame(Frame::new().fill(window).inner_margin(Margin::same(18))).show(ui, |ui| {
            if self.onboarding.is_some() {
                self.onboarding_ui(ui);
            } else {
                match self.tab {
                    Tab::Play => self.play_tab(ui),
                    Tab::Live => self.live_tab(ui),
                    Tab::System => self.system_tab(ui),
                    Tab::Community => self.community_tab(ui),
                }
            }
        });
        self.toast_ui(ui.ctx());
        self.screenshot(ui.ctx());
    }
}

impl App {
    /// --screenshot FILE: once data has loaded and any check is done, save the window as PNG and quit.
    fn screenshot(&mut self, ctx: &egui::Context) {
        let Some((path, requested)) = &mut self.shot else { return };
        let ready = ctx.input(|i| i.time) > 4.0 && !self.bench_running && !self.live_fetching;
        if *requested || !ready {
            return;
        }
        *requested = true;
        let (path, ctx2) = (path.clone(), ctx.clone());
        ctx.request_screenshot(move |img| {
            if let Err(e) = save_png(&path, &img) {
                eprintln!("screenshot failed: {e}");
            }
            ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx2.request_repaint();
        });
    }

    /// A header bar with a centred view switcher.
    fn header(&mut self, ui: &mut Ui) {
        let bar = ui
            .horizontal(|ui| {
                ui.set_min_height(36.0);
                logo(ui, 26.0);
                ui.label(bold_text("HaulMP Control"));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    let running = !self.procs.is_empty();
                    ui.label(RichText::new("HaulMP").color(weak(ui))).on_hover_text(if running { "HaulMP is running" } else { "HaulMP is not running" });
                    dot(ui, if running { GOOD } else { hairline(ui) });
                    ui.add_space(10.0);
                    ui.label(RichText::new("Steam").color(weak(ui))).on_hover_text(if self.steam_up { "Steam is running" } else { "Steam is not running" });
                    dot(ui, if self.steam_up { GOOD } else { hairline(ui) });
                });
            })
            .response
            .rect;
        if self.onboarding.is_some() {
            return;
        }
        let tabs = [(Tab::Play, "Play"), (Tab::Live, "Live"), (Tab::System, "System"), (Tab::Community, "Community")];
        let size = vec2(108.0, 32.0);
        let width = size.x * tabs.len() as f32 + 4.0 * (tabs.len() - 1) as f32;
        let rect = Rect::from_center_size(bar.center(), vec2(width, size.y));
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (tab, label) in tabs {
                let on = self.tab == tab;
                let text = if on { bold_text(label) } else { RichText::new(label) };
                if ui.add(egui::Button::new(text).frame_when_inactive(on).min_size(size)).clicked() {
                    self.tab = tab;
                    if tab == Tab::Live && self.live.is_none() {
                        self.fetch_live();
                    }
                }
            }
        });
    }

    fn footer(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if let Some(b) = self.busy {
                ui.add(egui::Spinner::new().size(12.0));
                ui.label(RichText::new(format!("{}…", capitalize(b))).small());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                link_text(ui, "taymaerz.de", AUTHOR_URL);
                let c = weak(ui);
                ui.label(RichText::new(format!("{VERSION} · Unofficial, not affiliated with HaulMP or haulmp.online · Made by Tay März ·")).color(c).small());
            });
        });
    }

    /// An AdwToast: a pill at the bottom of the window that goes away by itself.
    fn toast_ui(&mut self, ctx: &egui::Context) {
        let Some((text, at)) = &self.toast else { return };
        if at.elapsed() > Duration::from_secs(5) {
            self.toast = None;
            return;
        }
        egui::Area::new(egui::Id::unique("haulmp-toast")).order(egui::Order::Foreground).anchor(Align2::CENTER_BOTTOM, vec2(0.0, -44.0)).show(ctx, |ui| {
            let bg = if ui.visuals().dark_mode { Color32::from_rgb(72, 72, 78) } else { Color32::from_rgb(52, 52, 56) };
            Frame::new()
                .fill(bg)
                .corner_radius(CornerRadius::same(255))
                .inner_margin(Margin::symmetric(22, 10))
                .show(ui, |ui| ui.label(RichText::new(text.as_str()).color(Color32::WHITE)));
        });
    }

    // -------------------------------------------------------------- onboarding

    fn onboarding_ui(&mut self, ui: &mut Ui) {
        let Some(page) = self.onboarding.as_ref().map(|o| o.page) else { return };
        let mut go: Option<usize> = None;
        let (mut start, mut finish, mut skip) = (false, false, false);
        ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            centered(ui, 680.0, |ui| {
                ui.add_space(6.0);
                page_dots(ui, page, 4);
                ui.add_space(22.0);
                match page {
                    0 => self.intro_welcome(ui, &mut go, &mut skip),
                    1 => self.intro_checklist(ui, &mut go, &mut start),
                    2 => self.intro_setup(ui, &mut go, &mut start),
                    _ => self.intro_done(ui, &mut finish),
                }
                ui.add_space(24.0);
            });
        });
        if let (Some(p), Some(ob)) = (go, &mut self.onboarding) {
            ob.page = p;
        }
        if start {
            if let Some(ob) = &mut self.onboarding {
                ob.page = 2;
            }
            self.run_setup();
        }
        if finish {
            self.finish_setup();
        }
        if skip {
            self.onboarding = None;
        }
    }

    fn intro_welcome(&mut self, ui: &mut Ui, go: &mut Option<usize>, skip: &mut bool) {
        ui.vertical_centered(|ui| {
            logo(ui, 120.0);
            ui.add_space(12.0);
            ui.label(RichText::new("Welcome to HaulMP Control").font(FontId::new(28.0, bold())));
            ui.add_space(4.0);
            let c = weak(ui);
            ui.label(RichText::new("Drive HaulMP, the Euro Truck Simulator 2 multiplayer, on Linux.\nSetting it up takes about five minutes and one click.").color(c));
        });
        ui.add_space(24.0);
        group(ui, "", |ui| {
            let rows = [
                (Icon::List, "Sets everything up for you", "Finds your game, downloads HaulMP and prepares Proton. No terminal, nothing to install."),
                (Icon::Gauge, "Tells you how well it will run", "A quick PC check with an FPS estimate and the settings that help most."),
                (Icon::Pulse, "Shows what's going on", "HaulMP's logs live, who's online right now and upcoming convoys."),
            ];
            for (i, (icon, title, sub)) in rows.into_iter().enumerate() {
                row_with(
                    ui,
                    i == 0,
                    |ui| {
                        ui.horizontal(|ui| {
                            feature_icon(ui, icon, 40.0);
                            ui.add_space(6.0);
                            ui.vertical(|ui| {
                                ui.label(bold_text(title));
                                note(ui, sub);
                            });
                        });
                    },
                    |_| {},
                );
            }
        });
        ui.vertical_centered(|ui| {
            if suggested(ui, "Get Started", true).clicked() {
                *go = Some(1);
            }
            if self.state.setup_done {
                ui.add_space(4.0);
                *skip = ui.add(egui::Button::new("Skip").frame_when_inactive(false)).clicked();
            }
        });
    }

    fn intro_checklist(&mut self, ui: &mut Ui, go: &mut Option<usize>, start: &mut bool) {
        page_title(ui, "Before We Start", "HaulMP Control checks these for you. Fix anything marked red, then press Check Again.");
        let found = self.inst.is_ok();
        let played = self.inst.as_ref().is_ok_and(|i| i.documents().is_dir());
        let hdd = !self.hdd_rows().is_empty();
        let err = self.inst.as_ref().err().cloned().unwrap_or_default();
        group(ui, "", |ui| {
            check_row(
                ui,
                true,
                if found { Step::Done } else { Step::Failed },
                "Steam and Euro Truck Simulator 2",
                if found { "Found in your Steam library." } else { &err },
                (!found).then_some(("Open in Steam", "steam://store/227300")),
            );
            check_row(
                ui,
                false,
                if !found { Step::Waiting } else if played { Step::Done } else { Step::Warn },
                "ETS2 started once",
                if played { "Your ETS2 profile folder exists." } else { "Start ETS2 once from Steam, create a profile, then quit. HaulMP needs that profile." },
                (found && !played).then_some(("Start ETS2", "steam://run/227300")),
            );
            check_row(
                ui,
                false,
                if !found { Step::Waiting } else if hdd { Step::Failed } else { Step::Done },
                "Game on an SSD",
                if hdd {
                    "ETS2 is on a hard drive and HaulMP times out there. In Steam: right-click ETS2 › Properties › Installed Files › Move install folder."
                } else {
                    "HaulMP checks several GB of files at every start. An SSD does that in seconds."
                },
                None,
            );
            check_row(ui, false, Step::Waiting, "A HaulMP account", "Free. You log in when HaulMP starts for the first time.", Some(("Create Account", "https://haulmp.com")));
        });
        let mut refresh = false;
        if wizard_footer(ui, true, |ui| {
            *start = suggested(ui, "Continue", found).on_disabled_hover_text("Install ETS2 in Steam first").clicked();
            refresh = ui.button("Check Again").clicked();
        }) {
            *go = Some(0);
        }
        if refresh {
            self.refresh();
            self.toast("Checked again");
        }
    }

    fn intro_setup(&mut self, ui: &mut Ui, go: &mut Option<usize>, start: &mut bool) {
        let Some(ob) = &self.onboarding else { return };
        let (running, finished, steps) = (ob.running, ob.finished, ob.steps.clone());
        let failed = finished == Some(false);
        page_title(
            ui,
            if failed { "Setup Hit a Problem" } else { "Setting Things Up" },
            if failed { "Read the red line below and fix it, then press Try Again." } else { "This takes a few minutes, mostly for Microsoft WebView2. Nothing needs your input." },
        );
        let done = steps.iter().filter(|s| matches!(s.0, Step::Done | Step::Warn)).count();
        ui.add(egui::ProgressBar::new(done as f32 / steps.len() as f32).desired_height(8.0).corner_radius(CornerRadius::same(4)).animate(running));
        ui.add_space(14.0);
        group(ui, "", |ui| {
            for (i, ((state, text), (name, desc))) in steps.iter().zip(STEPS).enumerate() {
                check_row(ui, i == 0, *state, name, if text.is_empty() { desc } else { text.as_str() }, None);
            }
        });
        if steps[0].0 != Step::Waiting {
            egui::CollapsingHeader::new("Details").default_open(failed).show(ui, |ui| {
                let lines: Vec<&(String, String)> = self.logs.iter().filter(|(s, _)| s == "setup").collect();
                card(ui, 10, |ui| {
                    ScrollArea::vertical().max_height(200.0).stick_to_bottom(true).auto_shrink([false, true]).show(ui, |ui| {
                        for (_, l) in lines {
                            let c = if is_alert(l) { ui.visuals().error_fg_color } else { ui.visuals().text_color() };
                            ui.label(RichText::new(l).monospace().color(c));
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }
        if wizard_footer(ui, !running, |ui| {
            let label = if running { "Setting Up…" } else if failed { "Try Again" } else { "Start" };
            *start = suggested(ui, label, !running).clicked();
        }) {
            *go = Some(1);
        }
    }

    fn intro_done(&mut self, ui: &mut Ui, finish: &mut bool) {
        page_title(ui, "You're Ready to Drive", "Here's what happens when you press Launch.");
        ui.columns(3, |cols| {
            let steps = [
                (Mock::Launch, "Press Launch", "Steam starts if it isn't running, then HaulMP."),
                (Mock::Login, "Log in to HaulMP", "Its window opens. The very first start can take a minute."),
                (Mock::Drive, "Pick a profile and drive", "HaulMP opens ETS2 for you. Choose your profile and go."),
            ];
            for (i, (col, (m, title, sub))) in cols.iter_mut().zip(steps).enumerate() {
                // columns justify text by default; plain left-aligned text reads better here
                col.with_layout(Layout::top_down(Align::Min), |ui| {
                mock(ui, m);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    number_badge(ui, i + 1);
                    ui.label(bold_text(title));
                });
                note(ui, sub);
                });
            }
        });
        ui.add_space(24.0);
        let summary = self.estimate.as_ref().map(|e| e.summary.clone());
        group(ui, "Good to Know", |ui| {
            row(ui, true, "Something not working?", "The Play tab shows HaulMP's logs live. Press Copy there to share them when you ask for help.", |_| {});
            if let Some(s) = &summary {
                row(ui, false, "How it will run", s, |_| {});
            }
            row(ui, false, "Add to the application menu", "Start HaulMP Control like any other game", |ui| {
                if let Some(ob) = &mut self.onboarding {
                    switch(ui, &mut ob.menu_entry);
                }
            });
        });
        wizard_footer(ui, false, |ui| *finish = suggested(ui, "Start Driving", true).clicked());
    }

    /// Steam → HaulMP → ETS2, live from the process scan, while a launch is under way.
    fn launch_tracker(&mut self, ui: &mut Ui) {
        let names: Vec<String> = self.procs.iter().map(|p| p.name.to_lowercase()).collect();
        let ets2 = names.iter().any(|n| n.contains("eurotrucks2"));
        let haulmp = ets2 || names.iter().any(|n| n.contains("haulmp"));
        if !haulmp && !self.launch_at.is_some_and(|t| t.elapsed() < Duration::from_secs(300)) {
            return;
        }
        let stages = [
            (self.steam_up || haulmp, "Steam", "Starting Steam…"),
            (haulmp, "HaulMP", "Starting HaulMP. The very first start can take a minute."),
            (ets2, "Euro Truck Simulator 2", "Log in to HaulMP in its window. HaulMP then starts ETS2."),
        ];
        let current = stages.iter().position(|s| !s.0);
        panel(ui, "", |ui| {
            ui.horizontal(|ui| {
                for (i, (ok, name, _)) in stages.iter().enumerate() {
                    if i > 0 {
                        ui.label(RichText::new("  →  ").color(weak(ui)));
                    }
                    step_icon(ui, if *ok { Step::Done } else if Some(i) == current { Step::Running } else { Step::Waiting });
                    ui.label(if Some(i) == current { bold_text(*name) } else { RichText::new(*name) });
                }
            });
            ui.add_space(4.0);
            note(ui, current.map(|i| stages[i].2).unwrap_or("You're on the road. Drive safe!"));
        });
    }

    // -------------------------------------------------------------- play

    fn play_tab(&mut self, ui: &mut Ui) {
        let hdd = self.hdd_rows();
        if let Err(e) = &self.inst {
            let e = e.clone();
            message(ui, BAD, "Euro Truck Simulator 2 was not found", &e);
        } else if !hdd.is_empty() {
            message(
                ui,
                BAD,
                "Your game is on a hard drive",
                &format!(
                    "{} {} on an HDD. HaulMP checks several GB of skin and event packs at start and times out on hard drives. \
                     Move ETS2 to an SSD in Steam: right-click ETS2 › Properties › Installed Files › Move install folder.",
                    hdd.join(", "),
                    if hdd.len() == 1 { "is" } else { "are" }
                ),
            );
        }

        let running = !self.procs.is_empty();
        let mut act = None;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let (head, sub) = if running {
                    ("HaulMP is running", "Its logs and disk reads are shown below.".to_string())
                } else if let Some(b) = self.busy {
                    ("Working…", format!("{}…", capitalize(b)))
                } else {
                    ("Ready to Drive", "Launch starts Steam if needed, then HaulMP, which opens ETS2.".to_string())
                };
                ui.heading(head);
                let c = weak(ui);
                ui.label(RichText::new(sub).color(c));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can = self.busy.is_none() && !running && self.inst.is_ok();
                if suggested(ui, if running { "Running" } else { "Launch" }, can).clicked() {
                    act = Some("launch");
                }
                ui.add_space(4.0);
                if ui.button("Stop").on_hover_text("Close HaulMP and ETS2 and shut down the Wine prefix").clicked() {
                    act = Some("stop");
                }
                if ui.button("Repair").on_hover_text("Set up the ETS2 prefix again: WebView2, drive E:, DirectStorage").clicked() {
                    act = Some("repair");
                }
                if ui.button("Setup…").on_hover_text("Run the first-time setup again").clicked() {
                    act = Some("setup");
                }
            });
        });
        match act {
            Some("launch") => self.launch(),
            Some("repair") => self.repair(),
            Some("stop") => self.stop(),
            Some("setup") => self.onboarding = Some(new_onboarding()),
            _ => {}
        }
        ui.add_space(16.0);
        self.launch_tracker(ui);

        let left_w = (ui.available_width() * 0.38).clamp(340.0, 480.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(left_w, ui.available_height()), Layout::top_down(Align::Min), |ui| {
                ScrollArea::vertical().id_salt("left").auto_shrink([false; 2]).show(ui, |ui| {
                    self.game_group(ui);
                    self.storage_group(ui);
                    self.procs_group(ui);
                });
            });
            ui.add_space(10.0);
            ui.allocate_ui_with_layout(ui.available_size(), Layout::top_down(Align::Min), |ui| self.logs_group(ui));
        });
    }

    fn game_group(&mut self, ui: &mut Ui) {
        group(ui, "Game", |ui| {
            let (ets2, found) = match &self.inst {
                Ok(i) => (i.ets2_dir.display().to_string(), true),
                Err(_) => ("Install it in Steam".to_string(), false),
            };
            row(ui, true, "Euro Truck Simulator 2", &ets2, |ui| {
                let c = if found { good_fg(ui) } else { ui.visuals().error_fg_color };
                ui.label(RichText::new(if found { "Found" } else { "Missing" }).color(c));
            });
            let exe = self.state.exe.as_ref().map(|p| p.display().to_string());
            row(ui, false, "HaulMP installer", exe.as_deref().unwrap_or("Setup downloads it from haulmp.com"), |ui| {
                let c = if exe.is_some() { good_fg(ui) } else { ui.visuals().warn_fg_color };
                ui.label(RichText::new(if exe.is_some() { "Ready" } else { "Missing" }).color(c));
            });
            if let Some(l) = self.live.as_ref().filter(|l| !l.client_version.is_empty()) {
                row(ui, false, "Latest HaulMP", "", |ui| {
                    ui.label(RichText::new(&l.client_version).color(weak(ui)));
                });
            }
        });
    }

    fn storage_group(&mut self, ui: &mut Ui) {
        group_title(ui, "Storage");
        note(ui, "HaulMP needs an SSD: it checks GBs of packs with a 1-minute timeout.");
        ui.add_space(4.0);
        group(ui, "", |ui| {
            if self.storage.is_empty() {
                row(ui, true, "No game files yet", "Install ETS2 in Steam to see where it lives.", |_| {});
            }
            for (i, r) in self.storage.iter().enumerate() {
                row(ui, i == 0, r.label, &r.path.display().to_string(), |ui| match r.kind {
                    None => {
                        ui.label(RichText::new("Not created yet").color(ui.visuals().warn_fg_color));
                    }
                    Some(k) => {
                        let c = if k == DiskKind::Hdd { ui.visuals().error_fg_color } else { good_fg(ui) };
                        ui.label(RichText::new(k.label()).color(c));
                        if let Some(f) = r.free {
                            ui.label(RichText::new(format!("{:.0} GB free ·", f as f64 / 1e9)).color(weak(ui)));
                        }
                    }
                });
            }
        });
    }

    fn procs_group(&mut self, ui: &mut Ui) {
        group(ui, "Processes", |ui| {
            if self.procs.is_empty() {
                row(ui, true, "Not running", "Disk reads stuck at 0 MB/s during start mean HaulMP is hanging.", |_| {});
            }
            for (i, p) in self.procs.iter().enumerate() {
                row(ui, i == 0, p.name.as_str(), &format!("PID {} · {:.0} MB RAM", p.pid, p.rss as f64 / 1048576.0), |ui| {
                    ui.label(RichText::new(format!("{:.1} MB/s", p.rate)).monospace());
                    meter(ui, (p.rate / sys::GOOD_READ_MBS) as f32, 70.0);
                });
            }
        });
    }

    fn logs_group(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(bold_text("Logs"));
            ui.add_space(8.0);
            ui.add(TextEdit::singleline(&mut self.filter).hint_text("Filter").desired_width(180.0));
            ui.checkbox(&mut self.errors_only, "Errors only");
            ui.checkbox(&mut self.autoscroll, "Follow");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Clear").clicked() {
                    self.logs.clear();
                }
                if ui.button("Copy").on_hover_text("Copy the visible lines, e.g. for a bug report").clicked() {
                    let text: Vec<String> = self.visible_logs().iter().map(|(s, l)| format!("[{s}] {l}")).collect();
                    ui.ctx().copy_text(text.join("\n"));
                    self.toast("Log copied");
                }
            });
        });
        ui.add_space(4.0);
        let lines = self.visible_logs();
        let mono = egui::TextStyle::Monospace.resolve(ui.style());
        let row_h = ui.text_style_height(&egui::TextStyle::Monospace);
        let (text, faint, info, bad) = (ui.visuals().text_color(), weak(ui), ui.visuals().hyperlink_color, ui.visuals().error_fg_color);
        card(ui, 10, |ui| {
            ui.set_min_height(ui.available_height());
            ui.spacing_mut().item_spacing.y = 0.0;
            if lines.is_empty() {
                ui.label(RichText::new("No log lines yet. They appear here when HaulMP starts.").color(faint));
            }
            ScrollArea::both().auto_shrink([false; 2]).stick_to_bottom(self.autoscroll).show_rows(ui, row_h, lines.len(), |ui, range| {
                for (src, line) in &lines[range] {
                    // one layout job per line: a fixed-width source column, then the text
                    let mut job = egui::text::LayoutJob::default();
                    let sc = if matches!(src.as_str(), "launcher" | "setup" | "repair") { info } else { faint };
                    let src: String = src.chars().take(18).collect();
                    job.append(&format!("{src:<19}"), 0.0, egui::TextFormat::simple(mono.clone(), sc));
                    job.append(line, 0.0, egui::TextFormat::simple(mono.clone(), if is_alert(line) { bad } else { text }));
                    ui.add(egui::Label::new(job).extend());
                }
            });
        });
    }

    fn visible_logs(&self) -> Vec<(String, String)> {
        let f = self.filter.to_lowercase();
        self.logs
            .iter()
            .filter(|(_, l)| !self.errors_only || is_alert(l))
            .filter(|(s, l)| f.is_empty() || l.to_lowercase().contains(&f) || s.to_lowercase().contains(&f))
            .cloned()
            .collect()
    }

    // -------------------------------------------------------------- live

    fn live_tab(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.heading("Live on HaulMP");
                let c = weak(ui);
                ui.label(RichText::new("From stats.haulmp.online and events.haulmp.online, refreshed every minute.").color(c));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add_enabled(!self.live_fetching, egui::Button::new("Refresh")).clicked() {
                    self.fetch_live();
                }
                if self.live_fetching {
                    ui.add(egui::Spinner::new());
                } else if let Some(t) = self.live_at {
                    ui.label(RichText::new(format!("Updated {} s ago", t.elapsed().as_secs())).color(weak(ui)));
                }
            });
        });
        ui.add_space(16.0);

        let Some(l) = self.live.clone() else {
            match &self.live_err {
                Some(e) => message(ui, BAD, "Could not load live data", e),
                None => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new());
                        ui.label("Loading…");
                    });
                }
            }
            return;
        };

        ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            panel(ui, "Right Now", |ui| {
                let stats = [
                    ("Drivers online", format!("{} / {}", l.players, l.capacity)),
                    ("Driving", l.moving.to_string()),
                    ("Average speed", format!("{:.0} km/h", l.avg_speed)),
                    ("Convoys", l.convoys_now.to_string()),
                    ("Road events", l.road_events.to_string()),
                    ("Record", l.record.to_string()),
                ];
                ui.columns(stats.len(), |cols| {
                    for (ui, (name, value)) in cols.iter_mut().zip(stats) {
                        ui.label(RichText::new(value).font(FontId::new(22.0, bold())));
                        ui.label(RichText::new(name).color(weak(ui)).small());
                    }
                });
            });

            panel(ui, "Drivers Online, Last 24 Hours", |ui| {
                note(ui, format!("Peak {} · average {}", l.peak, l.average));
                chart(ui, &l.history);
            });

            let now_ms = net::now_secs() as f64 * 1000.0;
            ui.columns(2, |cols| {
                let ui = &mut cols[0];
                group(ui, "Servers", |ui| {
                    for (i, s) in l.servers.iter().enumerate() {
                        let sub = s.game_time(now_ms).map(|t| format!("In-game time {t}")).unwrap_or_default();
                        row(ui, i == 0, s.name.as_str(), &sub, |ui| {
                            if !s.online {
                                ui.label(RichText::new("Offline").color(ui.visuals().error_fg_color));
                            }
                            ui.label(RichText::new(format!("{} / {}", s.players, s.capacity)).color(weak(ui)));
                            meter(ui, s.players as f32 / s.capacity.max(1) as f32, 90.0);
                        });
                    }
                });
                group(ui, "Services", |ui| {
                    for (i, (name, ok, ms)) in l.services.iter().enumerate() {
                        row(ui, i == 0, name.as_str(), "", |ui| {
                            if *ok {
                                ui.label(RichText::new(format!("{ms} ms")).color(weak(ui)));
                                dot(ui, GOOD);
                            } else {
                                ui.label(RichText::new("Down").color(ui.visuals().error_fg_color));
                            }
                        });
                    }
                });
                group(ui, "Busiest Cities", |ui| {
                    for (i, (city, country, n)) in l.cities.iter().take(8).enumerate() {
                        row(ui, i == 0, city.as_str(), country, |ui| {
                            ui.label(RichText::new(format!("{n} drivers")).color(weak(ui)));
                        });
                    }
                });

                let ui = &mut cols[1];
                group(ui, "Upcoming Convoys", |ui| {
                    if let Some(e) = &self.events_err {
                        row(ui, true, "Could not load events", e, |_| {});
                    } else if self.events.is_empty() {
                        row(ui, true, "No convoys planned right now", "", |_| {});
                    }
                    let now = net::now_secs();
                    for (i, ev) in self.events.iter().enumerate() {
                        row_with(
                            ui,
                            i == 0,
                            |ui| {
                                ui.label(bold_text(&ev.title));
                                ui.label(format!("{}  →  {}", ev.from, ev.to));
                                note(
                                    ui,
                                    format!(
                                        "Departs {} · meet-up {} · {}{}",
                                        net::local_time(ev.departure, true),
                                        net::local_time(ev.meetup, false),
                                        ev.server,
                                        if ev.organizer.is_empty() { String::new() } else { format!(" · by {}", ev.organizer) }
                                    ),
                                );
                                if !ev.dlc.is_empty() || ev.voice_url.starts_with("https://") {
                                    ui.horizontal(|ui| {
                                        if !ev.dlc.is_empty() {
                                            ui.label(RichText::new(format!("Needs DLC: {}", ev.dlc)).color(ui.visuals().warn_fg_color).small());
                                        }
                                        if ev.voice_url.starts_with("https://") {
                                            link_text(ui, "Voice chat", &ev.voice_url);
                                        }
                                    });
                                }
                            },
                            |ui| {
                                ui.label(RichText::new(net::relative(ev.departure - now)).color(ui.visuals().hyperlink_color));
                            },
                        );
                    }
                    link_row(ui, false, true, "All events", "Sign up and see past convoys", "https://events.haulmp.online");
                });
                group(ui, "Popular Trucks", |ui| {
                    let max = l.trucks.iter().map(|t| t.1).max().unwrap_or(1).max(1);
                    for (i, (brand, n)) in l.trucks.iter().take(8).enumerate() {
                        row(ui, i == 0, brand.as_str(), "", |ui| {
                            ui.label(RichText::new(n.to_string()).color(weak(ui)));
                            meter(ui, *n as f32 / max as f32, 120.0);
                        });
                    }
                });
            });
        });
    }

    // -------------------------------------------------------------- system

    fn system_tab(&mut self, ui: &mut Ui) {
        let has = self.estimate.is_some() || !self.bench.is_empty();
        if !has && !self.bench_running {
            ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                centered(ui, 560.0, |ui| {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| {
                        feature_icon(ui, Icon::Gauge, 96.0);
                        ui.add_space(16.0);
                        ui.label(RichText::new("How Well Will ETS2 Run?").font(FontId::new(26.0, bold())));
                        ui.add_space(4.0);
                        let c = weak(ui);
                        ui.label(RichText::new("A 20-second check of your CPU, graphics card, memory and drives. You get an FPS estimate and the settings that help most.").color(c));
                        ui.add_space(18.0);
                        if suggested(ui, "Run Check", true).clicked() {
                            self.run_bench();
                        }
                        ui.add_space(6.0);
                        note(ui, "The drive test writes and reads a 256 MB temporary file, then deletes it.");
                    });
                });
            });
            return;
        }

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.heading("System Check");
                let c = weak(ui);
                ui.label(RichText::new("How ETS2 with HaulMP will run on this PC, and what to change.").color(c));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if suggested(ui, if self.bench_running { "Checking…" } else { "Check Again" }, !self.bench_running).clicked() {
                    self.run_bench();
                }
                ui.add_space(4.0);
                if ui.add_enabled(!self.bench_running, egui::Button::new("Copy Report")).on_hover_text("For bug reports").clicked() {
                    let mut r = vec![format!("HaulMP Control {VERSION} system check")];
                    if let Some(e) = &self.estimate {
                        r.push(e.summary.clone());
                        r.extend(e.presets.iter().map(|p| format!("{}: open roads {}-{} FPS, hotspots {}-{} FPS", p.name, p.open.0, p.open.1, p.busy.0, p.busy.1)));
                    }
                    r.extend(self.bench.iter().map(|i| format!("[{}] {}: {}", kind_label(i.kind), i.title, i.value)));
                    ui.ctx().copy_text(r.join("\n"));
                    self.toast("Report copied");
                }
            });
        });
        ui.add_space(16.0);

        ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            match self.estimate.clone() {
                Some(e) => self.estimate_ui(ui, &e),
                None => {
                    panel(ui, "", |ui| {
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new());
                            ui.label(bold_text("Checking your PC…"));
                        });
                        note(ui, "Your FPS estimate appears here when every check is done. It takes about 20 seconds.");
                    });
                }
            }
            for (s, name) in ["Hardware", "Drives", "Game and Linux"].iter().enumerate() {
                let items: Vec<&Item> = self.bench.iter().filter(|it| section(&it.title) == s).collect();
                if items.is_empty() {
                    continue;
                }
                group(ui, name, |ui| {
                    for (i, it) in items.into_iter().enumerate() {
                        row_with(
                            ui,
                            i == 0,
                            |ui| {
                                ui.label(it.title.as_str());
                                ui.add(egui::Label::new(RichText::new(&it.value).color(weak(ui))).wrap());
                                if !it.detail.is_empty() && it.kind != Kind::Good {
                                    note(ui, it.detail.clone());
                                }
                            },
                            |ui| {
                                ui.label(RichText::new(kind_label(it.kind)).color(kind_fg(ui, it.kind)));
                                dot(ui, kind_color(it.kind));
                            },
                        );
                    }
                });
            }
        });
    }

    fn estimate_ui(&self, ui: &mut Ui, e: &sys::Estimate) {
        let high = e.presets.iter().find(|p| p.name == "High").unwrap_or(&e.presets[0]);
        panel(ui, "What to Expect", |ui| {
            ui.columns(2, |cols| {
                fps_card(&mut cols[0], "Open roads", "Driving between cities", high.open);
                fps_card(&mut cols[1], "Busy hotspots", "Prague–Frankfurt, big convoys, city centres", high.busy);
            });
            ui.add_space(10.0);
            ui.add(egui::Label::new(e.summary.as_str()).wrap());
            note(
                ui,
                format!(
                    "Estimate for the High preset at 1080p to 1440p. {}",
                    if e.gpu_known { "Mods, weather and traffic change the real numbers." } else { "Your graphics card is not in the list, so the graphics part is a guess." }
                ),
            );
        });
        group(ui, "Presets", |ui| {
            for (i, p) in e.presets.iter().enumerate() {
                row_with(
                    ui,
                    i == 0,
                    |ui| {
                        ui.horizontal(|ui| {
                            ui.label(bold_text(p.name));
                            if p.name == e.recommended {
                                pill(ui, "Recommended");
                            }
                        });
                    },
                    |ui| {
                        fps_text(ui, "Hotspots", p.busy);
                        ui.add_space(18.0);
                        fps_text(ui, "Open roads", p.open);
                    },
                );
            }
        });
        group(ui, "Get More FPS", |ui| {
            for (i, t) in e.tips.iter().enumerate() {
                row_with(
                    ui,
                    i == 0,
                    |ui| {
                        ui.horizontal(|ui| {
                            number_badge(ui, i + 1);
                            ui.add_space(4.0);
                            ui.vertical(|ui| {
                                ui.label(bold_text(t.title));
                                note(ui, t.how);
                            });
                        });
                    },
                    |ui| {
                        let c = if t.gain == "Big" { ui.visuals().hyperlink_color } else { weak(ui) };
                        ui.label(RichText::new(format!("{} gain", t.gain)).color(c));
                    },
                );
            }
        });
    }

    // -------------------------------------------------------------- community

    fn community_tab(&mut self, ui: &mut Ui) {
        const HAULMP: [(&str, &str, &str); 3] = [
            ("Download HaulMP", "Official installer, HaulMP-Setup.exe", "https://haulmp.com/download"),
            ("HaulMP Website", "News, account and server rules", "https://haulmp.com"),
            ("Live Map", "See every truck on the road", "https://map.haulmp.com"),
        ];
        const TOOLS: [(&str, &str, &str); 9] = [
            ("Events", "Convoy listings and sign-ups", "https://events.haulmp.online"),
            ("Route Planner", "Plan a route on the map, share it as an image", "https://route.haulmp.online"),
            ("Convoy Calculator", "Arrival times, breaks and fuel", "https://calc.haulmp.online"),
            ("Stats", "Who is driving now, career stats", "https://stats.haulmp.online"),
            ("Guide", "Installation, etiquette, FAQ, troubleshooting", "https://guide.haulmp.online"),
            ("Tracker", "Discord bot: /card, /status, /player", "https://tracker.haulmp.online"),
            ("Driver Cards", "Driver card for Discord and forums", "https://cards.haulmp.online"),
            ("Stream Widget", "OBS overlay for streams", "https://widget.haulmp.online"),
            ("Assets", "Logos, banners and role graphics", "https://assets.haulmp.online"),
        ];
        ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            let pad = ((ui.available_width() - 760.0) / 2.0).max(0.0);
            ui.horizontal(|ui| {
                ui.add_space(pad);
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width().min(760.0));
                    for (title, links) in [("HaulMP", &HAULMP[..]), ("Community Tools from haulmp.online", &TOOLS[..])] {
                        group(ui, title, |ui| {
                            for (i, (name, sub, url)) in links.iter().enumerate() {
                                link_row(ui, i == 0, i + 1 == links.len(), name, sub, url);
                            }
                        });
                    }
                    group(ui, "About", |ui| {
                        row(ui, true, "HaulMP Control", "Unofficial Linux launcher for HaulMP", |ui| {
                            ui.label(RichText::new(VERSION).color(weak(ui)));
                        });
                        row(ui, false, "Made by Tay März", "", |ui| link_text(ui, "taymaerz.de", AUTHOR_URL));
                        row(ui, false, "Not affiliated with HaulMP, haulmp.online or SCS Software", "Fallback font: Inter (SIL OFL)", |_| {});
                    });
                });
            });
        });
    }
}

fn chart(ui: &mut Ui, pts: &[(f64, f64)]) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 170.0), Sense::hover());
    let p = ui.painter_at(rect);
    let (line_c, grid_c, label_c) = (accent(ui), hairline(ui), weak(ui));
    let small = FontId::proportional(11.0);
    if pts.len() < 2 {
        p.text(rect.center(), Align2::CENTER_CENTER, "No history yet", small, label_c);
        return;
    }
    let plot = Rect::from_min_max(rect.min + vec2(40.0, 6.0), rect.max - vec2(6.0, 20.0));
    let (t0, t1) = (pts[0].0, pts[pts.len() - 1].0);
    // three gridlines on round numbers: step = 1, 2, 2.5 or 5 × 10^n
    let raw = pts.iter().map(|p| p.1).fold(1.0, f64::max) * 1.05 / 3.0;
    let mag = 10f64.powf(raw.log10().floor());
    let ymax = [1.0, 2.0, 2.5, 5.0, 10.0].iter().map(|m| m * mag).find(|s| *s >= raw).unwrap_or(raw) * 3.0;
    let at = |(t, y): (f64, f64)| {
        pos2(plot.left() + ((t - t0) / (t1 - t0).max(1.0)) as f32 * plot.width(), plot.bottom() - (y / ymax) as f32 * plot.height())
    };
    for i in 0..=3 {
        let py = plot.bottom() - plot.height() * i as f32 / 3.0;
        p.line_segment([pos2(plot.left(), py), pos2(plot.right(), py)], Stroke::new(1.0, grid_c));
        p.text(pos2(plot.left() - 6.0, py), Align2::RIGHT_CENTER, format!("{:.0}", ymax * i as f64 / 3.0), small.clone(), label_c);
    }
    for i in 0..=4 {
        let frac = i as f64 / 4.0;
        let align = [Align2::LEFT_TOP, Align2::CENTER_TOP, Align2::CENTER_TOP, Align2::CENTER_TOP, Align2::RIGHT_TOP][i];
        let t = t0 + (t1 - t0) * frac;
        p.text(pos2(plot.left() + plot.width() * frac as f32, plot.bottom() + 5.0), align, net::local_time((t / 1000.0) as i64, false), small.clone(), label_c);
    }
    let line: Vec<Pos2> = pts.iter().map(|&q| at(q)).collect();
    let mut mesh = egui::Mesh::default();
    for (i, q) in line.iter().enumerate() {
        mesh.colored_vertex(*q, line_c.gamma_multiply(0.2));
        mesh.colored_vertex(pos2(q.x, plot.bottom()), line_c.gamma_multiply(0.02));
        if i > 0 {
            let b = (i as u32) * 2;
            mesh.add_triangle(b - 2, b - 1, b);
            mesh.add_triangle(b - 1, b + 1, b);
        }
    }
    p.add(Shape::mesh(mesh));
    p.add(Shape::line(line.clone(), Stroke::new(2.0, line_c)));
    if let Some(h) = resp.hover_pos() {
        if let Some((i, q)) = line.iter().enumerate().min_by(|a, b| (a.1.x - h.x).abs().total_cmp(&(b.1.x - h.x).abs())) {
            p.line_segment([pos2(q.x, plot.top()), pos2(q.x, plot.bottom())], Stroke::new(1.0, label_c));
            p.circle_filled(*q, 4.0, line_c);
            let label = format!("{}: {:.0} drivers", net::local_time((pts[i].0 / 1000.0) as i64, false), pts[i].1);
            let galley = p.layout_no_wrap(label, FontId::proportional(12.5), Color32::WHITE);
            let pos = pos2((q.x + 12.0).min(plot.right() - galley.size().x - 14.0), plot.top() + 4.0);
            let bg = Rect::from_min_size(pos - vec2(8.0, 5.0), galley.size() + vec2(16.0, 10.0));
            p.rect_filled(bg, CornerRadius::same(255), Color32::from_rgb(52, 52, 56));
            p.galley(pos, galley, Color32::WHITE);
        }
    }
}

fn save_png(path: &std::path::Path, img: &egui::ColorImage) -> Result<(), String> {
    let file = std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| e.to_string())?);
    let mut enc = png::Encoder::new(file, img.size()[0] as u32, img.size()[1] as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let data: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
    enc.write_header().and_then(|mut w| w.write_image_data(&data)).map_err(|e| e.to_string())
}

fn is_alert(line: &str) -> bool {
    let l = line.to_lowercase();
    ["error", "exception", "timed out", "failed", "fatal", "crash"].iter().any(|w| l.contains(w))
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kdeglobals_parse() {
        let g = "[Colors:Selection]\nBackgroundNormalX=1,1,1\nBackgroundNormal=61,174,233\n[Colors:Window]\nBackgroundNormal=32,35,38\n[General]\nfont=Noto Sans,10,-1,5,400";
        assert_eq!(desktop_accent(Some(g)), Color32::from_rgb(61, 174, 233));
        assert_eq!(desktop_dark(Some(g)), Some(true));
        assert_eq!(ini_value(g, "[General]", "font"), Some("Noto Sans,10,-1,5,400"));
        assert_eq!(rgb("1,2"), None);
    }
}

fn main() -> eframe::Result {
    if std::env::args().any(|a| a == "--version") {
        println!("HaulMP Control {VERSION}");
        return Ok(());
    }
    let _ = std::fs::create_dir_all(data_dir());
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("HaulMP Control")
            .with_app_id("haulmp-control")
            .with_inner_size([1320.0, 860.0])
            .with_min_inner_size([1040.0, 680.0]),
        ..Default::default()
    };
    eframe::run_native("HaulMP Control", opts, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

