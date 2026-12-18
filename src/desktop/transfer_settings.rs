use super::*;
use ofdown::{QueueOptions, RateMode, RateOptions};

pub(super) fn load(ui: &App, prefs: &Settings) {
    let queue = prefs.queue;
    ui.set_bt_slots(queue.bt_jobs.to_string().into());
    ui.set_probe_slots(queue.magnet_probes.to_string().into());
    ui.set_yield_slow(queue.yield_slow);
    ui.set_slow_seconds(queue.slow_secs.to_string().into());
    ui.set_slow_kib(queue.slow_kib.to_string().into());
    let rate = prefs.rate_plan;
    ui.set_rate_mode(match rate.mode {
        RateMode::Normal => 0,
        RateMode::Alternate => 1,
        RateMode::Schedule => 2,
    });
    ui.set_alternate_kib(rate.alternate_kib.to_string().into());
    let time = |min: u16| format!("{:02}:{:02}", min / 60, min % 60).into();
    ui.set_rate_from(time(rate.from_minute));
    ui.set_rate_until(time(rate.until_minute));
}

pub(super) fn queue(ui: &App, prior: QueueOptions) -> ofdown::Result<QueueOptions> {
    let enabled = ui.get_yield_slow();
    let options = QueueOptions {
        bt_jobs: ui.get_bt_slots().trim().parse().unwrap_or(u8::MAX),
        magnet_probes: ui.get_probe_slots().trim().parse().unwrap_or(0),
        yield_slow: enabled,
        slow_secs: ui.get_slow_seconds().trim().parse().unwrap_or(if enabled {
            0
        } else {
            prior.slow_secs
        }),
        slow_kib: ui.get_slow_kib().trim().parse().unwrap_or(if enabled {
            u32::MAX
        } else {
            prior.slow_kib
        }),
    };
    options.validate().inspect_err(|_| ui.set_section(4))?;
    Ok(options)
}

pub(super) fn rate(ui: &App, prior: RateOptions) -> ofdown::Result<RateOptions> {
    use chrono::{NaiveTime, Timelike};
    let mode = match ui.get_rate_mode() {
        1 => RateMode::Alternate,
        2 => RateMode::Schedule,
        _ => RateMode::Normal,
    };
    let minute = |input: SharedString, previous| {
        NaiveTime::parse_from_str(input.trim(), "%H:%M")
            .ok()
            .map(|time| (time.hour() * 60 + time.minute()) as u16)
            .unwrap_or(if mode == RateMode::Schedule {
                u16::MAX
            } else {
                previous
            })
    };
    let plan = RateOptions {
        mode,
        alternate_kib: ui.get_alternate_kib().trim().parse().unwrap_or(u32::MAX),
        from_minute: minute(ui.get_rate_from(), prior.from_minute),
        until_minute: minute(ui.get_rate_until(), prior.until_minute),
    };
    plan.validate().inspect_err(|_| ui.set_section(5))?;
    Ok(plan)
}
