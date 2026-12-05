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

pub fn check_cpu() -> Item {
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
    item(
        format!("CPU · {model}"),
        format!("{threads} threads · single-core {single:.0} · all cores {all:.0}"),
        kind,
        format!("Scores are relative: a Ryzen 7 3700X scores about {CPU_REFERENCE:.0} single-core. ETS2 leans on one core; HaulMP's launcher and WebView2 want 4+ threads."),
    )
}

// ------------------------------------------------------------------ memory / GPU

pub fn check_ram() -> Item {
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
    item("Memory", format!("{total:.0} GB · {avail:.0} GB free now"), kind,
         "Under 8 GB, ETS2 with busy multiplayer traffic stutters. 12 GB or more is comfortable.")
}

pub fn check_gpus() -> Vec<Item> {
    let mut items = Vec::new();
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
        let kind = if gb < 1.9 { Kind::Bad } else if gb < 3.9 { Kind::Warn } else { Kind::Good };
        items.push(item(format!("Video memory · {name}"), format!("{gb:.0} GB"), kind,
                        "ETS2 needs 2 GB. 4 GB or more for high textures in busy multiplayer areas."));
    }
    items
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

/// Runs every check, handing each result over as soon as it is ready.
pub fn run_all(inst: Option<&Install>, mut emit: impl FnMut(Item)) {
    if let Some(i) = inst {
        check_install(i).into_iter().for_each(&mut emit);
    }
    emit(check_cpu());
    emit(check_ram());
    check_gpus().into_iter().for_each(&mut emit);
    if let Some(i) = inst {
        let groups = vec![("game files".to_string(), i.ets2_dir.clone()), ("Proton prefix + HaulMP data".to_string(), i.pfx())];
        check_drives(&groups).into_iter().for_each(&mut emit);
    }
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
        assert!(check_ram().title == "Memory");
        let _ = check_gpus();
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
