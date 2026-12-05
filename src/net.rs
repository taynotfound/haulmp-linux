//! HTTP: the HaulMP installer download and HaulMP's own APIs (haulmp.com/api/status, map.haulmp.com).

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

pub const INSTALLER_URL: &str = "https://accounts.haulmp.com/download";
const SERVERS_URL: &str = "https://map.haulmp.com/api/servers";
const LIVE_URL: &str = "https://map.haulmp.com/api/live";
const STATUS_URL: &str = "https://haulmp.com/api/status";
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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Server {
    pub name: String,
    pub online: bool,
    pub players: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Live {
    /// players on all servers
    pub players: u64,
    pub servers: Vec<Server>,
    /// from the live map: drivers moving faster than 5 km/h, the rest parked
    pub on_map: u64,
    pub moving: u64,
    pub avg_speed: f64,
    pub coaches: u64,
    /// road events by kind, most first: (kind, count, a few example names)
    pub road_events: Vec<(String, u64, Vec<String>)>,
    pub road_events_total: u64,
    /// from haulmp.com/api/status
    pub capacity: u64,
    pub client_version: String,
    /// "2026-11-28"
    pub client_date: String,
    /// truck brands of nearby-listed drivers, most first
    pub trucks: Vec<(String, u64)>,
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

/// `servers` is map.haulmp.com/api/servers, `live` is map.haulmp.com/api/live, `status` is haulmp.com/api/status.
pub fn parse_live(servers: &Value, live: &Value, status: &Value) -> Live {
    let servers: Vec<Server> = servers
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .map(|x| Server { name: s(x, "/name"), online: x.pointer("/online").and_then(Value::as_bool).unwrap_or(false), players: n(x, "/players") as u64 })
        .collect();
    let players = arr(live, "/players");
    let speeds: Vec<f64> = players.iter().map(|p| n(p, "/speed")).filter(|v| *v >= 5.0).collect();
    let mut kinds: std::collections::BTreeMap<String, (u64, Vec<String>)> = Default::default();
    for e in arr(live, "/events") {
        let k = kinds.entry(s(e, "/kind")).or_default();
        k.0 += 1;
        if k.1.len() < 3 {
            k.1.push(s(e, "/name"));
        }
    }
    let mut road_events: Vec<(String, u64, Vec<String>)> = kinds.into_iter().map(|(k, (c, names))| (k, c, names)).collect();
    road_events.sort_by(|a, b| b.1.cmp(&a.1));
    let mut brands: std::collections::BTreeMap<String, u64> = Default::default();
    for d in arr(status, "/drivers") {
        if let Some(b) = s(d, "/model").split_whitespace().next() {
            *brands.entry(b.to_string()).or_default() += 1;
        }
    }
    let mut trucks: Vec<(String, u64)> = brands.into_iter().collect();
    trucks.sort_by(|a, b| b.1.cmp(&a.1));
    let notes = s(status, "/client/notes");
    Live {
        players: servers.iter().map(|s| s.players).sum(),
        servers,
        on_map: players.len() as u64,
        moving: speeds.len() as u64,
        avg_speed: if speeds.is_empty() { 0.0 } else { speeds.iter().sum::<f64>() / speeds.len() as f64 },
        coaches: players.iter().filter(|p| s(p, "/v") == "coach").count() as u64,
        road_events_total: road_events.iter().map(|e| e.1).sum(),
        road_events,
        capacity: n(status, "/maxPlayers") as u64,
        // "HaulMP 0.86.10. Small fixes…" → "HaulMP 0.86.10"
        client_version: notes.split(". ").next().unwrap_or("").trim_end_matches('.').to_string(),
        client_date: s(status, "/client/publishedAt").chars().take(10).collect(),
        trucks,
    }
}

pub fn fetch_live() -> Result<Live, String> {
    // the server list is the core; the map and status only add detail, so they may fail on their own
    let servers = get_json(SERVERS_URL)?;
    let live = get_json(LIVE_URL).unwrap_or(Value::Null);
    let status = get_json(STATUS_URL).unwrap_or(Value::Null);
    Ok(parse_live(&servers, &live, &status))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_check_rejects_junk() {
        assert!(check_installer(b"hello").is_err());
        let mut fake = vec![0u8; 2 << 20];
        fake[..2].copy_from_slice(b"MZ");
        assert!(check_installer(&fake).is_err());
    }

    #[test]
    fn live_parses() {
        let servers: Value = serde_json::from_str(r#"[{"id":"europe1","name":"Europe 1","online":true,"players":290},
          {"id":"traffic","name":"Traffic 1","online":false,"players":36}]"#).unwrap();
        let live: Value = serde_json::from_str(r#"{"players":[{"speed":80,"v":"coach"},{"speed":100},{"speed":0}],
          "events":[{"kind":"police","name":"Police near Ulm"},{"kind":"accident","name":"A"},{"kind":"accident","name":"B"}]}"#).unwrap();
        let status: Value = serde_json::from_str(r#"{"maxPlayers":4000,"drivers":[{"model":"Scania S"},{"model":"Scania R"},{"model":"DAF XF"}],
          "client":{"notes":"HaulMP 0.86.10. Small fixes to the sign-in window.","publishedAt":"2026-11-28T11:50:52.039Z"}}"#).unwrap();
        let l = parse_live(&servers, &live, &status);
        assert_eq!((l.capacity, l.client_version.as_str(), l.client_date.as_str()), (4000, "HaulMP 0.86.10", "2026-11-28"));
        assert_eq!(l.trucks[0], ("Scania".to_string(), 2));
        assert_eq!(parse_live(&servers, &Value::Null, &Value::Null).players, 326);
        assert_eq!((l.players, l.on_map, l.moving, l.coaches, l.road_events_total), (326, 3, 2, 1, 3));
        assert_eq!(l.avg_speed, 90.0);
        assert_eq!(l.road_events[0], ("accident".to_string(), 2, vec!["A".to_string(), "B".to_string()]));
        assert!(!l.servers[1].online);
    }
}
