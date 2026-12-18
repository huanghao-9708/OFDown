//! Native completion actions run only in response to fresh manager events.
use crate::App;
use ofdown::{Job, Phase, Settings};
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
#[cfg(windows)]
use tray_icon::TrayIcon;
#[cfg(unix)]
pub type TrayIcon = ();
#[cfg(windows)]
use windows_sys::Win32::UI::Shell::{
    NIF_INFO, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};

pub fn reveal(target: &Path) -> Result<(), &'static str> {
    if target.is_dir() {
        return open_folder(target);
    }
    if !target.is_file() {
        return Err("文件已移走，点击保存位置可打开父目录");
    }
    #[cfg(target_os = "linux")]
    return open_folder(target.parent().ok_or("找不到保存目录")?);
    #[cfg(target_os = "macos")]
    return std::process::Command::new("/usr/bin/open")
        .arg("-R")
        .arg(target)
        .spawn()
        .map(|_| ())
        .map_err(|_| "无法打开 Finder");
    #[cfg(windows)]
    {
        let mut arg = std::ffi::OsString::from("/select,");
        arg.push(target);
        std::process::Command::new("explorer.exe")
            .arg(arg)
            .spawn()
            .map(|_| ())
            .map_err(|_| "无法打开资源管理器")
    }
}

pub fn open_folder(path: &Path) -> Result<(), &'static str> {
    if !path.is_absolute() || !path.is_dir() {
        return Err("保存目录不存在或不可访问");
    }
    #[cfg(windows)]
    let program = "explorer.exe";
    #[cfg(target_os = "macos")]
    let program = "/usr/bin/open";
    #[cfg(target_os = "linux")]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|_| "无法打开文件管理器")
}

#[cfg(any(windows, test))]
fn wide<const N: usize>(text: &str) -> [u16; N] {
    let mut data = [0; N];
    let mut i = 0;
    for c in text.chars() {
        if i + c.len_utf16() >= N {
            break;
        }
        i += c.encode_utf16(&mut data[i..]).len();
    }
    data
}

#[cfg(unix)]
fn notify(_: Option<&TrayIcon>, body: &str) -> bool {
    #[cfg(target_os = "linux")]
    let child = std::process::Command::new("notify-send")
        .args(["-a", "OFDown", "OFDown"])
        .arg(
            body.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;"),
        )
        .spawn();
    #[cfg(target_os = "macos")]
    let child = std::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            r#"display notification (item 1 of argv) with title "OFDown""#,
            "-e",
            "end run",
            body,
        ])
        .spawn();
    if let Ok(mut process) = child {
        std::thread::spawn(move || {
            let _ = process.wait();
        });
        true
    } else {
        false
    }
}

#[cfg(windows)]
fn notify(tray: Option<&TrayIcon>, body: &str) -> bool {
    let Some(tray) = tray else {
        return false;
    };
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: tray.window_handle(),
        uFlags: NIF_INFO,
        szInfoTitle: wide("OFDown"),
        szInfo: wide(body),
        dwInfoFlags: NIIF_INFO | NIIF_RESPECT_QUIET_TIME,
        ..Default::default()
    };
    // tray-icon uses an internal numeric ID on Windows. We own a single tray
    // window, with one icon. NIM_MODIFY can only update an existing (HWND, ID).
    (1..=8).any(|id| {
        data.uID = id;
        // SAFETY: the tray retains the HWND and the struct owns both C strings.
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 }
    })
}

#[derive(Default)]
struct Counts {
    done: usize,
    failed: usize,
    name: String,
}
impl Counts {
    fn description(&self) -> String {
        match (self.done, self.failed) {
            (1, 0) => format!("下载完成 · {}", self.name),
            (0, 1) => format!("需处理 · {}", self.name),
            (n, 0) => format!("{n} 个下载已完成"),
            (0, n) => format!("{n} 个下载需处理"),
            (n, m) => format!("{n} 个下载已完成，{m} 个需处理"),
        }
    }
}

#[derive(Default)]
pub struct Actions {
    timer: slint::Timer,
    counts: Rc<RefCell<Counts>>,
    last_file: Option<PathBuf>,
}

impl Actions {
    pub fn update(
        &mut self,
        ui: &App,
        tray: Option<&TrayIcon>,
        settings: &Settings,
        jobs: &[Job],
        finished: Option<&Job>,
    ) {
        if !settings.notify {
            self.timer.stop();
            *self.counts.borrow_mut() = Counts::default();
        }
        if !settings.reveal {
            self.last_file = None;
        }
        if let Some(job) = finished {
            if settings.reveal && job.phase == Phase::Done {
                self.last_file = Some(job.target());
            }
            let mut counts = self.counts.borrow_mut();
            counts.name.clone_from(&job.name);
            if job.phase == Phase::Done {
                counts.done += 1;
            } else {
                counts.failed += 1;
            }
            ui.set_info(counts.description().into());
            if settings.notify {
                if !self.timer.running() {
                    let tray = tray.cloned();
                    let weak = ui.as_weak();
                    let report = self.counts.clone();
                    self.timer.start(
                        slint::TimerMode::SingleShot,
                        Duration::from_millis(1500),
                        move || {
                            let body = std::mem::take(&mut *report.borrow_mut()).description();
                            #[cfg(feature = "smoke")]
                            if std::env::var_os("OFDOWN_SMOKE_DIR").is_some() {
                                return;
                            }
                            if !notify(tray.as_ref(), &body)
                                && let Some(ui) = weak.upgrade()
                            {
                                ui.set_info(format!("{body} · 系统通知不可用").into());
                            }
                        },
                    );
                }
            } else {
                *counts = Counts::default();
            }
        }
        // At most one Explorer window per drain of the active queue.
        if self.last_file.is_some()
            && !jobs
                .iter()
                .any(|j| j.phase.group() == 1 && j.phase != Phase::Scheduled)
            && let Some(path) = self.last_file.take()
            && let Err(err) = reveal(&path)
        {
            ui.set_info(err.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notifications_group_and_do_not_cut_surrogate_pairs() {
        let mut c = Counts {
            done: 1,
            failed: 0,
            name: "a.zip".into(),
        };
        assert_eq!(c.description(), "下载完成 · a.zip");
        c.failed += 2;
        assert_eq!(c.description(), "1 个下载已完成，2 个需处理");
        assert_eq!(wide::<3>("a🪟"), [97, 0, 0]);
        assert!(reveal(Path::new("")).is_err());
    }
}
