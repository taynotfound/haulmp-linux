//! System check: CPU, memory, GPU/Vulkan, video memory and real drive speed.

use crate::core::{self, DiskKind, Install};
use std::fs::{self, File};
use std::hint::black_box;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// HaulMP checks several GB of skin/event packs and gives up after a minute without progress.
pub const GOOD_READ_MBS: f64 = 200.0;
pub const GOOD_IOPS: f64 = 2000.0;
/// Single-core score of the developer's Ryzen 7 3700X, shown as a reference point.
pub const CPU_REFERENCE: f64 = 1000.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Good,
    Warn,
    Bad,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub title: String,
    pub value: String,
    pub kind: Kind,
    pub detail: String,
}

fn item(title: impl Into<String>, value: impl Into<String>, kind: Kind, detail: impl Into<String>) -> Item {
    Item { title: title.into(), value: value.into(), kind, detail: detail.into() }
}

fn out(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd).args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default()
}

// ------------------------------------------------------------------ drive speed

#[derive(Clone, Copy, Debug)]
pub struct Speed {
    pub read_mbs: f64,
    pub write_mbs: f64,
    pub iops: f64,
}

impl Speed {
    pub fn good(&self) -> bool {
        self.read_mbs >= GOOD_READ_MBS && self.iops >= GOOD_IOPS
    }
}

fn drop_cache(f: &File) {
    unsafe {
        libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
    }
}

/// Writes, then reads back a temporary file in `dir` with the page cache dropped, then does
/// random 4K reads. Incompressible data, so btrfs/zstd compression cannot inflate the numbers.
pub fn disk_speed(dir: &Path, size: usize, random_for: Duration) -> std::io::Result<Speed> {
    let path = dir.join(format!(".haulmp-speedtest-{}", std::process::id()));
    let res = (|| {
        let mut f = File::options().read(true).write(true).create_new(true).open(&path)?;
        let mut block = vec![0u8; 4 << 20];
        let mut x: u64 = 0x9E3779B97F4A7C15;
        for chunk in block.chunks_mut(8) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            chunk.copy_from_slice(&x.to_le_bytes());
        }
        let t = Instant::now();
        for _ in 0..size / block.len() {
            f.write_all(&block)?;
        }
        f.sync_all()?;
        let write = size as f64 / t.elapsed().as_secs_f64();

        drop_cache(&f);
        f.seek(SeekFrom::Start(0))?;
        let t = Instant::now();
        while f.read(&mut block)? > 0 {}
        let read = size as f64 / t.elapsed().as_secs_f64();

        drop_cache(&f);
        unsafe {
            libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_RANDOM);
        }
        let pages = (size / 4096) as u64;
        let mut buf = [0u8; 4096];
        let (mut ops, t) = (0u32, Instant::now());
        while ops < 20_000 && t.elapsed() < random_for {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            f.read_at(&mut buf, (x % pages) * 4096)?;
            ops += 1;
        }
        let iops = ops as f64 / t.elapsed().as_secs_f64();
        Ok(Speed { read_mbs: read / 1e6, write_mbs: write / 1e6, iops })
    })();
    let _ = fs::remove_file(&path);
    res
}

// ------------------------------------------------------------------ CPU

/// Integer + float mix on one core, in millions of rounds per second divided to land near 1000
/// on a Ryzen 7 3700X. Relative only.
fn cpu_rounds(d: Duration) -> f64 {
    let (mut n, t) = (0u64, Instant::now());
    let (mut x, mut y) = (0x2545F4914F6CDD1Du64, 1.000_001f64);
    while t.elapsed() < d {
        for _ in 0..10_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            y = y * 1.000_000_1 + (x & 0xff) as f64 * 1e-9;
        }
        n += 10_000;
    }
    black_box((x, y));
    n as f64 / t.elapsed().as_secs_f64() / 1e6
}

/// Calibrated with `cargo test --release cpu_raw -- --ignored --nocapture`: a Ryzen 7 3700X does ~683 raw.
pub const CPU_SCALE: f64 = 1000.0 / 683.0;

/// The check's item plus single-core score and thread count, for the FPS estimate.
pub fn check_cpu() -> (Item, f64, usize) {
    let model = fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|c| c.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split(':').nth(1)).map(|s| s.trim().to_string()))
        .unwrap_or_else(|| "Unknown CPU".into());
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let single = cpu_rounds(Duration::from_millis(1500)) * CPU_SCALE;
    let all: f64 = (0..threads)
        .map(|_| std::thread::spawn(|| cpu_rounds(Duration::from_millis(1500)) * CPU_SCALE))
        .collect::<Vec<_>>()
        .into_iter()
        .filter_map(|h| h.join().ok())
        .sum();
    let kind = if threads < 4 || single < 350.0 { Kind::Bad } else if threads < 6 || single < 600.0 { Kind::Warn } else { Kind::Good };
    let it = item(
        format!("CPU · {model}"),
        format!("{threads} threads · single-core {single:.0} · all cores {all:.0}"),
        kind,
        format!("Scores are relative: a Ryzen 7 3700X scores about {CPU_REFERENCE:.0} single-core. ETS2 leans on one core; HaulMP's launcher and WebView2 want 4+ threads."),
    );
    (it, single, threads)
}

/// CPU governor and GameMode: the two Linux settings that change ETS2's FPS most.
pub fn check_tuning() -> Item {
    let read = |p: &str| fs::read_to_string(p).map(|s| s.trim().to_string()).ok();
    let gov = read("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor");
    let epp = read("/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference");
    let gamemode = crate::core::which("gamemoderun");
    // powersave is normal with amd-pstate/intel_pstate; only the "power" energy preference really slows games
    let slow = epp.as_deref() == Some("power") || (gov.as_deref() == Some("powersave") && epp.is_none());
    let mut value = vec![format!("CPU governor {}", gov.as_deref().unwrap_or("unknown"))];
    if let Some(e) = &epp {
        value.push(format!("energy preference {e}"));
    }
    value.push(if gamemode { "GameMode installed".into() } else { "GameMode not installed".into() });
    let detail = match (slow, gamemode) {
        (true, _) => "Your CPU runs in power-saving mode. Switch your power profile to Performance while playing, or install GameMode.",
        (false, false) => "Install GameMode (package \"gamemode\"), then in Steam set ETS2 › Properties › Launch options to: gamemoderun %command%",
        _ => "In Steam, set ETS2 › Properties › Launch options to: gamemoderun %command%",
    };
    item("Linux tuning", value.join(" · "), if slow || !gamemode { Kind::Warn } else { Kind::Good }, detail)
}

// ------------------------------------------------------------------ FPS estimate

/// What the checks measured, for [`estimate`].
#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub cpu_single: f64,
    pub threads: usize,
    pub ram_gb: f64,
    pub gpu: Option<(String, f64)>,
    pub slow_governor: bool,
}

#[derive(Clone, Debug)]
pub struct Preset {
    pub name: &'static str,
    pub open: (u32, u32),
    pub busy: (u32, u32),
}

#[derive(Clone, Debug)]
pub struct Tip {
    pub title: &'static str,
    pub how: &'static str,
    pub gain: &'static str,
}

#[derive(Clone, Debug)]
pub struct Estimate {
    pub presets: Vec<Preset>,
    pub recommended: &'static str,
    pub summary: String,
    pub tips: Vec<Tip>,
    pub gpu_known: bool,
}

/// Rough speed of a GPU relative to an RTX 2070 (= 1.0), from its name. Most specific names come first.
/// shortcut: hand-made tiers, upgrade to a real GPU benchmark if estimates turn out wrong.
pub fn gpu_tier(name: &str) -> Option<f64> {
    const TIERS: &[(&str, f64)] = &[
        ("rtx 5090", 3.6), ("rtx 5080", 2.7), ("rtx 5070 ti", 2.2), ("rtx 5070", 1.85), ("rtx 5060 ti", 1.45), ("rtx 5060", 1.3),
        ("rtx 4090", 3.2), ("rtx 4080", 2.5), ("rtx 4070 ti", 2.0), ("rtx 4070", 1.7), ("rtx 4060 ti", 1.35), ("rtx 4060", 1.15),
        ("rtx 3090", 2.2), ("rtx 3080", 2.0), ("rtx 3070", 1.55), ("rtx 3060 ti", 1.35), ("rtx 3060", 1.05), ("rtx 3050", 0.75),
        ("rtx 2080 ti", 1.45), ("rtx 2080", 1.2), ("rtx 2070 super", 1.1), ("rtx 2070", 1.0), ("rtx 2060", 0.85),
        ("gtx 1660", 0.7), ("gtx 1650", 0.5), ("gtx 1080 ti", 1.1), ("gtx 1080", 0.9), ("gtx 1070", 0.75), ("gtx 1060", 0.55), ("gtx 1050", 0.3),
        ("rx 9070 xt", 2.4), ("rx 9070", 2.2), ("rx 9060", 1.4),
        ("rx 7900", 2.6), ("rx 7800", 1.9), ("rx 7700", 1.6), ("rx 7600", 1.1),
        ("rx 6950", 2.0), ("rx 6900", 2.0), ("rx 6800", 1.8), ("rx 6750", 1.45), ("rx 6700", 1.4), ("rx 6650", 1.1), ("rx 6600", 1.05), ("rx 6500", 0.5), ("rx 6400", 0.4),
        ("rx 5700", 1.0), ("rx 5600", 0.85), ("rx 5500", 0.55), ("rx 590", 0.6), ("rx 580", 0.55), ("rx 570", 0.45), ("rx 480", 0.5), ("rx 470", 0.42),
        ("vega 64", 0.8), ("vega 56", 0.7),
        ("arc b580", 1.2), ("arc b570", 1.05), ("arc a770", 1.15), ("arc a750", 1.0), ("arc a580", 0.85), ("arc a380", 0.4),
        ("890m", 0.45), ("880m", 0.4), ("780m", 0.38), ("760m", 0.3), ("680m", 0.32), ("660m", 0.25),
        ("vangogh", 0.25), ("custom gpu 0405", 0.25), ("custom gpu 0932", 0.25),
        ("radeon graphics", 0.2), ("radeon vega", 0.18), ("iris xe", 0.2), ("iris", 0.12), ("uhd graphics", 0.1), ("hd graphics", 0.07),
    ];
    let n = name.to_lowercase();
    TIERS.iter().find(|(k, _)| n.contains(k)).map(|t| t.1)
}

/// FPS ranges per preset. Calibrated on one data point: Ryzen 7 3700X + RTX 2070 on High gives
/// about 70 FPS on open roads and about 20 FPS in packed hotspots such as Prague–Frankfurt.
/// shortcut: a simple two-limit model (CPU frame time vs GPU frame time); refine with player reports.
pub fn estimate(p: &Profile) -> Estimate {
    let cpu = (p.cpu_single / CPU_REFERENCE).max(0.05) * if p.slow_governor { 0.8 } else { 1.0 } * if p.threads < 4 { 0.8 } else { 1.0 } * if p.ram_gb > 0.0 && p.ram_gb < 11.5 { 0.85 } else { 1.0 };
    let gpu = p.gpu.as_ref().map(|g| g.1).unwrap_or(0.6);
    // (name, CPU multiplier, GPU multiplier) relative to High
    let levels = [("Ultra", 0.85, 0.65), ("High", 1.0, 1.0), ("Medium", 1.3, 1.5), ("Low", 1.6, 2.2)];
    let range = |v: f64| (((v * 0.8).round() as u32).max(1), ((v * 1.2).round() as u32).max(2));
    let presets: Vec<Preset> = levels
        .iter()
        .map(|(name, c, g)| {
            let open = (110.0 * cpu * c).min(70.0 * gpu * g);
            let busy = (21.0 * cpu * c).min(55.0 * gpu * g);
            Preset { name, open: range(open), busy: range(busy) }
        })
        .collect();
    let mid = |r: (u32, u32)| (r.0 + r.1) / 2;
    let recommended = presets
        .iter()
        .find(|s| mid(s.open) >= 55 && mid(s.busy) >= 25)
        .or_else(|| presets.iter().find(|s| mid(s.open) >= 40))
        .map(|s| s.name)
        .unwrap_or("Low");
    let cpu_bound = 21.0 * cpu <= 55.0 * gpu;

    let mut tips = Vec::new();
    if p.slow_governor {
        tips.push(Tip { title: "Switch to the Performance power profile", how: "Your desktop's battery/power menu, or install GameMode", gain: "Big" });
    }
    if cpu_bound {
        tips.push(Tip { title: "Lower the mirrors", how: "ETS2 › Options › Graphics: Mirror quality Low, Mirror distance low. Every mirror draws the scene again.", gain: "Big" });
        tips.push(Tip { title: "Turn pedestrians off and shorten the view", how: "ETS2 › Options › Graphics: Pedestrians off, lower the view distance", gain: "Medium" });
        tips.push(Tip { title: "Lower shadow quality", how: "ETS2 › Options › Graphics › Shadow quality: Medium", gain: "Medium" });
    } else {
        tips.push(Tip { title: "Check the scaling", how: "ETS2 › Options › Graphics › Scaling: 100%. Values above 100% render at a higher resolution.", gain: "Big" });
        tips.push(Tip { title: "Lower shadows and anti-aliasing", how: "ETS2 › Options › Graphics: Shadow quality Medium, MSAA off or FXAA", gain: "Medium" });
        tips.push(Tip { title: "Lower the mirrors", how: "ETS2 › Options › Graphics: Mirror quality Low", gain: "Medium" });
    }
    tips.push(Tip { title: "Use GameMode", how: "Install gamemode, then Steam › ETS2 › Properties › Launch options: gamemoderun %command%", gain: "Small" });
    tips.push(Tip { title: "Avoid the busiest hotspots", how: "Prague–Frankfurt and big city centres have hundreds of trucks. Every PC slows down there.", gain: "Big" });

    let high = &presets[1];
    let summary = format!(
        "On High expect about {}–{} FPS on open roads and {}–{} FPS in packed multiplayer hotspots. In busy areas your {} is the limit.",
        high.open.0, high.open.1, high.busy.0, high.busy.1,
        if cpu_bound { "CPU" } else { "graphics card" }
    );
    Estimate { presets, recommended, summary, tips, gpu_known: p.gpu.is_some() }
}

// ------------------------------------------------------------------ memory / GPU

pub fn check_ram() -> (Item, f64) {
    let info = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let get = |k: &str| {
        info.lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
            / 1048576.0
    };
    let (total, avail) = (get("MemTotal:"), get("MemAvailable:"));
    let kind = if total < 7.5 { Kind::Bad } else if total < 11.5 { Kind::Warn } else { Kind::Good };
    let it = item("Memory", format!("{total:.0} GB · {avail:.0} GB free now"), kind,
                  "Under 8 GB, ETS2 with busy multiplayer traffic stutters. 12 GB or more is comfortable.");
    (it, total)
}

/// The check's items plus the fastest GPU it recognises (name, tier), for the FPS estimate.
pub fn check_gpus() -> (Vec<Item>, Option<(String, f64)>) {
    let mut items = Vec::new();
    let mut best: Option<(String, f64)> = None;
    let mut rank = |name: &str| {
        if let Some(t) = gpu_tier(name) {
            if best.as_ref().is_none_or(|b| t > b.1) {
                best = Some((name.to_string(), t));
            }
        }
    };
    let summary = out("vulkaninfo", &["--summary"]);
    if summary.is_empty() {
        let icds = ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d"]
            .iter()
            .filter_map(|d| fs::read_dir(d).ok())
            .flatten()
            .count();
        items.push(item("GPU", if icds > 0 { "Vulkan driver present (install vulkan-tools for details)" } else { "No Vulkan driver found" },
                        if icds > 0 { Kind::Warn } else { Kind::Bad },
                        "Proton turns ETS2's DirectX into Vulkan (DXVK), so a Vulkan driver is required."));
    } else {
        let mut real = 0;
        for dev in summary.split("\nGPU").skip(1) {
            let field = |k: &str| {
                dev.lines()
                    .find(|l| l.trim_start().starts_with(k) && l.contains('='))
                    .and_then(|l| l.split_once('='))
                    .map(|(_, v)| v.trim().to_string())
                    .unwrap_or_default()
            };
            if field("deviceType").ends_with("CPU") {
                continue; // llvmpipe software rendering
            }
            real += 1;
            rank(&field("deviceName"));
            items.push(item(
                format!("GPU · {}", field("deviceName")),
                format!("Vulkan {} · {} {}", field("apiVersion"), field("driverName"), field("driverInfo")).trim().to_string(),
                Kind::Good,
                "Proton turns ETS2's DirectX into Vulkan (DXVK). This GPU has a working Vulkan driver.",
            ));
        }
        if real == 0 {
            items.push(item("GPU", "Only software rendering (llvmpipe)", Kind::Bad,
                            "Install your GPU's Vulkan driver: Mesa (AMD/Intel) or the NVIDIA driver."));
        }
    }

    let mut vram: Vec<(String, f64)> = out("nvidia-smi", &["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"])
        .lines()
        .filter_map(|l| l.rsplit_once(',').and_then(|(n, m)| Some((n.trim().to_string(), m.trim().parse::<f64>().ok()? / 1024.0))))
        .collect();
    for e in fs::read_dir("/sys/class/drm").into_iter().flatten().flatten() {
        let f = e.path().join("device/mem_info_vram_total");
        if let Some(b) = fs::read_to_string(&f).ok().and_then(|s| s.trim().parse::<f64>().ok()) {
            if b > 0.0 {
                vram.push((format!("AMD {}", e.file_name().to_string_lossy()), b / 1073741824.0));
            }
        }
    }
    for (name, gb) in vram {
        rank(&name);
        let kind = if gb < 1.9 { Kind::Bad } else if gb < 3.9 { Kind::Warn } else { Kind::Good };
        items.push(item(format!("Video memory · {name}"), format!("{gb:.0} GB"), kind,
                        "ETS2 needs 2 GB. 4 GB or more for high textures in busy multiplayer areas."));
    }
    (items, best)
}

// ------------------------------------------------------------------ install / drives

pub fn check_install(inst: &Install) -> Vec<Item> {
    let mut v = vec![item("Euro Truck Simulator 2", inst.ets2_dir.display().to_string(), Kind::Good, "Found through Steam's library folders.")];
    match inst.proton() {
        Some(p) => v.push(item("Proton", p.file_name().unwrap_or_default().to_string_lossy(), Kind::Good, p.display().to_string())),
        None => v.push(item("Proton", "Not installed", Kind::Bad, "In Steam: Library › Tools › install \"Proton Experimental\".")),
    }
    let docs = inst.documents();
    v.push(if docs.is_dir() {
        item("ETS2 profile folder", "Found", Kind::Good, docs.display().to_string())
    } else {
        item("ETS2 profile folder", "Missing: start ETS2 once from Steam", Kind::Warn,
             "Start ETS2 once from Steam in single player, create a profile, then close it.")
    });
    v
}

pub fn check_drives(groups: &[(String, PathBuf)]) -> Vec<Item> {
    let mut seen: Vec<(String, usize)> = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    for (label, path) in groups {
        if !path.is_dir() {
            continue;
        }
        let src = core::mount_source(path);
        if let Some((_, idx)) = seen.iter().find(|(s, _)| *s == src && !s.is_empty()) {
            items[*idx].title.push_str(&format!(", {label}"));
            continue;
        }
        let kind = core::disk_kind(path);
        let free = core::free_bytes(path).unwrap_or(0) as f64 / 1e9;
        let it = match disk_speed(path, 256 << 20, Duration::from_secs(5)) {
            Ok(s) => {
                let k = if kind == DiskKind::Hdd || !s.good() { Kind::Bad } else if free < 10.0 { Kind::Warn } else { Kind::Good };
                item(
                    format!("Drive · {label}"),
                    format!("{} · read {:.0} MB/s · write {:.0} MB/s · {:.0} random reads/s · {free:.0} GB free",
                            kind.label(), s.read_mbs, s.write_mbs, s.iops),
                    k,
                    format!("HaulMP needs about {GOOD_READ_MBS:.0} MB/s and {GOOD_IOPS:.0} random reads/s to check its packs before its 1-minute timeout. Hard drives manage about 100 random reads/s."),
                )
            }
            Err(e) => item(format!("Drive · {label}"), format!("{} · speed test failed", kind.label()), Kind::Warn, e.to_string()),
        };
        seen.push((src, items.len()));
        items.push(it);
    }
    items
}

/// Runs every check, handing each result over as soon as it is ready, and returns the FPS estimate.
pub fn run_all(inst: Option<&Install>, mut emit: impl FnMut(Item)) -> Estimate {
    if let Some(i) = inst {
        check_install(i).into_iter().for_each(&mut emit);
    }
    let (cpu, cpu_single, threads) = check_cpu();
    emit(cpu);
    let (ram, ram_gb) = check_ram();
    emit(ram);
    let (gpus, gpu) = check_gpus();
    gpus.into_iter().for_each(&mut emit);
    let tuning = check_tuning();
    let slow_governor = tuning.detail.contains("power-saving");
    emit(tuning);
    if let Some(i) = inst {
        let groups = vec![("game files".to_string(), i.ets2_dir.clone()), ("Proton prefix + HaulMP data".to_string(), i.pfx())];
        check_drives(&groups).into_iter().for_each(&mut emit);
    }
    estimate(&Profile { cpu_single, threads, ram_gb, gpu, slow_governor })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_test_cleans_up() {
        let dir = std::env::temp_dir();
        let s = disk_speed(&dir, 8 << 20, Duration::from_millis(200)).unwrap();
        assert!(s.read_mbs > 0.0 && s.write_mbs > 0.0 && s.iops > 0.0);
        assert!(!dir.join(format!(".haulmp-speedtest-{}", std::process::id())).exists());
        assert!(Speed { read_mbs: 3000.0, write_mbs: 1.0, iops: 50000.0 }.good());
        assert!(!Speed { read_mbs: 85.0, write_mbs: 86.0, iops: 131.0 }.good());
    }

    #[test]
    fn checks_return_items() {
        assert!(check_ram().0.title == "Memory");
        let _ = check_gpus();
        let _ = check_tuning();
    }

    #[test]
    fn estimate_matches_calibration() {
        assert_eq!(gpu_tier("NVIDIA GeForce RTX 2070"), Some(1.0));
        assert_eq!(gpu_tier("NVIDIA GeForce RTX 4070 Ti SUPER"), Some(2.0));
        assert_eq!(gpu_tier("AMD Custom GPU 0405 (RADV VANGOGH)"), Some(0.25));
        assert_eq!(gpu_tier("Some Future GPU"), None);
        // the reporting player's PC: ~70 FPS open road, ~20 FPS in hotspots on High, CPU-bound
        let e = estimate(&Profile { cpu_single: 1000.0, threads: 16, ram_gb: 32.0, gpu: Some(("RTX 2070".into(), 1.0)), slow_governor: false });
        let high = &e.presets[1];
        assert!(high.open.0 <= 70 && 70 <= high.open.1, "{high:?}");
        assert!(high.busy.0 <= 20 && 20 <= high.busy.1, "{high:?}");
        assert!(e.summary.contains("CPU is the limit"));
        // a Steam Deck-class GPU is the limit everywhere and gets Low
        let deck = estimate(&Profile { cpu_single: 700.0, threads: 8, ram_gb: 16.0, gpu: Some(("vangogh".into(), 0.25)), slow_governor: false });
        assert_eq!(deck.recommended, "Low");
    }
}

#[cfg(test)]
mod calibrate {
    #[test]
    #[ignore]
    fn cpu_raw() {
        for _ in 0..3 {
            println!("raw {:.1}", super::cpu_rounds(std::time::Duration::from_millis(1500)));
        }
    }
}
