//! System monitor (`GET /api/sysmon`) and frontend/app version (`GET /api/webui/version`).

use serde_json::{json, Value};
use std::{
    collections::HashSet,
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        SystemInformation::{GetSystemInfo, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO},
        Threading::GetSystemTimes,
    },
};

#[link(name = "kernel32")]
extern "system" {
    fn GetDiskFreeSpaceExW(path: *const u16, available: *mut u64, total: *mut u64, free: *mut u64) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(hkey: *mut c_void, subkey: *const u16, options: u32, sam: u32, out: *mut *mut c_void) -> i32;
    fn RegQueryValueExW(
        hkey: *mut c_void,
        name: *const u16,
        reserved: *mut u32,
        kind: *mut u32,
        data: *mut u8,
        len: *mut u32,
    ) -> i32;
    fn RegCloseKey(hkey: *mut c_void) -> i32;
}

const HKEY_LOCAL_MACHINE: *mut c_void = 0x8000_0002usize as *mut c_void;
const KEY_READ: u32 = 0x20019;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn ft_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn cpu_name() -> String {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| unsafe {
        let sub = wide(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0");
        let val = wide("ProcessorNameString");
        let mut hkey: *mut c_void = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, sub.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return String::new();
        }
        let mut kind = 0u32;
        let mut bytes = 0u32;
        let mut out = String::new();
        if RegQueryValueExW(hkey, val.as_ptr(), std::ptr::null_mut(), &mut kind, std::ptr::null_mut(), &mut bytes) == 0
            && bytes >= 2
            && bytes <= 4096
        {
            let mut buf = vec![0u16; (bytes as usize + 1) / 2];
            if RegQueryValueExW(hkey, val.as_ptr(), std::ptr::null_mut(), &mut kind, buf.as_mut_ptr().cast(), &mut bytes) == 0 {
                let n = (bytes as usize / 2).min(buf.len());
                out = String::from_utf16_lossy(&buf[..n])
                    .trim_end_matches('\0')
                    .trim()
                    .to_owned();
            }
        }
        RegCloseKey(hkey);
        out
    })
    .clone()
}

fn sample_cpu_percent() -> f64 {
    let read_times = || -> Option<(u64, u64, u64)> {
        let (mut idle, mut kernel, mut user) = (
            FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 },
            FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 },
            FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 },
        );
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return None;
        }
        Some((ft_u64(idle), ft_u64(kernel), ft_u64(user)))
    };
    let Some((i1, k1, u1)) = read_times() else { return 0.0 };
    std::thread::sleep(Duration::from_millis(200));
    let Some((i2, k2, u2)) = read_times() else { return 0.0 };
    let di = i2.saturating_sub(i1);
    let dk = k2.saturating_sub(k1);
    let du = u2.saturating_sub(u1);
    let total = dk.saturating_add(du);
    if total == 0 {
        return 0.0;
    }
    let busy = total.saturating_sub(di);
    (((busy as f64) * 100.0 / (total as f64)) * 10.0).round() / 10.0
}

fn drive_letter(path: &Path) -> String {
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        format!("{}:", (bytes[0] as char).to_ascii_uppercase())
    } else {
        "C:".into()
    }
}

fn collect_sysmon(data_dir: &Path) -> Value {
    let cpu = sample_cpu_percent();
    let cores = unsafe {
        let mut info: SYSTEM_INFO = std::mem::zeroed();
        GetSystemInfo(&mut info);
        info.dwNumberOfProcessors
    };
    let (mem_total, mem_used, mem_pct) = unsafe {
        let mut ms: MEMORYSTATUSEX = std::mem::zeroed();
        ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut ms) != 0 && ms.ullTotalPhys > 0 {
            let used = ms.ullTotalPhys.saturating_sub(ms.ullAvailPhys);
            let pct = (((used as f64) * 100.0 / (ms.ullTotalPhys as f64)) * 10.0).round() / 10.0;
            (ms.ullTotalPhys, used, pct)
        } else {
            (0, 0, 0.0)
        }
    };

    let data_drive = drive_letter(data_dir);
    let mut seen = HashSet::new();
    let mut disks = Vec::new();
    for letter in ["C:", data_drive.as_str()] {
        let key = letter.to_ascii_uppercase();
        if !seen.insert(key.clone()) {
            continue;
        }
        let root = format!("{key}\\");
        let root_w = wide(&root);
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        if unsafe { GetDiskFreeSpaceExW(root_w.as_ptr(), &mut avail, &mut total, &mut free) } != 0 && total > 0 {
            let used = total.saturating_sub(free);
            let pct = (((used as f64) * 100.0 / (total as f64)) * 10.0).round() / 10.0;
            disks.push(json!({
                "drive": key,
                "total": total,
                "used": used,
                "percent": pct,
            }));
        }
        if disks.len() >= 2 {
            break;
        }
    }

    let uptime_s = unsafe { GetTickCount64() } / 1000;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    json!({
        "ok": true,
        "cpu": cpu,
        "cpu_cores": cores,
        "cpu_name": cpu_name(),
        "mem": { "total": mem_total, "used": mem_used, "percent": mem_pct },
        "net": { "down_bps": 0, "up_bps": 0 },
        "disks": disks,
        "uptime_s": uptime_s,
        "ts": ts,
    })
}

pub struct Sysmon {
    data_dir: PathBuf,
    sys_cache: Mutex<Option<(Instant, Value)>>,
    ver_cache: Mutex<Option<(Instant, String)>>,
}

impl Sysmon {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            sys_cache: Mutex::new(None),
            ver_cache: Mutex::new(None),
        }
    }

    pub fn card(&self) -> Value {
        let mut guard = self.sys_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, val)) = guard.as_ref() {
            if at.elapsed() < Duration::from_secs(2) {
                return val.clone();
            }
        }
        let val = collect_sysmon(&self.data_dir);
        *guard = Some((Instant::now(), val.clone()));
        val
    }

    fn webui_dir(&self) -> PathBuf {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let cand = dir.join("webui");
                if cand.is_dir() {
                    return cand;
                }
            }
        }
        let cand = self.data_dir.join("webui");
        if cand.is_dir() {
            return cand;
        }
        PathBuf::from("webui")
    }

    fn app_version(&self) -> String {
        let mut cands = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                cands.push(dir.join("VERSION"));
            }
        }
        cands.push(self.data_dir.join("VERSION"));
        if let Some(parent) = self.data_dir.parent() {
            cands.push(parent.join("VERSION"));
        }
        for c in cands {
            if let Ok(raw) = std::fs::read_to_string(&c) {
                let v = raw.trim();
                if !v.is_empty() {
                    return v.to_owned();
                }
            }
        }
        crate::toolbox::BUILD_VERSION.trim().to_owned()
    }

    fn webui_mtime(&self, dir: &Path) -> String {
        let mut guard = self.ver_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, val)) = guard.as_ref() {
            if at.elapsed() < Duration::from_secs(3) {
                return val.clone();
            }
        }
        let newest = walk_newest_mtime(dir);
        let formatted = format!("{newest:.3}");
        *guard = Some((Instant::now(), formatted.clone()));
        formatted
    }

    pub fn version(&self) -> Value {
        let dir = self.webui_dir();
        json!({
            "version": self.webui_mtime(&dir),
            "app_version": self.app_version(),
            "webui_dir": dir.to_string_lossy(),
        })
    }
}

fn walk_newest_mtime(dir: &Path) -> f64 {
    let mut newest = 0.0f64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&cur) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            let ext_ok = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "html" | "js" | "css" | "svg"));
            if !ext_ok {
                continue;
            }
            if let Ok(t) = meta.modified() {
                if let Ok(dur) = t.duration_since(UNIX_EPOCH) {
                    newest = newest.max(dur.as_secs_f64());
                }
            }
        }
    }
    newest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_system_metrics_and_webui_version() {
        let tmp = std::env::temp_dir().join(format!("xy-sysmon-{}", std::process::id()));
        let _ = std::fs::create_dir_all(tmp.join("webui"));
        std::fs::write(tmp.join("VERSION"), "v9.9.9-test\n").unwrap();
        std::fs::write(tmp.join("webui").join("index.html"), "<html></html>").unwrap();

        let sys = Sysmon::new(&tmp);
        let card = sys.card();
        assert_eq!(card["ok"], true);
        assert!(card["cpu_cores"].as_u64().unwrap_or(0) > 0, "{card}");
        assert!(card["mem"]["total"].as_u64().unwrap_or(0) > 0, "{card}");
        assert!(!card["disks"].as_array().unwrap().is_empty(), "{card}");

        let ver = sys.version();
        assert_eq!(ver["app_version"], "v9.9.9-test");
        assert!(ver["version"].as_str().unwrap().parse::<f64>().unwrap_or(0.0) > 0.0, "{ver}");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
