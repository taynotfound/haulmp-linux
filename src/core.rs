//! Steam / ETS2 / Proton discovery, ETS2 prefix preparation, launching and process watching.
//! Native mode: HaulMP runs inside ETS2's own Proton prefix (steamapps/compatdata/227300).

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const ETS2_APP_ID: &str = "227300";
const WEBVIEW2_URL: &str = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";
/// ETS2 memory-pool flags HaulMP passes to the game (settings.json "launchArgs").
const LAUNCH_ARGS: [(&str, &str); 3] = [
    ("-mm_pool_size", "16384"),
    ("-mm_max_resource_size", "100"),
    ("-mm_max_tmp_buffers_size", "1000"),
];

pub type Sink = Arc<dyn Fn(String) + Send + Sync>;

// ------------------------------------------------------------------ Valve text KeyValues

#[derive(Debug, Clone)]
pub enum Vdf {
    Str(String),
    Map(Vec<(String, Vdf)>),
}

impl Vdf {
    pub fn get(&self, key: &str) -> Option<&Vdf> {
        match self {
            Vdf::Map(items) => items.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v),
            Vdf::Str(_) => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Vdf::Str(s) => Some(s),
            Vdf::Map(_) => None,
        }
    }
    pub fn path(&self, keys: &[&str]) -> Option<&Vdf> {
        keys.iter().try_fold(self, |node, k| node.get(k))
    }
    pub fn entries(&self) -> &[(String, Vdf)] {
        match self {
            Vdf::Map(items) => items,
            Vdf::Str(_) => &[],
        }
    }
}

pub fn parse_vdf(text: &str) -> Vdf {
    let mut tokens = Vec::new();
    let b: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '{' || c == '}' {
            tokens.push(c.to_string());
            i += 1;
        } else if c == '"' {
            i += 1;
            let mut s = String::new();
            while i < b.len() && b[i] != '"' {
                if b[i] == '\\' && i + 1 < b.len() {
                    i += 1;
                    s.push(match b[i] {
                        'n' => '\n',
                        't' => '\t',
                        o => o,
                    });
                } else {
                    s.push(b[i]);
                }
                i += 1;
            }
            i += 1;
            tokens.push(s);
        } else {
            let mut s = String::new();
            while i < b.len() && !b[i].is_whitespace() && !matches!(b[i], '"' | '{' | '}') {
                s.push(b[i]);
                i += 1;
            }
            tokens.push(s);
        }
    }
    fn map(t: &[String], pos: &mut usize) -> Vec<(String, Vdf)> {
        let mut out = Vec::new();
        while *pos < t.len() {
            if t[*pos] == "}" {
                *pos += 1;
                break;
            }
            let key = t[*pos].clone();
            *pos += 1;
            match t.get(*pos).map(String::as_str) {
                Some("{") => {
                    *pos += 1;
                    out.push((key, Vdf::Map(map(t, pos))));
                }
                Some(v) => {
                    out.push((key, Vdf::Str(v.to_string())));
                    *pos += 1;
                }
                None => break,
            }
        }
        out
    }
    let mut pos = 0;
    Vdf::Map(map(&tokens, &mut pos))
}

// ------------------------------------------------------------------ discovery

#[derive(Debug, Clone)]
pub struct Install {
    pub steam_root: PathBuf,
    pub libraries: Vec<PathBuf>,
    pub ets2_dir: PathBuf,
    pub ets2_lib: PathBuf,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn find_steam_root() -> Option<PathBuf> {
    let h = home();
    [
        h.join(".local/share/Steam"),
        h.join(".steam/steam"),
        h.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ]
    .into_iter()
    .find(|p| p.join("steamapps").is_dir())
    .map(|p| p.canonicalize().unwrap_or(p))
}

pub fn discover() -> Result<Install, String> {
    let steam_root = find_steam_root().ok_or("Steam was not found. Install Steam and sign in once.")?;
    let mut libraries = vec![steam_root.clone()];
    if let Ok(text) = fs::read_to_string(steam_root.join("steamapps/libraryfolders.vdf")) {
        let root = parse_vdf(&text);
        if let Some(lf) = root.get("libraryfolders") {
            for (_, entry) in lf.entries() {
                let p = entry.get("path").and_then(Vdf::str).map(PathBuf::from)
                    .or_else(|| entry.str().map(PathBuf::from));
                if let Some(p) = p {
                    let p = p.canonicalize().unwrap_or(p);
                    if p.is_dir() && !libraries.contains(&p) {
                        libraries.push(p);
                    }
                }
            }
        }
    }
    for lib in &libraries {
        let Ok(text) = fs::read_to_string(lib.join(format!("steamapps/appmanifest_{ETS2_APP_ID}.acf"))) else {
            continue;
        };
        let acf = parse_vdf(&text);
        let Some(dir) = acf.path(&["AppState", "installdir"]).and_then(Vdf::str) else { continue };
        let ets2_dir = lib.join("steamapps/common").join(dir);
        if ets2_dir.join("bin/win_x64/eurotrucks2.exe").is_file() {
            return Ok(Install { steam_root, libraries: libraries.clone(), ets2_dir, ets2_lib: lib.clone() });
        }
    }
    Err("Euro Truck Simulator 2 was not found in any Steam library. Install it in Steam first.".into())
}

impl Install {
    pub fn compat_dir(&self) -> PathBuf {
        self.ets2_lib.join("steamapps/compatdata").join(ETS2_APP_ID)
    }
    pub fn pfx(&self) -> PathBuf {
        self.compat_dir().join("pfx")
    }
    pub fn user_dir(&self) -> PathBuf {
        self.pfx().join("drive_c/users/steamuser")
    }
    pub fn documents(&self) -> PathBuf {
        self.user_dir().join("Documents/Euro Truck Simulator 2")
    }
    pub fn haulmp_local(&self) -> PathBuf {
        self.user_dir().join("AppData/Local/HaulMP")
    }
    pub fn haulmp_roaming(&self) -> PathBuf {
        self.user_dir().join("AppData/Roaming/HaulMP")
    }

    /// Proton install dir (contains the `proton` script). Prefers Proton Experimental, then the
    /// tool Steam maps to ETS2, then the newest Proton found.
    pub fn proton(&self) -> Option<PathBuf> {
        let mut bases = vec![self.steam_root.join("compatibilitytools.d"), PathBuf::from("/usr/share/steam/compatibilitytools.d")];
        bases.extend(self.libraries.iter().map(|l| l.join("steamapps/common")));
        let mut found: Vec<PathBuf> = bases
            .iter()
            .filter_map(|b| fs::read_dir(b).ok())
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join("proton").is_file() && wine_bin(p).is_some())
            .collect();
        found.sort();
        found.reverse();
        let name = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if let Some(p) = found.iter().find(|p| name(p) == "Proton - Experimental") {
            return Some(p.clone());
        }
        let mapped = fs::read_to_string(self.steam_root.join("config/config.vdf")).ok().and_then(|t| {
            parse_vdf(&t)
                .path(&["InstallConfigStore", "Software", "Valve", "Steam", "CompatToolMapping", ETS2_APP_ID, "name"])
                .and_then(Vdf::str)
                .map(str::to_string)
        });
        if let Some(m) = mapped.filter(|m| !m.is_empty()) {
            let hit = found.iter().find(|p| {
                name(p).eq_ignore_ascii_case(&m)
                    || fs::read_to_string(p.join("compatibilitytool.vdf")).is_ok_and(|t| t.contains(&format!("\"{m}\"")))
            });
            if let Some(p) = hit {
                return Some(p.clone());
            }
        }
        found.iter().find(|p| name(p).starts_with("Proton")).or(found.first()).cloned()
    }
}

pub fn wine_bin(proton_dir: &Path) -> Option<PathBuf> {
    ["files/bin/wine64", "files/bin/wine", "dist/bin/wine64", "dist/bin/wine"]
        .iter()
        .map(|r| proton_dir.join(r))
        .find(|p| p.is_file())
}

fn proton_env(cmd: &mut Command, inst: &Install) {
    cmd.env("STEAM_COMPAT_DATA_PATH", inst.compat_dir())
        .env("STEAM_COMPAT_CLIENT_INSTALL_PATH", &inst.steam_root)
        .env("WINEPREFIX", inst.pfx());
}

// ------------------------------------------------------------------ prefix preparation

pub fn prepare(inst: &Install, log: &Sink) -> Result<(), String> {
    let proton = inst.proton().ok_or("No Proton found. In Steam, install \"Proton Experimental\" (Library › Tools).")?;
    log(format!("Proton: {}", proton.display()));

    // 1. prefix
    if inst.pfx().join("user.reg").is_file() {
        log("✓ ETS2 Proton prefix exists".into());
    } else {
        log("→ Creating ETS2's Proton prefix (first time only, about a minute)…".into());
        fs::create_dir_all(inst.compat_dir()).map_err(|e| e.to_string())?;
        let mut cmd = Command::new(proton.join("proton"));
        cmd.args(["run", "cmd", "/c", "exit"]);
        proton_env(&mut cmd, inst);
        let st = cmd.stdout(Stdio::null()).stderr(Stdio::null()).status().map_err(|e| e.to_string())?;
        if !st.success() || !inst.pfx().join("user.reg").is_file() {
            return Err("Creating the Proton prefix failed. Start ETS2 once from Steam, then retry.".into());
        }
        log("✓ Prefix created".into());
    }

    // 2. drive E: -> steamapps/common
    let e_link = inst.pfx().join("dosdevices/e:");
    let want = inst.ets2_dir.parent().unwrap_or(&inst.ets2_dir).to_path_buf();
    let current = fs::read_link(&e_link).ok();
    let ok = current.as_ref().is_some_and(|c| {
        let c = e_link.parent().unwrap().join(c);
        c.canonicalize().ok() == want.canonicalize().ok() || c.canonicalize().ok() == inst.ets2_dir.canonicalize().ok()
    });
    if ok {
        log("✓ Drive E: points at your Steam games".into());
    } else if e_link.exists() && current.is_none() {
        log("warning: dosdevices/e: is a real folder, left untouched".into());
    } else {
        let _ = fs::remove_file(&e_link);
        fs::create_dir_all(e_link.parent().unwrap()).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(&want, &e_link).map_err(|e| format!("drive E: link: {e}"))?;
        log(format!("✓ Drive E: → {}", want.display()));
    }

    // 3. ETS2 config.cfg: console + developer + buffer size
    let cfg = inst.documents().join("config.cfg");
    match fs::read_to_string(&cfg) {
        Ok(text) => {
            let (new, changed) = set_cfg(&text, &[("g_developer", "1"), ("g_console", "1"), ("r_buffer_page_size", "50")]);
            if changed {
                fs::write(&cfg, new).map_err(|e| e.to_string())?;
                log("✓ ETS2 config.cfg: console and developer mode on".into());
            } else {
                log("✓ ETS2 config.cfg already set".into());
            }
        }
        Err(_) => log("warning: ETS2 has no profile yet. Start ETS2 once from Steam (single player), then press Repair.".into()),
    }

    // 4. WebView2 (HaulMP's sign-in window)
    if has_webview2(inst) {
        log("✓ Microsoft Edge WebView2 installed".into());
    } else {
        log("→ Downloading Microsoft Edge WebView2 (HaulMP's sign-in window needs it)…".into());
        let dest = crate::data_dir().join("MicrosoftEdgeWebview2Setup.exe");
        crate::net::download(WEBVIEW2_URL, &dest, 64 << 20)?;
        let wine = wine_bin(&proton).ok_or("Proton has no wine binary")?;
        log("→ Installing WebView2 into the ETS2 prefix (takes a few minutes, no window)…".into());
        let st = Command::new(wine)
            .arg(&dest)
            .args(["/silent", "/install"])
            .env("WINEPREFIX", inst.pfx())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        if has_webview2(inst) {
            log("✓ WebView2 installed".into());
        } else {
            return Err(format!("WebView2 install did not finish (exit {st}). Press Retry."));
        }
    }

    // 5. DirectStorage crashes ETS2 under Proton: disable its DLLs
    set_dll_overrides(inst, &proton, &[("dstorage", ""), ("DStorageCore", "")])?;
    log("✓ DirectStorage disabled (prevents crashes when fast-travelling)".into());
    Ok(())
}

pub fn set_cfg(text: &str, wanted: &[(&str, &str)]) -> (String, bool) {
    let mut seen = HashSet::new();
    let mut changed = false;
    let mut out: Vec<String> = text
        .lines()
        .map(|line| {
            let mut parts = line.split_whitespace();
            if parts.next() == Some("uset") {
                if let Some(key) = parts.next() {
                    if let Some((_, v)) = wanted.iter().find(|(k, _)| *k == key) {
                        seen.insert(key.to_string());
                        let new = format!("uset {key} \"{v}\"");
                        if line.trim() != new {
                            changed = true;
                            return new;
                        }
                    }
                }
            }
            line.to_string()
        })
        .collect();
    for (k, v) in wanted {
        if !seen.contains(*k) {
            out.push(format!("uset {k} \"{v}\""));
            changed = true;
        }
    }
    (out.join("\n") + "\n", changed)
}

fn has_webview2(inst: &Install) -> bool {
    let base = inst.pfx().join("drive_c/Program Files (x86)/Microsoft/EdgeWebView/Application");
    fs::read_dir(base).into_iter().flatten().flatten().any(|e| e.path().join("msedgewebview2.exe").is_file())
}

fn set_dll_overrides(inst: &Install, proton: &Path, values: &[(&str, &str)]) -> Result<(), String> {
    if scan().wineserver {
        // a running wineserver owns the registry: go through it
        let wine = wine_bin(proton).ok_or("Proton has no wine binary")?;
        for (k, v) in values {
            Command::new(&wine)
                .args(["reg", "add", r"HKEY_CURRENT_USER\Software\Wine\DllOverrides", "/v", k, "/d", v, "/f"])
                .env("WINEPREFIX", inst.pfx())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    let reg = inst.pfx().join("user.reg");
    let text = fs::read_to_string(&reg).map_err(|e| format!("{}: {e}", reg.display()))?;
    fs::write(&reg, set_reg_overrides(&text, values)).map_err(|e| e.to_string())
}

/// Sets "name"="value" lines in the [Software\\Wine\\DllOverrides] section of a Wine user.reg.
pub fn set_reg_overrides(text: &str, values: &[(&str, &str)]) -> String {
    let header = "[software\\\\wine\\\\dlloverrides]";
    let lines: Vec<&str> = text.lines().collect();
    let entry = |k: &str, v: &str| format!("\"{k}\"=\"{v}\"");
    let Some(start) = lines.iter().position(|l| l.trim().to_lowercase().starts_with(header)) else {
        let mut out = text.trim_end().to_string();
        out.push_str(&format!("\n\n[Software\\\\Wine\\\\DllOverrides] {}\n", unix_now()));
        for (k, v) in values {
            out.push_str(&entry(k, v));
            out.push('\n');
        }
        return out;
    };
    let end = lines[start + 1..].iter().position(|l| l.starts_with('[')).map_or(lines.len(), |p| start + 1 + p);
    let keys: Vec<String> = values.iter().map(|(k, _)| format!("\"{}\"=", k.to_lowercase())).collect();
    let mut out: Vec<String> = lines[..=start].iter().map(|s| s.to_string()).collect();
    out.extend(
        lines[start + 1..end]
            .iter()
            .filter(|l| !keys.iter().any(|k| l.to_lowercase().starts_with(k)))
            .filter(|l| !l.trim().is_empty())
            .map(|s| s.to_string()),
    );
    out.extend(values.iter().map(|(k, v)| entry(k, v)));
    out.push(String::new());
    out.extend(lines[end..].iter().map(|s| s.to_string()));
    out.join("\n") + "\n"
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Adds HaulMP's ETS2 memory flags to settings.json "launchArgs" if missing.
pub fn ensure_launch_args(inst: &Install, log: &Sink) {
    let path = inst.haulmp_roaming().join("settings.json");
    let Ok(raw) = fs::read_to_string(&path) else { return };
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        log("warning: HaulMP settings.json is not valid JSON, left untouched".into());
        return;
    };
    let Some(obj) = v.as_object_mut() else { return };
    let mut args = obj.get("launchArgs").and_then(|a| a.as_str()).unwrap_or("").trim().to_string();
    let mut changed = false;
    for (flag, val) in LAUNCH_ARGS {
        if !args.split_whitespace().any(|t| t == flag || t.starts_with(&format!("{flag}="))) {
            args = format!("{args} {flag} {val}").trim().to_string();
            changed = true;
        }
    }
    if changed {
        obj.insert("launchArgs".into(), args.clone().into());
        let out = if raw.trim().contains('\n') { serde_json::to_string_pretty(&v) } else { serde_json::to_string(&v) };
        if let Ok(out) = out {
            if fs::write(&path, out).is_ok() {
                log(format!("✓ HaulMP launch options: {args}"));
            }
        }
    }
}

// ------------------------------------------------------------------ launch / stop

pub fn launch_log() -> PathBuf {
    crate::data_dir().join("launch.log")
}

/// HaulMP starts ETS2 through steam://run. If that request has to cold-start Steam, Steam can mark
/// ETS2 as running without starting it, so Steam is started (and given time to sign in) first.
pub fn ensure_steam(log: &Sink) {
    if scan().steam {
        return;
    }
    log("→ Steam is closed: starting it first…".into());
    let mut cmd = if which("steam") { Command::new("steam") } else {
        let mut c = Command::new("flatpak");
        c.args(["run", "com.valvesoftware.Steam"]);
        c
    };
    let _ = cmd.arg("-silent").stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).spawn();
    let start = Instant::now();
    while !scan().steam && start.elapsed() < Duration::from_secs(120) {
        std::thread::sleep(Duration::from_secs(1));
    }
    // shortcut: fixed settle time after steamwebhelper appears; use Steam's IPC if launches still race sign-in
    std::thread::sleep(Duration::from_secs(15));
    log("✓ Steam is running".into());
}

pub fn launch(inst: &Install, exe: &Path, log: &Sink) -> Result<(), String> {
    let proton = inst.proton().ok_or("No Proton found. Install Proton Experimental in Steam.")?;
    if !exe.is_file() {
        return Err(format!("HaulMP launcher not found: {}", exe.display()));
    }
    ensure_steam(log);
    ensure_launch_args(inst, log);
    let out = fs::File::create(launch_log()).map_err(|e| e.to_string())?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(proton.join("proton"));
    cmd.arg("run").arg(exe).current_dir(inst.ets2_dir.join("bin/win_x64"));
    proton_env(&mut cmd, inst);
    let mut child = cmd.stdout(out).stderr(err).process_group(0).spawn().map_err(|e| e.to_string())?;
    log(format!("→ Started HaulMP with {}", proton.file_name().unwrap_or_default().to_string_lossy()));
    std::thread::spawn(move || {
        let _ = child.wait(); // reap; the game keeps running in its own process group
    });
    Ok(())
}

pub fn stop(inst: Option<&Install>, procs: &[Proc]) {
    for p in procs {
        unsafe {
            libc::kill(p.pid, libc::SIGTERM);
        }
    }
    if let Some(inst) = inst {
        if let Some(server) = inst.proton().map(|p| p.join("files/bin/wineserver")).filter(|p| p.is_file()) {
            let _ = Command::new(server).arg("-k").env("WINEPREFIX", inst.pfx()).status();
        }
    }
}

pub fn which(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

// ------------------------------------------------------------------ processes

#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: i32,
    pub name: String,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub game: Vec<Proc>,
    pub steam: bool,
    pub wineserver: bool,
}

pub fn scan() -> Scan {
    let mut s = Scan::default();
    let me = std::process::id() as i32;
    for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else { continue };
        if pid == me {
            continue;
        }
        let comm = fs::read_to_string(entry.path().join("comm")).unwrap_or_default().trim().to_string();
        let cl = comm.to_lowercase();
        if cl == "steamwebhelper" {
            s.steam = true;
        }
        if cl == "wineserver" {
            s.wineserver = true;
        }
        // Wine processes are named after their .exe; matching ".exe" keeps this app and its AppImage out.
        let is_game = cl.contains("eurotrucks2") || (cl.contains("haulmp") && cl.contains(".exe")) || {
            cl.ends_with(".exe") && {
                let cmd = fs::read(entry.path().join("cmdline")).unwrap_or_default().to_ascii_lowercase();
                let cmd = String::from_utf8_lossy(&cmd);
                cmd.contains("haulmp.exe") || cmd.contains("haulmp.launcher") || cmd.contains("eurotrucks2.exe")
            }
        };
        if is_game {
            s.game.push(Proc { pid, name: comm });
        }
    }
    s.game.sort_by_key(|p| p.pid);
    s
}

/// (resident memory bytes, bytes read so far) for a process.
pub fn proc_stats(pid: i32) -> Option<(u64, u64)> {
    let statm = fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    let io = fs::read_to_string(format!("/proc/{pid}/io")).ok()?;
    let rchar = io.lines().find_map(|l| l.strip_prefix("rchar:")).and_then(|v| v.trim().parse().ok())?;
    Some((pages * page, rchar))
}

/// .log/.txt files a process holds open right now.
pub fn open_logs(pid: i32) -> Vec<PathBuf> {
    fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| fs::read_link(e.path()).ok())
        .filter(|p| {
            let s = p.to_string_lossy().to_lowercase();
            p.is_absolute() && (s.ends_with(".log") || s.ends_with(".txt"))
        })
        .collect()
}

pub fn known_logs(inst: &Install) -> Vec<PathBuf> {
    let mut files = vec![launch_log(), inst.documents().join("game.log.txt")];
    for dir in [inst.haulmp_local(), inst.haulmp_roaming()] {
        let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        let subdirs = fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir());
        for d in std::iter::once(dir.clone()).chain(subdirs) {
            for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
                if (ext == "log" || (ext == "txt" && d == dir)) && p.is_file() {
                    found.push((e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p));
                }
            }
        }
        found.sort();
        files.extend(found.into_iter().rev().take(6).map(|(_, p)| p));
    }
    files
}

// ------------------------------------------------------------------ log following

const BACKLOG: u64 = 8192;

pub struct LogTail {
    pub path: PathBuf,
    pos: u64,
    buf: Vec<u8>,
}

impl LogTail {
    pub fn new(path: PathBuf) -> Self {
        let pos = fs::metadata(&path).map(|m| m.len().saturating_sub(BACKLOG)).unwrap_or(0);
        Self { path, pos, buf: Vec::new() }
    }

    pub fn read(&mut self) -> Vec<String> {
        let Ok(size) = fs::metadata(&self.path).map(|m| m.len()) else { return vec![] };
        if size < self.pos {
            self.pos = 0; // truncated or replaced
            self.buf.clear();
        }
        if size == self.pos {
            return vec![];
        }
        let Ok(mut f) = fs::File::open(&self.path) else { return vec![] };
        let mut data = Vec::new();
        if f.seek(SeekFrom::Start(self.pos)).is_err() || f.read_to_end(&mut data).is_err() {
            return vec![];
        }
        self.pos += data.len() as u64;
        self.buf.extend_from_slice(&data);
        let Some(last_nl) = self.buf.iter().rposition(|&b| b == b'\n') else { return vec![] };
        let complete: Vec<u8> = self.buf.drain(..=last_nl).collect();
        String::from_utf8_lossy(&complete).lines().map(|l| l.trim_end_matches('\r').to_string()).collect()
    }
}

// ------------------------------------------------------------------ drives

fn run(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd).args(args).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default()
}

pub fn mount_source(path: &Path) -> String {
    let p = path.to_string_lossy();
    // strip the btrfs "[/@home]" subvolume suffix
    run("findmnt", &["-no", "SOURCE", "--target", &p]).trim().split('[').next().unwrap_or("").to_string()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiskKind {
    Nvme,
    Ssd,
    Hdd,
    Unknown,
}

impl DiskKind {
    pub fn label(self) -> &'static str {
        match self {
            DiskKind::Nvme => "NVMe",
            DiskKind::Ssd => "SSD",
            DiskKind::Hdd => "HDD",
            DiskKind::Unknown => "Drive",
        }
    }
}

pub fn disk_kind(path: &Path) -> DiskKind {
    let src = mount_source(path);
    if src.is_empty() {
        return DiskKind::Unknown;
    }
    // -s walks up to the parent disk, so the transport (nvme/sata/usb) is known for partitions too
    let out = run("lsblk", &["-sndo", "ROTA,TRAN", &src]);
    let words: Vec<&str> = out.split_whitespace().collect();
    match words.first() {
        Some(&"1") => DiskKind::Hdd,
        Some(&"0") if words.contains(&"nvme") || src.contains("nvme") => DiskKind::Nvme,
        Some(&"0") => DiskKind::Ssd,
        _ => DiskKind::Unknown,
    }
}

pub fn free_bytes(path: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0).then(|| st.f_bavail as u64 * st.f_frsize as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vdf_parses_nested_and_escapes() {
        let v = parse_vdf("\"a\"\n{\n \"path\" \"/x \\\"y\\\"\"\n \"b\" { \"c\" \"1\" }\n}\n// c\n");
        assert_eq!(v.path(&["a", "path"]).and_then(Vdf::str), Some("/x \"y\""));
        assert_eq!(v.path(&["A", "B", "c"]).and_then(Vdf::str), Some("1"));
    }

    #[test]
    fn cfg_updates_and_appends() {
        let (out, changed) = set_cfg("uset g_console \"0\"\nuset other \"x\"\n", &[("g_console", "1"), ("g_developer", "1")]);
        assert!(changed);
        assert!(out.contains("uset g_console \"1\"") && out.contains("uset g_developer \"1\"") && out.contains("uset other \"x\""));
        let (_, again) = set_cfg(&out, &[("g_console", "1"), ("g_developer", "1")]);
        assert!(!again);
    }

    #[test]
    fn reg_overrides_replace_and_keep_others() {
        let reg = "WINE REGISTRY Version 2\n\n[Software\\\\Wine\\\\DllOverrides] 1\n\"dstorage\"=\"native\"\n\"d3d11\"=\"native\"\n\n[Other] 2\n\"x\"=\"y\"\n";
        let out = set_reg_overrides(reg, &[("dstorage", ""), ("DStorageCore", "")]);
        assert!(out.contains("\"dstorage\"=\"\"") && out.contains("\"DStorageCore\"=\"\""));
        assert!(out.contains("\"d3d11\"=\"native\"") && out.contains("[Other] 2\n\"x\"=\"y\""));
        assert!(!out.contains("\"dstorage\"=\"native\""));
        let fresh = set_reg_overrides("WINE REGISTRY Version 2\n", &[("dstorage", "")]);
        assert!(fresh.contains("[Software\\\\Wine\\\\DllOverrides]") && fresh.contains("\"dstorage\"=\"\""));
    }

    #[test]
    fn tail_follows_partial_and_truncation() {
        let dir = std::env::temp_dir().join(format!("hmc-tail-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.log");
        fs::write(&p, "old\n").unwrap();
        let mut t = LogTail::new(p.clone());
        assert_eq!(t.read(), vec!["old"]);
        fs::write(&p, "old\na\npart").unwrap();
        assert_eq!(t.read(), vec!["a"]);
        fs::write(&p, "old\na\npartial\n").unwrap();
        assert_eq!(t.read(), vec!["partial"]);
        fs::write(&p, "new\n").unwrap();
        assert_eq!(t.read(), vec!["new"]);
        fs::remove_dir_all(dir).unwrap();
    }
}
