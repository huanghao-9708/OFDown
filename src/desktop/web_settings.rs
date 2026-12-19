//! 第八阶段桌面端 Web 管理设置页（嵌入全屏设置页面 modal == 3 && section == 14）：
//! 管理启用开关、监听绑定、强密码更新、HTTPS PEM 证书/私钥、防暴破/会话/白名单
//! 以及 CSRF/Clickjacking/Secure Cookie/Host/自定义 HTTP 头等策略。
use super::*;
use ofdown::{Command, WebOptions, WebStatus};

#[derive(Default)]
pub(super) struct Draft {
    saved_status: WebStatus,
    saving: bool,
    close_after_save: bool,
}

impl Draft {
    /// 同步后台推送的 Web 状态快照；仅当弹窗保存流程完成或出错时更新界面反馈。
    pub fn apply_snapshot(&mut self, ui: &App, status: &WebStatus, saved: bool, error: &str) {
        self.saved_status = status.clone();
        ui.set_web_has_password(status.has_password);
        self.sync_status_line(ui, status);

        if !(ui.get_modal() == 3 && ui.get_section() == 14) {
            return;
        }
        if self.saving && !error.is_empty() {
            self.saving = false;
            self.close_after_save = false;
            ui.set_busy(false);
            ui.set_web_notice(error.into());
        } else if self.saving && saved {
            self.saving = false;
            ui.set_busy(false);
            ui.set_web_password("".into());
            self.sync_status_line(ui, status);
            if self.close_after_save {
                self.close_after_save = false;
                ui.set_web_notice("".into());
                ui.set_modal(0);
                ui.set_info("Web 管理设置已加密保存".into());
            } else {
                ui.set_web_notice("Web 管理设置已加密保存".into());
            }
        }
    }

    pub fn open(&mut self, ui: &App) {
        self.saving = false;
        self.close_after_save = false;
        let status = self.saved_status.clone();
        let o = &status.options;
        ui.set_web_tab(0);
        ui.set_web_enabled(o.enabled);
        ui.set_web_bind_ip(o.bind_ip.clone().into());
        ui.set_web_port(o.port.to_string().into());
        ui.set_web_username(o.username.clone().into());
        ui.set_web_password("".into());
        ui.set_web_has_password(status.has_password);
        ui.set_web_https(o.https);
        ui.set_web_cert_path(
            o.cert_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
                .into(),
        );
        ui.set_web_key_path(
            o.key_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
                .into(),
        );
        ui.set_web_bypass_localhost(o.bypass_localhost);
        ui.set_web_bypass_subnet(o.bypass_subnet_auth);
        ui.set_web_whitelist(o.auth_subnet_whitelist.join("\n").into());
        ui.set_web_max_failures(o.ban_max_failures.to_string().into());
        ui.set_web_ban_minutes(o.ban_minutes.to_string().into());
        ui.set_web_session_minutes(o.session_timeout_minutes.to_string().into());
        ui.set_web_clickjacking(o.clickjacking_protection);
        ui.set_web_csrf(o.csrf_protection);
        ui.set_web_secure_cookie(o.secure_cookie);
        ui.set_web_host_validation(o.host_validation);
        ui.set_web_server_domains(o.server_domains.clone().into());
        ui.set_web_custom_headers_on(o.custom_headers_enabled);
        ui.set_web_custom_headers_text(o.custom_headers.join("\n").into());
        self.sync_status_line(ui, &status);
        ui.set_web_notice(
            if !status.error.is_empty() {
                status.error.clone()
            } else {
                String::new()
            }
            .into(),
        );
        ui.set_section(14);
        ui.set_modal(3);
    }

    pub fn action(&mut self, ui: &App, service: &Service, cmd: &str) -> bool {
        match cmd {
            "web-open" => {
                self.open(ui);
                true
            }
            "web-back" => {
                self.saving = false;
                self.close_after_save = false;
                ui.set_web_password("".into());
                ui.set_web_notice("".into());
                ui.set_modal(0);
                true
            }
            "web-browse-cert" => {
                if let Some(file) = rfd::FileDialog::new()
                    .add_filter("TLS PEM 证书", &["pem", "crt", "cer"])
                    .pick_file()
                {
                    ui.set_web_cert_path(file.to_string_lossy().as_ref().into());
                }
                true
            }
            "web-browse-key" => {
                if let Some(file) = rfd::FileDialog::new()
                    .add_filter("TLS PEM 私钥", &["pem", "key"])
                    .pick_file()
                {
                    ui.set_web_key_path(file.to_string_lossy().as_ref().into());
                }
                true
            }
            "web-save" | "web-save-close" => {
                match self.collect_from_ui(ui) {
                    Ok((options, new_password)) => {
                        self.saving = true;
                        self.close_after_save = cmd == "web-save-close";
                        ui.set_busy(true);
                        ui.set_web_notice("正在校验并应用 Web 管理设置…".into());
                        service.send(Command::SaveWeb {
                            options: Box::new(options),
                            new_password,
                        });
                    }
                    Err(err) => {
                        ui.set_web_notice(err.into());
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn sync_status_line(&self, ui: &App, status: &WebStatus) {
        let text = if status.listening {
            format!(
                "状态：运行中 · {}://{} · 活跃会话 {} · 封禁 IP {}",
                status.scheme, status.listen_addr, status.active_sessions, status.banned_clients
            )
        } else if status.options.enabled && !status.error.is_empty() {
            format!("状态：启动异常（{}）", status.error)
        } else if status.options.enabled {
            format!("状态：已启用但未监听（{}）", status.listen_addr)
        } else {
            format!(
                "状态：已停用 · 默认绑定 {}:{}",
                status.options.bind_ip, status.options.port
            )
        };
        ui.set_web_status_line(text.into());
    }

    fn collect_from_ui(&self, ui: &App) -> Result<(WebOptions, Option<String>), String> {
        let port = ui
            .get_web_port()
            .trim()
            .parse::<u16>()
            .map_err(|_| "Web 监听端口必须是 1–65535 整数")?;
        let ban_max_failures = ui
            .get_web_max_failures()
            .trim()
            .parse::<u16>()
            .map_err(|_| "连续失败封禁阈值必须是正整数")?;
        let ban_minutes = ui
            .get_web_ban_minutes()
            .trim()
            .parse::<u32>()
            .map_err(|_| "封禁时长（分钟）必须是正整数")?;
        let session_timeout_minutes = ui
            .get_web_session_minutes()
            .trim()
            .parse::<u32>()
            .map_err(|_| "会话超时（分钟）必须是正整数")?;

        let cert_raw = ui.get_web_cert_path().trim().to_string();
        let key_raw = ui.get_web_key_path().trim().to_string();
        let auth_subnet_whitelist: Vec<String> = ui
            .get_web_whitelist()
            .split([',', ';', '\n', '\r'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let custom_headers: Vec<String> = ui
            .get_web_custom_headers_text()
            .lines()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let raw_pw = ui.get_web_password().to_string();
        let new_password = if raw_pw.is_empty() {
            None
        } else {
            // 提交至后台前预检密码复杂度与长度边界
            let mut probe = ofdown::WebProfile::default();
            probe.set_password(&raw_pw)?;
            Some(raw_pw)
        };

        let opts = WebOptions {
            enabled: ui.get_web_enabled(),
            bind_ip: ui.get_web_bind_ip().trim().to_string(),
            port,
            https: ui.get_web_https(),
            cert_path: (!cert_raw.is_empty()).then(|| PathBuf::from(cert_raw)),
            key_path: (!key_raw.is_empty()).then(|| PathBuf::from(key_raw)),
            username: ui.get_web_username().trim().to_string(),
            bypass_localhost: ui.get_web_bypass_localhost(),
            bypass_subnet_auth: ui.get_web_bypass_subnet(),
            auth_subnet_whitelist,
            ban_max_failures,
            ban_minutes,
            session_timeout_minutes,
            clickjacking_protection: ui.get_web_clickjacking(),
            csrf_protection: ui.get_web_csrf(),
            secure_cookie: ui.get_web_secure_cookie(),
            host_validation: ui.get_web_host_validation(),
            server_domains: ui.get_web_server_domains().trim().to_string(),
            custom_headers_enabled: ui.get_web_custom_headers_on(),
            custom_headers,
        };
        let has_pw_after = self.saved_status.has_password || new_password.is_some();
        let normalized = opts.normalized(has_pw_after)?;
        Ok((normalized, new_password))
    }
}
