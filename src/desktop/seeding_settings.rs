//! 桌面端第九阶段受控做种与上传设置的读写及严格参数校验。
use super::*;
use ofdown::{SeedingLimitAction, SeedingOptions};

pub(super) fn load(ui: &App, s: &SeedingOptions) {
    ui.set_seeding_enabled(s.enabled);
    ui.set_seeding_while_dl(s.allow_while_downloading);
    ui.set_seeding_after_finish(s.seed_after_finish);
    ui.set_seeding_upload_kib(s.global_upload_kib.to_string().into());
    ui.set_seeding_alt_upload_kib(s.alternate_upload_kib.to_string().into());
    ui.set_seeding_max_seeds(s.max_active_seeds.to_string().into());
    ui.set_seeding_slow_kib(s.upload_slow_kib.to_string().into());
    ui.set_seeding_ratio_on(s.ratio_limit_enabled);
    ui.set_seeding_ratio(format!("{:.2}", f64::from(s.ratio_limit_milli) / 1000.0).into());
    ui.set_seeding_duration_on(s.duration_limit_enabled);
    ui.set_seeding_duration_min(s.duration_limit_minutes.to_string().into());
    ui.set_seeding_limit_action(match s.limit_action {
        SeedingLimitAction::StopSeeding => 0,
        SeedingLimitAction::PauseSeeding => 1,
    });
    ui.set_seeding_prevent_sleep(s.prevent_sleep_while_seeding);
    ui.set_seeding_listen_on(s.listen_enabled);
    ui.set_seeding_listen_port(s.listen_port.to_string().into());
    ui.set_seeding_port_mode(if s.new_port_each_start {
        2
    } else if s.random_port {
        1
    } else {
        0
    });
}

fn parse_ratio_milli(raw: &str) -> ofdown::Result<u32> {
    let f = raw
        .trim()
        .parse::<f64>()
        .map_err(|_| "分享率上限请输入数字（例如 1.50）")?;
    if !f.is_finite() || !(0.10..=100.0).contains(&f) {
        return Err("分享率阈值必须在 0.10–100.00 倍之间".into());
    }
    Ok((f * 1000.0).round() as u32)
}

pub(super) fn read(ui: &App) -> ofdown::Result<SeedingOptions> {
    let fail = || {
        ui.set_section(12);
        "做种设置中存在无效数字，请检查输入"
    };
    let port_mode = ui.get_seeding_port_mode();
    let opts = SeedingOptions {
        enabled: ui.get_seeding_enabled(),
        allow_while_downloading: ui.get_seeding_while_dl(),
        seed_after_finish: ui.get_seeding_after_finish(),
        global_upload_kib: ui
            .get_seeding_upload_kib()
            .trim()
            .parse()
            .map_err(|_| fail())?,
        alternate_upload_kib: ui
            .get_seeding_alt_upload_kib()
            .trim()
            .parse()
            .map_err(|_| fail())?,
        max_active_seeds: ui
            .get_seeding_max_seeds()
            .trim()
            .parse()
            .map_err(|_| fail())?,
        upload_slow_kib: ui
            .get_seeding_slow_kib()
            .trim()
            .parse()
            .map_err(|_| fail())?,
        ratio_limit_enabled: ui.get_seeding_ratio_on(),
        ratio_limit_milli: parse_ratio_milli(&ui.get_seeding_ratio())
            .inspect_err(|_| ui.set_section(12))?,
        duration_limit_enabled: ui.get_seeding_duration_on(),
        duration_limit_minutes: ui
            .get_seeding_duration_min()
            .trim()
            .parse()
            .map_err(|_| fail())?,
        limit_action: match ui.get_seeding_limit_action() {
            1 => SeedingLimitAction::PauseSeeding,
            _ => SeedingLimitAction::StopSeeding,
        },
        prevent_sleep_while_seeding: ui.get_seeding_prevent_sleep(),
        listen_enabled: ui.get_seeding_listen_on(),
        listen_port: ui
            .get_seeding_listen_port()
            .trim()
            .parse()
            .map_err(|_| fail())?,
        random_port: port_mode == 1,
        new_port_each_start: port_mode == 2,
    };
    opts.validate().inspect_err(|_| ui.set_section(12))?;
    Ok(opts)
}

#[cfg(test)]
mod tests {
    use super::parse_ratio_milli;

    #[test]
    fn ratio_parser_accepts_bounds_and_rejects_nan() {
        assert_eq!(parse_ratio_milli("2.00").unwrap(), 2000);
        assert_eq!(parse_ratio_milli("0.10").unwrap(), 100);
        assert!(parse_ratio_milli("0.05").is_err());
        assert!(parse_ratio_milli("NaN").is_err());
    }
}
