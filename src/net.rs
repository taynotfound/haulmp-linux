//! HTTP: HaulMP installer download, community live stats and events.
//! stats.haulmp.online and events.haulmp.online are free community APIs (not run by HaulMP).

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

pub const INSTALLER_URL: &str = "https://accounts.haulmp.com/download";
const STATS_URL: &str = "https://stats.haulmp.online/api/stats?server=all&range=24h";
const EVENTS_URL: &str = "https://events.haulmp.online/api/events";
/// Code-signing subject on the official HaulMP-Setup.exe.
const INSTALLER_SIGNER: &[u8] = b"Kyle Luke Emmerson";

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(120)))
            .user_agent(concat!("HaulMP-Control/", env!("CARGO_PKG_VERSION")))
            .build()
            .into()
    })
}

fn get_bytes(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let mut resp = agent().get(url).call().map_err(|e| format!("{url}: {e}"))?;
    resp.body_mut().with_config().limit(limit).read_to_vec().map_err(|e| format!("{url}: {e}"))
}

fn get_json(url: &str) -> Result<Value, String> {
    serde_json::from_slice(&get_bytes(url, 16 << 20)?).map_err(|e| format!("{url}: {e}"))
}

/// Downloads to `dest` via a temporary file, so a broken download never replaces a good file.
pub fn download(url: &str, dest: &Path, limit: u64) -> Result<(), String> {
    let data = get_bytes(url, limit)?;
    write_atomic(dest, &data)
}

fn write_atomic(dest: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(d) = dest.parent() {
        fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = dest.with_extension("part");
    fs::write(&tmp, data).and_then(|_| fs::rename(&tmp, dest)).map_err(|e| format!("{}: {e}", dest.display()))
}

/// Checks a Windows .exe is a PE file whose Authenticode certificate names HaulMP's publisher.
/// shortcut: compares the signer name only, it does not verify the signature chain; add
/// a real Authenticode check if the download source ever stops being HTTPS from haulmp.com.
pub fn check_installer(data: &[u8]) -> Result<(), String> {
    let u32_at = |o: usize| data.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    if data.len() < 1 << 20 || !data.starts_with(b"MZ") {
        return Err("not a Windows program".into());
    }
    let pe = u32_at(0x3c).ok_or("truncated file")?;
    if data.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err("not a Windows program".into());
    }
    let magic = data.get(pe + 24..pe + 26).map(|b| u16::from_le_bytes([b[0], b[1]])).ok_or("truncated file")?;
    let dirs = pe + 24 + if magic == 0x10b { 96 } else { 112 };
    let (off, size) = (u32_at(dirs + 32).ok_or("truncated file")?, u32_at(dirs + 36).ok_or("truncated file")?);
    let cert = data.get(off..off.saturating_add(size)).filter(|c| !c.is_empty()).ok_or("the installer is not signed")?;
    if cert.windows(INSTALLER_SIGNER.len()).any(|w| w == INSTALLER_SIGNER) {
        Ok(())
    } else {
        Err("the installer is signed by someone other than HaulMP's publisher".into())
    }
}

pub fn download_installer(dest: &Path) -> Result<(), String> {
    let data = get_bytes(INSTALLER_URL, 64 << 20)?;
    check_installer(&data).map_err(|e| format!("Downloaded HaulMP-Setup.exe rejected: {e}"))?;
    write_atomic(dest, &data)
}

pub fn installer_ok(path: &Path) -> bool {
    fs::read(path).is_ok_and(|d| check_installer(&d).is_ok())
}

// ------------------------------------------------------------------ live data

#[derive(Clone, Debug, Default)]
pub struct Server {
    pub name: String,
    pub online: bool,
    pub players: u64,
    pub capacity: u64,
    /// in-game minutes at `clock_at` (unix ms), advancing one minute per `clock_rate` ms
    pub clock_minutes: f64,
    pub clock_rate: f64,
    pub clock_at: f64,
}

impl Server {
    pub fn game_time(&self, now_ms: f64) -> Option<String> {
        if self.clock_rate <= 0.0 {
            return None;
        }
        let m = (self.clock_minutes + (now_ms - self.clock_at) / self.clock_rate) as i64;
        Some(format!("{:02}:{:02}", m.rem_euclid(1440) / 60, m.rem_euclid(60)))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Live {
    pub players: u64,
    pub capacity: u64,
    pub moving: u64,
    pub record: u64,
    pub road_events: u64,
    pub convoys_now: u64,
    pub avg_speed: f64,
    pub client_version: String,
    pub servers: Vec<Server>,
    pub services: Vec<(String, bool, u64)>,
    pub cities: Vec<(String, String, u64)>,
    pub trucks: Vec<(String, u64)>,
    /// total players over the last 24 h: (unix ms, players)
    pub history: Vec<(f64, f64)>,
    pub peak: u64,
    pub average: u64,
}

fn s(v: &Value, p: &str) -> String {
    v.pointer(p).and_then(Value::as_str).unwrap_or("").to_string()
}
fn n(v: &Value, p: &str) -> f64 {
    v.pointer(p).and_then(Value::as_f64).unwrap_or(0.0)
}
fn arr<'a>(v: &'a Value, p: &str) -> &'a [Value] {
    v.pointer(p).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

pub fn parse_live(v: &Value) -> Live {
    let mut history: std::collections::BTreeMap<i64, f64> = Default::default();
    // points are [bucket index, value]; a bucket starts at from + index × bucketMinutes
    let from = v.pointer("/statsHistory/from").and_then(Value::as_f64).unwrap_or(0.0);
    let bucket_ms = v.pointer("/statsHistory/bucketMinutes").and_then(Value::as_f64).filter(|m| *m > 0.0).unwrap_or(10.0) * 60_000.0;
    if let Some(series) = v.pointer("/statsHistory/series").and_then(Value::as_object) {
        for points in series.values().filter_map(Value::as_array) {
            for p in points {
                if let (Some(t), Some(y)) = (p.get(0).and_then(Value::as_f64), p.get(1).and_then(Value::as_f64)) {
                    *history.entry((from + t * bucket_ms) as i64).or_default() += y;
                }
            }
        }
    }
    let notes = s(v, "/status/client/notes");
    Live {
        players: n(v, "/status/players/online") as u64,
        capacity: n(v, "/status/players/capacity") as u64,
        moving: n(v, "/status/players/moving") as u64,
        record: n(v, "/statsOverview/record/players") as u64,
        road_events: n(v, "/status/roadEventsCount") as u64,
        convoys_now: n(v, "/deepStats/now/convoys") as u64,
        avg_speed: n(v, "/liveTelemetry/avgMovingSpeedKmh"),
        client_version: notes.split('.').take(3).collect::<Vec<_>>().join(".").trim().to_string(),
        servers: arr(v, "/status/servers")
            .iter()
            .map(|x| Server {
                name: s(x, "/name"),
                online: x.pointer("/online").and_then(Value::as_bool).unwrap_or(false),
                players: n(x, "/players") as u64,
                capacity: n(x, "/capacity") as u64,
                clock_minutes: n(x, "/clock/minutes") + n(x, "/clock/subMs") / n(x, "/clock/rate").max(1.0),
                clock_rate: n(x, "/clock/rate"),
                clock_at: n(x, "/clock/at"),
            })
            .collect(),
        services: arr(v, "/services")
            .iter()
            .map(|x| (s(x, "/name"), x.pointer("/operational").and_then(Value::as_bool).unwrap_or(false), n(x, "/latencyMs") as u64))
            .collect(),
        cities: arr(v, "/deepStats/now/cities").iter().map(|x| (s(x, "/name"), s(x, "/country"), n(x, "/count") as u64)).collect(),
        trucks: arr(v, "/truckPopularity/brands").iter().map(|x| (s(x, "/brand"), n(x, "/count") as u64)).collect(),
        history: history.into_iter().map(|(t, y)| (t as f64, y)).collect(),
        peak: n(v, "/statsHistory/peak/players") as u64,
        average: n(v, "/statsHistory/average") as u64,
    }
}

pub fn fetch_live() -> Result<Live, String> {
    get_json(STATS_URL).map(|v| parse_live(&v))
}

#[derive(Clone, Debug)]
pub struct Event {
    pub title: String,
    pub server: String,
    pub departure: i64,
    pub meetup: i64,
    pub from: String,
    pub to: String,
    pub organizer: String,
    pub dlc: String,
    pub voice_url: String,
}

pub fn parse_events(v: &Value, now: i64) -> Vec<Event> {
    let place = |x: &Value, p: &str| {
        let (city, depot) = (s(x, &format!("{p}/city")), s(x, &format!("{p}/depot")));
        if depot.is_empty() { city } else { format!("{city} · {depot}") }
    };
    let mut out: Vec<Event> = arr(v, "/events")
        .iter()
        .filter(|x| s(x, "/status") == "approved")
        .filter_map(|x| {
            let departure = parse_iso(&s(x, "/departureAt"))?;
            (departure > now - 3600).then(|| Event {
                title: s(x, "/title"),
                server: s(x, "/server"),
                departure,
                meetup: parse_iso(&s(x, "/meetupAt")).unwrap_or(departure),
                from: place(x, "/from"),
                to: place(x, "/to"),
                organizer: { let o = s(x, "/organizer"); if o.is_empty() { s(x, "/owner/name") } else { o } },
                dlc: s(x, "/dlc"),
                voice_url: s(x, "/voiceUrl"),
            })
        })
        .collect();
    out.sort_by_key(|e| e.departure);
    out
}

pub fn fetch_events() -> Result<Vec<Event>, String> {
    get_json(EVENTS_URL).map(|v| parse_events(&v, now_secs()))
}

// ------------------------------------------------------------------ time

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// "2026-12-11T18:00:00.000Z" → unix seconds (UTC only, which is what the APIs send).
pub fn parse_iso(t: &str) -> Option<i64> {
    let num = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // days from civil (Howard Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146097 + doe - 719468) * 86400 + hh * 3600 + mm * 60 + ss)
}

pub fn local_time(secs: i64, with_date: bool) -> String {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return String::new();
    }
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    if with_date {
        format!("{} {} {}, {:02}:{:02}", DAYS[tm.tm_wday as usize % 7], tm.tm_mday, MONTHS[tm.tm_mon as usize % 12], tm.tm_hour, tm.tm_min)
    } else {
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
}

pub fn relative(secs_from_now: i64) -> String {
    let a = secs_from_now.abs();
    let txt = if a < 3600 { format!("{} min", a / 60) } else if a < 86400 * 2 { format!("{} h", a / 3600) } else { format!("{} days", a / 86400) };
    if secs_from_now >= 0 { format!("in {txt}") } else { format!("{txt} ago") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_parses() {
        assert_eq!(parse_iso("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_iso("2026-12-11T18:00:00.000Z"), Some(1_797_012_000));
        assert_eq!(parse_iso("garbage"), None);
    }

    #[test]
    fn installer_check_rejects_junk() {
        assert!(check_installer(b"hello").is_err());
        let mut fake = vec![0u8; 2 << 20];
        fake[..2].copy_from_slice(b"MZ");
        assert!(check_installer(&fake).is_err());
    }

    #[test]
    fn live_and_events_parse() {
        let v: Value = serde_json::from_str(r#"{"status":{"players":{"online":579,"capacity":4000,"moving":307},
          "client":{"notes":"HaulMP 0.86.10. Small fixes.","publishedAt":"2026-11-28T11:50:52.039Z"},
          "servers":[{"name":"Europe 1","online":true,"players":507,"capacity":4000,"clock":{"minutes":1440,"subMs":0,"rate":10000,"at":0}}]},
          "statsHistory":{"series":{"a":[[1,2],[2,3]],"b":[[1,5]]}},"services":[{"name":"Website","operational":true,"latencyMs":59}]}"#).unwrap();
        let l = parse_live(&v);
        assert_eq!((l.players, l.client_version.as_str()), (579, "HaulMP 0.86.10"));
        assert_eq!(l.history, vec![(600_000.0, 7.0), (1_200_000.0, 3.0)]);
        assert_eq!(l.servers[0].game_time(600_000.0).as_deref(), Some("01:00"));
        let e: Value = serde_json::from_str(r#"{"events":[{"status":"approved","title":"T","departureAt":"2026-12-11T18:00:00.000Z",
          "from":{"city":"Poznań","depot":"FCP"},"to":{"city":"Luxembourg","depot":""},"owner":{"name":"Yogi"}},
          {"status":"pending","title":"X","departureAt":"2026-12-11T18:00:00.000Z"}]}"#).unwrap();
        let ev = parse_events(&e, 0);
        assert_eq!(ev.len(), 1);
        assert_eq!((ev[0].from.as_str(), ev[0].to.as_str(), ev[0].organizer.as_str()), ("Poznań · FCP", "Luxembourg", "Yogi"));
    }
}
