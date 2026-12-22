//! 桌面端第六阶段高级网络、加密代理凭据、连接预算、IP 过滤与脱敏诊断日志表单读写逻辑。
use super::*;
use ofdown::{
    BtProxyMode, LogOptions, LogRetainUnit, NetworkOptions, ProxyCredentials, local_interface_hints,
};

pub(super) fn load(ui: &App, root: &Path, view: &View) {
    let net = &view.settings.network;
    ui.set_http_proxy_auth(net.http_proxy_auth);
    ui.set_http_proxy_user(view.http_username.clone().into());
    ui.set_http_proxy_pass("".into());
    ui.set_http_proxy_has_pass(view.has_http_password);

    ui.set_bt_proxy_mode(match net.bt_proxy {
        BtProxyMode::Off => 0,
        BtProxyMode::Socks5 => 1,
        BtProxyMode::Socks5h => 2,
    });
    ui.set_bt_proxy_host(net.bt_proxy_host.clone().into());
    ui.set_bt_proxy_port(net.bt_proxy_port.to_string().into());
    ui.set_bt_proxy_auth(net.bt_proxy_auth);
    ui.set_bt_proxy_user(view.bt_username.clone().into());
    ui.set_bt_proxy_pass("".into());
    ui.set_bt_proxy_has_pass(view.has_bt_password);

    ui.set_bind_ip(net.bind_ip.clone().into());
    let hints = local_interface_hints();
    ui.set_bind_ip_hints(if hints.is_empty() {
        "".into()
    } else {
        format!("可用本机 IP：{}", hints.join(" · ")).into()
    });

    ui.set_bt_global_limit_on(net.bt_global_limit_enabled);
    ui.set_bt_global_limit(net.bt_global_limit.to_string().into());
    ui.set_bt_peer_limit_on(net.bt_peer_limit_enabled);
    ui.set_bt_peer_limit(net.bt_peer_limit.to_string().into());

    ui.set_ip_filter_on(net.ip_filter_enabled);
    ui.set_ip_filter_trackers(net.ip_filter_trackers);
    ui.set_ip_filter_path(
        net.ip_filter_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into(),
    );
    ui.set_blocked_ips(net.blocked_ips.join("\n").into());
    update_filter_info(ui, net.ip_filter_enabled, view.ip_filter_count);

    let log = &view.settings.logging;
    ui.set_log_enabled(log.enabled);
    let log_dir = log
        .folder
        .clone()
        .unwrap_or_else(|| ofdown::config::default_log_folder(root));
    ui.set_log_folder(log_dir.to_string_lossy().as_ref().into());
    ui.set_log_rotate_size(log.rotate_on_size);
    ui.set_log_max_kib(log.max_kib.to_string().into());
    ui.set_log_prune_old(log.prune_old);
    ui.set_log_retain_value(log.retain_value.to_string().into());
    ui.set_log_retain_unit(match log.retain_unit {
        LogRetainUnit::Days => 0,
        LogRetainUnit::Months => 1,
    });
}

pub(super) fn update_filter_info(ui: &App, enabled: bool, count: usize) {
    let text = if !enabled {
        "未启用".into()
    } else {
        format!("当前已加载 {count} 条规则")
    };
    ui.set_ip_filter_info(text.into());
}

pub(super) fn blocked_list(ui: &App) -> Vec<String> {
    ui.get_blocked_ips()
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

pub(super) fn read(
    ui: &App,
    root: &Path,
    view: &View,
    proxy: &str,
) -> ofdown::Result<(NetworkOptions, ProxyCredentials, LogOptions, bool, bool)> {
    let bt_proxy = match ui.get_bt_proxy_mode() {
        1 => BtProxyMode::Socks5,
        2 => BtProxyMode::Socks5h,
        _ => BtProxyMode::Off,
    };
    let bt_proxy_port = if bt_proxy == BtProxyMode::Off {
        ui.get_bt_proxy_port()
            .trim()
            .parse::<u16>()
            .unwrap_or(view.settings.network.bt_proxy_port)
    } else {
        ui.get_bt_proxy_port()
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| {
                ui.set_section(9);
                "BT 代理端口应在 1 至 65535 之间"
            })?
    };
    let bt_global_limit_enabled = ui.get_bt_global_limit_on();
    let bt_global_limit = if bt_global_limit_enabled {
        ui.get_bt_global_limit()
            .trim()
            .parse::<u16>()
            .map_err(|_| {
                ui.set_section(10);
                "BT 全局最大连接数需为整数（10–1000）"
            })?
    } else {
        ui.get_bt_global_limit()
            .trim()
            .parse::<u16>()
            .unwrap_or(view.settings.network.bt_global_limit)
    };
    let bt_peer_limit_enabled = ui.get_bt_peer_limit_on();
    let bt_peer_limit = if bt_peer_limit_enabled {
        ui.get_bt_peer_limit().trim().parse::<u16>().map_err(|_| {
            ui.set_section(10);
            "单个 BT 任务最大连接数需为整数（4–200）"
        })?
    } else {
        ui.get_bt_peer_limit()
            .trim()
            .parse::<u16>()
            .unwrap_or(view.settings.network.bt_peer_limit)
    };
    let ip_path = ui.get_ip_filter_path();
    let ip_filter_path = (!ip_path.trim().is_empty()).then(|| PathBuf::from(ip_path.trim()));
    let network = NetworkOptions {
        http_proxy_auth: ui.get_http_proxy_auth(),
        bt_proxy,
        bt_proxy_host: ui.get_bt_proxy_host().trim().into(),
        bt_proxy_port,
        bt_proxy_auth: ui.get_bt_proxy_auth(),
        bt_global_limit_enabled,
        bt_global_limit,
        bt_peer_limit_enabled,
        bt_peer_limit,
        ip_filter_enabled: ui.get_ip_filter_on(),
        ip_filter_path,
        ip_filter_trackers: ui.get_ip_filter_trackers(),
        blocked_ips: blocked_list(ui),
        bind_ip: ui.get_bind_ip().trim().into(),
    };
    let http_password = ui.get_http_proxy_pass().to_string();
    let bt_password = ui.get_bt_proxy_pass().to_string();
    let keep_http_password = view.has_http_password && http_password.is_empty();
    let keep_bt_password = view.has_bt_password && bt_password.is_empty();
    let credentials = ProxyCredentials {
        http_username: ui.get_http_proxy_user().trim().into(),
        http_password,
        bt_username: ui.get_bt_proxy_user().trim().into(),
        bt_password,
    };
    let mut validate_creds = credentials.clone();
    if keep_http_password {
        validate_creds.http_password = "<kept>".into();
    }
    if keep_bt_password {
        validate_creds.bt_password = "<kept>".into();
    }
    if let Err(err) = network.validate_with(&view.settings.network, &validate_creds, proxy) {
        if err.contains("HTTP") {
            ui.set_section(1);
        } else if err.contains("BT 代理") || err.contains("绑定") {
            ui.set_section(9);
        } else {
            ui.set_section(10);
        }
        return Err(err);
    }

    let log_enabled = ui.get_log_enabled();
    let log_rotate_size = ui.get_log_rotate_size();
    let log_prune_old = ui.get_log_prune_old();
    let max_kib = if log_enabled && log_rotate_size {
        ui.get_log_max_kib().trim().parse::<u32>().map_err(|_| {
            ui.set_section(11);
            "日志大小阈值需为整数（16–65536 KiB）"
        })?
    } else {
        ui.get_log_max_kib()
            .trim()
            .parse::<u32>()
            .unwrap_or(view.settings.logging.max_kib)
    };
    let retain_value = if log_enabled && log_prune_old {
        ui.get_log_retain_value()
            .trim()
            .parse::<u16>()
            .map_err(|_| {
                ui.set_section(11);
                "日志保留时长需为整数（1–365）"
            })?
    } else {
        ui.get_log_retain_value()
            .trim()
            .parse::<u16>()
            .unwrap_or(view.settings.logging.retain_value)
    };
    let log_dir = ui.get_log_folder();
    let logging = LogOptions {
        enabled: log_enabled,
        folder: ofdown::config::normalize_log_folder(root, log_dir.as_str()),
        rotate_on_size: log_rotate_size,
        max_kib,
        prune_old: log_prune_old,
        retain_value,
        retain_unit: match ui.get_log_retain_unit() {
            1 => LogRetainUnit::Months,
            _ => LogRetainUnit::Days,
        },
    };
    logging
        .validate_changes(&view.settings.logging)
        .inspect_err(|_| ui.set_section(11))?;
    Ok((
        network,
        credentials,
        logging,
        keep_http_password,
        keep_bt_password,
    ))
}
