//! 第九阶段可选 BT 做种与上传配置模型：
//! 默认严格关闭文件分块上传（`enabled = false`），仅在全局及单个 BT 任务均获得明确授权后启用；
//! 提供常规/备用时段上传限速、活动做种上限、分享率/时长自动停种、防休眠及可选入站监听策略。
use crate::Result;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

/// 达到分享率或做种时长阈值后的收尾动作（均完全保留已交付成品文件）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeedingLimitAction {
    #[default]
    StopSeeding,
    PauseSeeding,
}

impl SeedingLimitAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::StopSeeding => "停止做种（保留已完成）",
            Self::PauseSeeding => "停顿做种等待手动继续",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SeedingOptions {
    /// 全局主动做种与上传总开关（默认关闭；为 false 时全面禁止上传与 BT 入站监听）
    pub enabled: bool,
    /// 允许明确授权上传的任务在下载过程中同时向节点提供已有分块
    pub allow_while_downloading: bool,
    /// 明确授权的任务下载校验并发布成品后，自动转入独立做种状态
    pub seed_after_finish: bool,
    /// 常规全局上传速度上限 KiB/s（0 = 不限速），对应 XD-05.01
    pub global_upload_kib: u32,
    /// 备用时段全局上传速度上限 KiB/s（跟随每日备用限速开关与时段），对应 XD-05.03
    pub alternate_upload_kib: u32,
    /// 最大同时活动做种任务数（1–10），对应 XD-06.09
    pub max_active_seeds: u8,
    /// 上传慢速判定参考阈值（KiB/s，0 = 使用引擎默认），对应 XD-06.13
    pub upload_slow_kib: u32,
    /// 达到分享率上限后停止上传（千分比整数，例如 2000 表示 2.00 倍），对应 XD-06.16..06.17
    pub ratio_limit_enabled: bool,
    pub ratio_limit_milli: u32,
    /// 达到累计做种时长阈值后停止上传（分钟），对应 XD-06.18..06.19
    pub duration_limit_enabled: bool,
    pub duration_limit_minutes: u32,
    /// 达到上限后的行为，对应 XD-06.20
    pub limit_action: SeedingLimitAction,
    /// 做种活动期间禁止系统自动睡眠（Windows 有效），对应 XD-01.22
    pub prevent_sleep_while_seeding: bool,
    /// 是否开放 BT 传入连接端口（启用 BT 代理时将强制忽略并关闭以防本机真实 IP 泄露）
    pub listen_enabled: bool,
    /// 固定 BT 传入监听端口（1024–65535），对应 XD-04.02
    pub listen_port: u16,
    /// 使用由系统分配的随机入站端口，对应 XD-04.03
    pub random_port: bool,
    /// 每次启动做种时重新随机分配端口（关闭时优先复用上次或设定端口），对应 XD-04.05
    pub new_port_each_start: bool,
}

impl Default for SeedingOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            allow_while_downloading: false,
            seed_after_finish: true,
            global_upload_kib: 0,
            alternate_upload_kib: 0,
            max_active_seeds: 2,
            upload_slow_kib: 0,
            ratio_limit_enabled: false,
            ratio_limit_milli: 2000,
            duration_limit_enabled: false,
            duration_limit_minutes: 1440,
            limit_action: SeedingLimitAction::StopSeeding,
            prevent_sleep_while_seeding: true,
            listen_enabled: false,
            listen_port: 6881,
            random_port: false,
            new_port_each_start: false,
        }
    }
}

impl SeedingOptions {
    pub fn validate(&self) -> Result<()> {
        if self.global_upload_kib > 1_048_576 || self.alternate_upload_kib > 1_048_576 {
            return Err("上传限速范围必须是 0–1048576 KiB/s".into());
        }
        if !(1..=10).contains(&self.max_active_seeds) {
            return Err("最大活动做种任务数必须在 1–10 之间".into());
        }
        if self.upload_slow_kib > 10_240 {
            return Err("上传慢速阈值范围必须是 0–10240 KiB/s".into());
        }
        if !(100..=100_000).contains(&self.ratio_limit_milli) {
            return Err("分享率阈值必须在 0.10–100.00 倍（即千分比 100–100000）之间".into());
        }
        if !(1..=525_600).contains(&self.duration_limit_minutes) {
            return Err("做种时长上限必须在 1–525600 分钟之间".into());
        }
        if !(1024..=65535).contains(&self.listen_port) {
            return Err("BT 入站监听端口必须在 1024–65535 之间".into());
        }
        Ok(())
    }

    /// 决定单次会话实际绑定的 BT 传入端口；默认关闭或启用 BT 代理时绝对返回 `None` 防泄露真实 IP。
    pub fn effective_listen_port(
        &self,
        proxied: bool,
        task_upload_allowed: bool,
        last_port: Option<u16>,
    ) -> Option<u16> {
        if proxied || !self.enabled || !task_upload_allowed || !self.listen_enabled {
            return None;
        }
        if self.new_port_each_start {
            return Some(0);
        }
        if self.random_port {
            return Some(last_port.filter(|&p| p >= 1024).unwrap_or(0));
        }
        Some(self.listen_port)
    }

    /// 按总上限与活跃上传任务数量均衡折算单会话 B/s 上限（供 `librqbit` `set_upload_bps`）。
    pub fn per_session_upload_bps(limit_kib: u32, active_uploaders: usize) -> Option<NonZeroU32> {
        if limit_kib == 0 {
            return None;
        }
        let slots = active_uploaders.max(1) as u64;
        let bytes_per_sec = u64::from(limit_kib) * 1024 / slots;
        let clamped = bytes_per_sec.clamp(4096, u64::from(u32::MAX)) as u32;
        NonZeroU32::new(clamped)
    }

    /// 采用整数乘法严格判定分享率达标（避免浮点舍入偏差），分母以有效任务大小计。
    pub fn ratio_reached(&self, uploaded: u64, downloaded_base: u64) -> bool {
        if !self.ratio_limit_enabled || downloaded_base == 0 {
            return false;
        }
        u128::from(uploaded) * 1000
            >= u128::from(downloaded_base) * u128::from(self.ratio_limit_milli)
    }

    pub fn duration_reached(&self, seeded_seconds: u64) -> bool {
        self.duration_limit_enabled && seeded_seconds >= u64::from(self.duration_limit_minutes) * 60
    }
}

/// 来自本机 CLI 或控制端对做种设置的读写操作。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum SeedingControl {
    Get,
    Save(Box<SeedingOptions>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_disables_all_uploads_and_proxy_blocks_incoming_listen() {
        let opts = SeedingOptions::default();
        assert!(!opts.enabled);
        assert!(opts.validate().is_ok());
        assert_eq!(opts.effective_listen_port(false, true, None), None);

        let active = SeedingOptions {
            enabled: true,
            listen_enabled: true,
            listen_port: 16881,
            ..Default::default()
        };
        assert_eq!(active.effective_listen_port(false, true, None), Some(16881));
        assert_eq!(active.effective_listen_port(false, false, None), None);
        // 启用 BT 代理必须强制关闭入站端口避免本机真实 IP 泄露
        assert_eq!(active.effective_listen_port(true, true, None), None);
    }

    #[test]
    fn ratio_duration_and_validation_work_without_float_drift() {
        let mut opts = SeedingOptions {
            ratio_limit_enabled: true,
            ratio_limit_milli: 1500,
            duration_limit_enabled: true,
            duration_limit_minutes: 2,
            ..Default::default()
        };
        assert!(!opts.ratio_reached(1499, 1000));
        assert!(opts.ratio_reached(1500, 1000));
        assert!(!opts.duration_reached(119));
        assert!(opts.duration_reached(120));

        opts.listen_port = 80;
        assert!(opts.validate().is_err());
        opts.listen_port = 6881;
        opts.max_active_seeds = 11;
        assert!(opts.validate().is_err());
    }
}
