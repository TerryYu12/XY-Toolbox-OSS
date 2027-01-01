//! App update checker and in-app download/verify/install controller.
use crate::{settings, theme, MainWindow, UpdateState};
use serde_json::{json, Value};
use slint::{ComponentHandle, Global, Timer, TimerMode};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

const MAX_RELEASE_NOTES_CHARS: usize = 4000;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UpdatePayload {
    pub ok: bool,
    pub has_update: bool,
    pub in_app_supported: bool,
    pub current_version: String,
    pub latest_version: String,
    pub release_title: String,
    pub release_notes: String,
    pub published_date: String,
    pub asset_label: String,
    pub status_text: String,
    pub status_level: i32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateJobView {
    pub ok: bool,
    pub stage: String,
    pub version: String,
    pub progress: f32,
    pub progress_text: String,
    pub sha256_verified: bool,
    pub error: String,
}

#[derive(Default)]
struct UpdaterCore {
    last: Option<UpdatePayload>,
    session_dismissed: Option<String>,
    skipped_version: Option<String>,
    in_flight: bool,
    last_stage: String,
}

pub struct UpdateController {
    _periodic: Option<Timer>,
    _poll: Option<Timer>,
}

fn clean_ver(raw: &str) -> String {
    raw.trim().trim_start_matches(['v', 'V']).to_owned()
}

fn clipped_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let mut out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_published_date(raw: &str) -> String {
    let head = raw.trim().get(..10).unwrap_or("");
    let bytes = head.as_bytes();
    if bytes.len() == 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        head.to_owned()
    } else {
        String::new()
    }
}

fn build_asset_label(data: &Value) -> (bool, String) {
    let exe_url = data["exe_download_url"].as_str().unwrap_or("").trim();
    let zip_url = data["zip_download_url"].as_str().unwrap_or("").trim();
    let dl_url = data["download_url"].as_str().unwrap_or("").trim();
    let explicit = data["in_app_supported"].as_bool();

    let supported = explicit.unwrap_or_else(|| {
        !exe_url.is_empty()
            || !zip_url.is_empty()
            || dl_url.to_ascii_lowercase().ends_with(".exe")
            || dl_url.to_ascii_lowercase().ends_with(".zip")
    });
    if !supported {
        return (false, String::new());
    }

    let has_webui = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("webui").is_dir()))
        .unwrap_or(false);
    let (name, size) = if has_webui && !zip_url.is_empty() {
        (
            data["zip_asset_name"].as_str().unwrap_or("XiaoyuToolbox-OSS.zip").trim(),
            data["zip_asset_size"].as_u64().unwrap_or(0),
        )
    } else if !exe_url.is_empty() {
        (
            data["exe_asset_name"].as_str().unwrap_or("XiaoyuToolbox-OSS.exe").trim(),
            data["exe_asset_size"].as_u64().unwrap_or(0),
        )
    } else if !zip_url.is_empty() {
        (
            data["zip_asset_name"].as_str().unwrap_or("XiaoyuToolbox-OSS.zip").trim(),
            data["zip_asset_size"].as_u64().unwrap_or(0),
        )
    } else {
        ("更新包", 0)
    };

    let label = if size > 0 {
        format!("安装包：{name}（约 {}）", format_bytes(size))
    } else {
        format!("安装包：{name}")
    };
    (true, label)
}

pub fn parse_update_response(data: &Value) -> Result<UpdatePayload, String> {
    if !data.is_object() {
        return Err("更新接口格式不兼容".to_owned());
    }

    let ok = data["ok"].as_bool().unwrap_or(false);
    let current_version = clean_ver(data["current_version"].as_str().unwrap_or(""));
    let latest_version = clean_ver(data["latest_version"].as_str().unwrap_or(""));

    if !ok {
        let err = data["error"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| clipped_chars(s, 120))
            .unwrap_or_else(|| "检查更新失败".to_owned());
        return Ok(UpdatePayload {
            ok: false,
            has_update: false,
            current_version,
            latest_version,
            status_text: err,
            status_level: -1,
            ..Default::default()
        });
    }

    let has_update = data["has_update"].as_bool().unwrap_or(false) && !latest_version.is_empty();
    if !has_update {
        let msg = data["message"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| clipped_chars(s, 120))
            .unwrap_or_else(|| "已是最新版本".to_owned());
        return Ok(UpdatePayload {
            ok: true,
            has_update: false,
            current_version,
            latest_version,
            status_text: msg,
            status_level: 1,
            ..Default::default()
        });
    }

    let raw_title = data["release_title"].as_str().map(str::trim).unwrap_or("");
    let release_title = if clean_ver(raw_title) == latest_version {
        String::new()
    } else {
        clipped_chars(raw_title, 160)
    };

    let raw_notes = data["release_notes"].as_str().map(str::trim).unwrap_or("");
    let release_notes = if raw_notes.is_empty() {
        "暂无更新说明。".to_owned()
    } else {
        clipped_chars(raw_notes, MAX_RELEASE_NOTES_CHARS)
    };

    let published_date = format_published_date(data["published_at"].as_str().unwrap_or(""));
    let (in_app_supported, asset_label) = build_asset_label(data);

    Ok(UpdatePayload {
        ok: true,
        has_update: true,
        in_app_supported,
        current_version,
        latest_version: latest_version.clone(),
        release_title,
        release_notes,
        published_date,
        asset_label,
        status_text: format!("发现新版本 v{latest_version}"),
        status_level: -1,
    })
}

pub fn parse_job_status(data: &Value) -> Result<UpdateJobView, String> {
    if !data.is_object() {
        return Err("更新进度格式不兼容".to_owned());
    }
    let stage = data["stage"].as_str().unwrap_or("idle").trim().to_owned();
    let version = clean_ver(data["version"].as_str().unwrap_or(""));
    let downloaded = data["downloaded_bytes"].as_u64().unwrap_or(0);
    let total = data["total_bytes"].as_u64().unwrap_or(0);
    let speed = data["speed_bps"].as_u64().unwrap_or(0);
    let pct = data["percent"].as_f64().unwrap_or(0.0);
    let progress = if total > 0 {
        (downloaded as f32 / total as f32).clamp(0.0, 1.0)
    } else {
        ((pct as f32) / 100.0).clamp(0.0, 1.0)
    };

    let progress_text = match stage.as_str() {
        "downloading" => {
            let size_txt = if total > 0 {
                format!("{} / {}", format_bytes(downloaded), format_bytes(total))
            } else {
                format_bytes(downloaded)
            };
            if speed > 0 {
                format!("{size_txt}  ·  {}/s", format_bytes(speed))
            } else {
                size_txt
            }
        }
        "verifying" => "正在核对文件头与 SHA-256 摘要…".to_owned(),
        _ => data["message"].as_str().unwrap_or("").to_owned(),
    };

    Ok(UpdateJobView {
        ok: data["ok"].as_bool().unwrap_or(stage != "error"),
        stage,
        version,
        progress,
        progress_text,
        sha256_verified: data["sha256_verified"].as_bool().unwrap_or(false),
        error: data["error"].as_str().unwrap_or("").trim().to_owned(),
    })
}

pub fn should_auto_popup(
    latest_ver: &str,
    skipped: Option<&str>,
    session_dismissed: Option<&str>,
    already_open: bool,
) -> bool {
    let ver = clean_ver(latest_ver);
    if ver.is_empty() || already_open {
        return false;
    }
    if skipped.map(clean_ver).as_deref() == Some(ver.as_str()) {
        return false;
    }
    if session_dismissed.map(clean_ver).as_deref() == Some(ver.as_str()) {
        return false;
    }
    true
}

fn apply_payload(ui: &MainWindow, payload: &UpdatePayload, manual: bool, core: &Arc<Mutex<UpdaterCore>>) {
    let up = UpdateState::get(ui);
    up.set_checking(false);
    if !payload.current_version.is_empty() {
        up.set_current_version(payload.current_version.clone().into());
    }
    up.set_has_update(payload.has_update);
    up.set_in_app_supported(payload.in_app_supported);
    up.set_latest_version(payload.latest_version.clone().into());
    up.set_release_title(payload.release_title.clone().into());
    up.set_release_notes(payload.release_notes.clone().into());
    up.set_published_date(payload.published_date.clone().into());
    up.set_asset_label(payload.asset_label.clone().into());
    up.set_status_text(payload.status_text.clone().into());
    up.set_status_level(payload.status_level);

    let should_open = {
        let mut guard = core.lock().unwrap();
        let open = if payload.has_update {
            if manual {
                true
            } else {
                should_auto_popup(
                    &payload.latest_version,
                    guard.skipped_version.as_deref(),
                    guard.session_dismissed.as_deref(),
                    up.get_dialog_open(),
                )
            }
        } else {
            false
        };
        guard.last = Some(payload.clone());
        open
    };

    if should_open {
        up.set_dialog_open(true);
    }
}

fn apply_job_view(ui: &MainWindow, job: &UpdateJobView, core: &Arc<Mutex<UpdaterCore>>) {
    let up = UpdateState::get(ui);
    let prev_stage = {
        let mut guard = core.lock().unwrap();
        let prev = guard.last_stage.clone();
        guard.last_stage = job.stage.clone();
        prev
    };

    up.set_stage(job.stage.clone().into());
    up.set_progress(job.progress);
    up.set_progress_text(job.progress_text.clone().into());
    up.set_sha256_verified(job.sha256_verified);
    up.set_error_text(job.error.clone().into());

    match job.stage.as_str() {
        "downloading" => {
            up.set_status_text(format!("正在下载新版 ({}%)", (job.progress * 100.0).round() as i32).into());
            up.set_status_level(0);
        }
        "verifying" => {
            up.set_status_text("正在校验安装包…".into());
            up.set_status_level(0);
        }
        "ready" => {
            up.set_status_text(format!("新版 v{} 已就绪，可立即安装", job.version).into());
            up.set_status_level(1);
            if matches!(prev_stage.as_str(), "downloading" | "verifying") {
                up.set_dialog_open(true);
            }
        }
        "error" => {
            up.set_status_text("更新下载失败".into());
            up.set_status_level(-1);
        }
        "cancelled" => {
            if !job.version.is_empty() {
                up.set_status_text(format!("发现新版本 v{}", job.version).into());
                up.set_status_level(-1);
            }
        }
        _ => {}
    }
}

fn trigger_check(ui: &MainWindow, port: u16, force: bool, manual: bool, core: Arc<Mutex<UpdaterCore>>) {
    {
        let mut guard = core.lock().unwrap();
        if guard.in_flight {
            return;
        }
        guard.in_flight = true;
    }

    let up = UpdateState::get(ui);
    up.set_checking(true);
    if manual {
        up.set_status_text("正在检查…".into());
        up.set_status_level(0);
    }

    let weak = ui.as_weak();
    let path = if force {
        "/api/toolbox/check_update?force=1"
    } else {
        "/api/toolbox/check_update"
    };
    std::thread::spawn(move || {
        let agent = settings::client(10);
        let outcome = settings::get_json(&agent, port, path).and_then(|(status, body)| {
            if status != 200 {
                return Err(settings::api_error_message(status, &body, "检查更新失败"));
            }
            parse_update_response(&body)
        });
        let _ = slint::invoke_from_event_loop(move || {
            core.lock().unwrap().in_flight = false;
            let Some(u) = weak.upgrade() else { return };
            match outcome {
                Ok(payload) => apply_payload(&u, &payload, manual, &core),
                Err(err) => {
                    let up = UpdateState::get(&u);
                    up.set_checking(false);
                    up.set_status_text(err.into());
                    up.set_status_level(-1);
                }
            }
        });
    });
}

fn poll_job_once(ui: &MainWindow, port: u16, core: Arc<Mutex<UpdaterCore>>) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let agent = settings::client(5);
        let outcome = settings::get_json(&agent, port, "/api/toolbox/update/status").and_then(|(status, body)| {
            if status != 200 {
                return Err(settings::api_error_message(status, &body, "读取更新进度失败"));
            }
            parse_job_status(&body)
        });
        let _ = slint::invoke_from_event_loop(move || {
            let Some(u) = weak.upgrade() else { return };
            if let Ok(job) = outcome {
                apply_job_view(&u, &job, &core);
            }
        });
    });
}

fn current_dialog_version(ui: &MainWindow, core: &Arc<Mutex<UpdaterCore>>) -> String {
    if let Some(last) = core.lock().unwrap().last.as_ref().filter(|p| !p.latest_version.is_empty()) {
        return last.latest_version.clone();
    }
    clean_ver(UpdateState::get(ui).get_latest_version().as_str())
}

pub fn install(
    ui: &MainWindow,
    port: u16,
    demo: bool,
    smoke: bool,
    persist: bool,
    layout: Rc<RefCell<theme::Layout>>,
    demo_update: bool,
) -> UpdateController {
    let cur = clean_ver(crate::APP_VERSION);
    if !cur.is_empty() {
        UpdateState::get(ui).set_current_version(cur.into());
    }

    let core = Arc::new(Mutex::new(UpdaterCore {
        skipped_version: layout.borrow().skipped_update_version.clone(),
        last_stage: "idle".to_owned(),
        ..Default::default()
    }));
    let up = UpdateState::get(ui);

    // 1. Check now
    let w = ui.as_weak();
    let cr = core.clone();
    up.on_check_now(move || {
        let Some(u) = w.upgrade() else { return };
        if demo {
            let cur = clean_ver(crate::APP_VERSION);
            let demo_payload = UpdatePayload {
                ok: true,
                has_update: false,
                current_version: cur.clone(),
                latest_version: cur,
                status_text: "当前已是最新版本（示例模式）".to_owned(),
                status_level: 1,
                ..Default::default()
            };
            apply_payload(&u, &demo_payload, true, &cr);
            return;
        }
        trigger_check(&u, port, true, true, cr.clone());
    });

    // 2. Open dialog
    let w = ui.as_weak();
    let cr = core.clone();
    up.on_open_dialog(move || {
        let Some(u) = w.upgrade() else { return };
        if cr.lock().unwrap().last.as_ref().is_some_and(|p| p.has_update) {
            UpdateState::get(&u).set_dialog_open(true);
        }
    });

    // 3. Remind later / close
    let w = ui.as_weak();
    let cr = core.clone();
    up.on_remind_later(move || {
        let Some(u) = w.upgrade() else { return };
        let up = UpdateState::get(&u);
        if up.get_stage() == "installing" {
            return;
        }
        if !matches!(up.get_stage().as_str(), "downloading" | "verifying") {
            let ver = current_dialog_version(&u, &cr);
            if !ver.is_empty() {
                cr.lock().unwrap().session_dismissed = Some(ver);
            }
        }
        up.set_dialog_open(false);
    });

    // 4. Skip version
    let w = ui.as_weak();
    let cr = core.clone();
    let ly = layout.clone();
    up.on_skip_version(move || {
        let Some(u) = w.upgrade() else { return };
        let ver = current_dialog_version(&u, &cr);
        if !ver.is_empty() {
            {
                let mut guard = cr.lock().unwrap();
                guard.session_dismissed = Some(ver.clone());
                guard.skipped_version = Some(ver.clone());
            }
            let mut guard = ly.borrow_mut();
            guard.skipped_update_version = Some(ver);
            if persist {
                guard.save();
            }
        }
        UpdateState::get(&u).set_dialog_open(false);
    });

    // 5. Start in-app download
    let w = ui.as_weak();
    let cr = core.clone();
    up.on_start_download(move || {
        let Some(u) = w.upgrade() else { return };
        if demo {
            let up = UpdateState::get(&u);
            up.set_stage("downloading".into());
            up.set_progress(0.42);
            up.set_progress_text("7.8 MB / 18.4 MB  ·  6.2 MB/s".into());
            let w2 = u.as_weak();
            let cr2 = cr.clone();
            Timer::single_shot(Duration::from_millis(900), move || {
                let Some(u2) = w2.upgrade() else { return };
                apply_job_view(
                    &u2,
                    &UpdateJobView {
                        ok: true,
                        stage: "ready".to_owned(),
                        version: "3.1.0".to_owned(),
                        progress: 1.0,
                        progress_text: String::new(),
                        sha256_verified: true,
                        error: String::new(),
                    },
                    &cr2,
                );
            });
            return;
        }

        {
            let up = UpdateState::get(&u);
            up.set_stage("downloading".into());
            up.set_progress(0.0);
            up.set_progress_text("正在连接下载服务器…".into());
            up.set_error_text(Default::default());
        }
        cr.lock().unwrap().last_stage = "downloading".to_owned();

        let weak = u.as_weak();
        let cr_bg = cr.clone();
        std::thread::spawn(move || {
            let agent = settings::client(10);
            let res = settings::post_json(&agent, port, "/api/toolbox/update/download", &json!({}));
            let _ = slint::invoke_from_event_loop(move || {
                let Some(u) = weak.upgrade() else { return };
                match res {
                    Ok((status, body)) if status == 200 => {
                        if let Ok(job) = parse_job_status(&body) {
                            apply_job_view(&u, &job, &cr_bg);
                        }
                    }
                    Ok((status, body)) => {
                        let msg = settings::api_error_message(status, &body, "启动下载失败");
                        apply_job_view(
                            &u,
                            &UpdateJobView {
                                ok: false,
                                stage: "error".to_owned(),
                                error: msg,
                                ..Default::default()
                            },
                            &cr_bg,
                        );
                    }
                    Err(e) => {
                        apply_job_view(
                            &u,
                            &UpdateJobView {
                                ok: false,
                                stage: "error".to_owned(),
                                error: e,
                                ..Default::default()
                            },
                            &cr_bg,
                        );
                    }
                }
            });
        });
    });

    // 6. Cancel download
    let w = ui.as_weak();
    let cr = core.clone();
    up.on_cancel_download(move || {
        let Some(u) = w.upgrade() else { return };
        if demo {
            UpdateState::get(&u).set_stage("cancelled".into());
            return;
        }
        let weak = u.as_weak();
        let cr_bg = cr.clone();
        std::thread::spawn(move || {
            let agent = settings::client(5);
            let _ = settings::post_json(&agent, port, "/api/toolbox/update/cancel", &json!({}));
            let _ = slint::invoke_from_event_loop(move || {
                let Some(u) = weak.upgrade() else { return };
                apply_job_view(
                    &u,
                    &UpdateJobView {
                        ok: true,
                        stage: "cancelled".to_owned(),
                        version: current_dialog_version(&u, &cr_bg),
                        ..Default::default()
                    },
                    &cr_bg,
                );
            });
        });
    });

    // 7. Install staged update and quit so helper can replace & relaunch
    let w = ui.as_weak();
    let cr = core.clone();
    up.on_install_now(move || {
        let Some(u) = w.upgrade() else { return };
        if demo {
            UpdateState::get(&u).set_stage("installing".into());
            return;
        }
        UpdateState::get(&u).set_stage("installing".into());
        let weak = u.as_weak();
        let cr_bg = cr.clone();
        std::thread::spawn(move || {
            let agent = settings::client(10);
            let res = settings::post_json(&agent, port, "/api/toolbox/update/install", &json!({}));
            let _ = slint::invoke_from_event_loop(move || {
                let Some(u) = weak.upgrade() else { return };
                match res {
                    Ok((200, body)) if body["ok"].as_bool() == Some(true) => {
                        UpdateState::get(&u).set_stage("installing".into());
                        Timer::single_shot(Duration::from_millis(300), || {
                            let _ = slint::quit_event_loop();
                        });
                    }
                    Ok((status, body)) => {
                        let msg = settings::api_error_message(status, &body, "启动安装失败");
                        apply_job_view(
                            &u,
                            &UpdateJobView {
                                ok: false,
                                stage: "error".to_owned(),
                                error: msg,
                                ..Default::default()
                            },
                            &cr_bg,
                        );
                    }
                    Err(e) => {
                        apply_job_view(
                            &u,
                            &UpdateJobView {
                                ok: false,
                                stage: "error".to_owned(),
                                error: e,
                                ..Default::default()
                            },
                            &cr_bg,
                        );
                    }
                }
            });
        });
    });

    if demo && demo_update {
        let w = ui.as_weak();
        let cr = core.clone();
        Timer::single_shot(Duration::from_millis(200), move || {
            let Some(u) = w.upgrade() else { return };
            let cur = clean_ver(crate::APP_VERSION);
            let demo_payload = UpdatePayload {
                ok: true,
                has_update: true,
                in_app_supported: true,
                current_version: if cur.is_empty() { "3.0.0".to_owned() } else { cur },
                latest_version: "3.1.0".to_owned(),
                release_title: "v3.1.0 性能与升级体验优化".to_owned(),
                release_notes: "新增：\n- 全应用内自动检查、流式下载、SHA-256 校验与一键重启安装\n- 优化仪表盘加载速度与主题配色细节\n\n修复：\n- 修复部分情况下版本状态未及时刷新的问题".to_owned(),
                published_date: "2026-12-31".to_owned(),
                asset_label: "安装包：XiaoyuToolbox-OSS.exe（约 18.4 MB）".to_owned(),
                status_text: "发现新版本 v3.1.0".to_owned(),
                status_level: -1,
            };
            apply_payload(&u, &demo_payload, true, &cr);
        });
        return UpdateController { _periodic: None, _poll: None };
    }

    if demo || smoke {
        return UpdateController { _periodic: None, _poll: None };
    }

    let w = ui.as_weak();
    let cr = core.clone();
    Timer::single_shot(Duration::from_secs(2), move || {
        let Some(u) = w.upgrade() else { return };
        trigger_check(&u, port, false, false, cr.clone());
    });

    let periodic = Timer::default();
    let w = ui.as_weak();
    let cr = core.clone();
    periodic.start(TimerMode::Repeated, Duration::from_secs(6 * 3600), move || {
        let Some(u) = w.upgrade() else { return };
        trigger_check(&u, port, false, false, cr.clone());
    });

    let poll = Timer::default();
    let w = ui.as_weak();
    let cr = core.clone();
    poll.start(TimerMode::Repeated, Duration::from_millis(300), move || {
        let Some(u) = w.upgrade() else { return };
        if matches!(UpdateState::get(&u).get_stage().as_str(), "downloading" | "verifying") {
            poll_job_once(&u, port, cr.clone());
        }
    });

    UpdateController {
        _periodic: Some(periodic),
        _poll: Some(poll),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    #[test]
    fn published_date_accepts_iso_and_rejects_garbage() {
        assert_eq!(format_published_date("2026-12-31T08:30:00Z"), "2026-12-31");
        assert_eq!(format_published_date("  2026-01-02 "), "2026-01-02");
        assert_eq!(format_published_date("invalid"), "");
        assert_eq!(format_published_date("2026/12/31"), "");
    }

    #[test]
    fn parse_update_and_job_status_work() {
        let raw = json!({
            "ok": true,
            "has_update": true,
            "in_app_supported": true,
            "current_version": "v3.0.0",
            "latest_version": "3.1.0",
            "release_title": "v3.1.0",
            "release_notes": "   ",
            "exe_asset_name": "XiaoyuToolbox-OSS.exe",
            "exe_download_url": "https://github.com/TerryYu12/XY-Toolbox-OSS/releases/download/v3.1.0/XiaoyuToolbox-OSS.exe",
            "exe_asset_size": 10 * 1024 * 1024,
            "published_at": "2026-12-31T10:00:00Z"
        });
        let p = parse_update_response(&raw).unwrap();
        assert!(p.ok && p.has_update && p.in_app_supported);
        assert_eq!(p.current_version, "3.0.0");
        assert_eq!(p.latest_version, "3.1.0");
        assert_eq!(p.release_title, "");
        assert!(p.release_notes.contains("暂无更新说明"));
        assert!(p.asset_label.contains("XiaoyuToolbox-OSS.exe"));
        assert_eq!(p.published_date, "2026-12-31");
        assert_eq!(p.status_text, "发现新版本 v3.1.0");
        assert_eq!(p.status_level, -1);

        let j = parse_job_status(&json!({
            "ok": true,
            "stage": "downloading",
            "version": "3.1.0",
            "downloaded_bytes": 5 * 1024 * 1024,
            "total_bytes": 10 * 1024 * 1024,
            "speed_bps": 2 * 1024 * 1024,
            "percent": 50.0
        }))
        .unwrap();
        assert_eq!(j.stage, "downloading");
        assert!((j.progress - 0.5).abs() < 0.01);
        assert!(j.progress_text.contains("5.0 MB / 10.0 MB"));
        assert!(j.progress_text.contains("2.0 MB/s"));
    }

    #[test]
    fn parse_update_handles_latest_error_and_non_object() {
        let latest = parse_update_response(&json!({
            "ok": true,
            "has_update": false,
            "current_version": "3.0.0",
            "latest_version": "3.0.0",
            "message": "已是最新版"
        }))
        .unwrap();
        assert!(latest.ok && !latest.has_update);
        assert_eq!(latest.status_text, "已是最新版");
        assert_eq!(latest.status_level, 1);

        let err = parse_update_response(&json!({
            "ok": false,
            "current_version": "3.0.0",
            "error": "GitHub API 访问受限"
        }))
        .unwrap();
        assert!(!err.ok && !err.has_update);
        assert_eq!(err.status_text, "GitHub API 访问受限");
        assert_eq!(err.status_level, -1);

        assert!(parse_update_response(&json!([1, 2])).is_err());
    }

    #[test]
    fn auto_popup_respects_skip_session_and_open_state() {
        assert!(should_auto_popup("3.1.0", None, None, false));
        assert!(!should_auto_popup("3.1.0", Some("v3.1.0"), None, false));
        assert!(!should_auto_popup("3.1.0", None, Some("3.1.0"), false));
        assert!(!should_auto_popup("3.1.0", None, None, true));
        assert!(!should_auto_popup("", None, None, false));
        assert!(should_auto_popup("3.2.0", Some("3.1.0"), Some("3.1.0"), false));
    }

    #[test]
    fn loopback_check_update_fetch_and_parse_works() {
        let body = json!({
            "ok": true,
            "has_update": true,
            "in_app_supported": true,
            "current_version": "3.0.0",
            "latest_version": "3.1.0",
            "release_title": "v3.1.0 性能与升级体验优化",
            "release_notes": "新增应用内升级弹窗",
            "exe_asset_name": "XiaoyuToolbox-OSS.exe",
            "exe_download_url": "https://github.com/TerryYu12/XY-Toolbox-OSS/releases/download/v3.1.0/XiaoyuToolbox-OSS.exe",
            "exe_asset_size": 2048,
            "published_at": "2026-12-31T08:30:00Z"
        })
        .to_string();

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let body_srv = body.clone();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("GET /api/toolbox/check_update "));
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_srv.len(),
                body_srv
            )
            .unwrap();
        });

        let agent = settings::client(2);
        let (status, raw) = settings::get_json(&agent, port, "/api/toolbox/check_update").unwrap();
        assert_eq!(status, 200);
        let parsed = parse_update_response(&raw).unwrap();
        assert!(parsed.has_update && parsed.in_app_supported);
        assert_eq!(parsed.release_title, "v3.1.0 性能与升级体验优化");
        assert_eq!(parsed.release_notes, "新增应用内升级弹窗");
        assert!(parsed.asset_label.contains("2 KB"));
        handle.join().unwrap();
    }
}
