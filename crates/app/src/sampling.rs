//! 采样线程：按采样间隔生成快照，交给界面线程。窗口不可见时默认停止采样；开启“后台继续采样”后只采系统指标；用户暂停时不采样。

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use tml_core::{Sample, Sampler, Scope};

use crate::details;
use crate::settings::{self, Settings};

pub enum Command {
    /// 立即补采一次（例如结束进程之后）。
    Wake,
    /// `None` 表示用户暂停。
    Interval(Option<Duration>),
    Visible(bool),
    /// 后台继续采样开关（窗口不可见时是否继续采系统指标）。
    Background(bool),
    /// 迷你模式（只显示系统指标，不需要进程快照）。
    Mini(bool),
    /// 是否每次采样都枚举窗口、找出应用进程（分组视图需要）。
    Apps(bool),
    /// 是否用 ETW 统计进程磁盘速率（设置项 `accurate_disk_io`；需要管理员权限）。
    AccurateDisk(bool),
    /// 是否按 PID 聚合进程级 GPU 占用（仅进程列表显示了 GPU 列时需要）。
    Gpu(bool),
    /// 是否记录进程当前有负载的显卡。
    ActiveGpus(bool),
    /// 仅为显存明细弹层读取所选显卡的进程显存。
    GpuMemory(Option<tml_core::GpuMemoryRequest>),
    /// 是否按进程读取效率模式状态（仅进程列表显示了“效率模式”列时需要，#68）。
    Eco(bool),
    /// 是否（节流地）枚举服务并按 PID 填入进程（仅进程列表显示了“服务”列时需要，#85）。
    Services(bool),
}

/// 当前应当怎样采样。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// 系统指标 + 进程快照。
    Full,
    /// 只采系统指标（迷你模式，或窗口不可见但开启了后台采样）。
    MetricsOnly,
    /// 不采样。
    Idle,
}

/// 可见性、是否迷你模式、后台采样开关、是否被用户暂停 → 采样策略。
/// `visible` 指当前模式的窗口（完整窗口或迷你窗口）是否可见。
pub fn plan(visible: bool, mini: bool, background: bool, paused: bool) -> Plan {
    match (paused, visible, mini, background) {
        (true, ..) => Plan::Idle,
        (false, true, false, _) => Plan::Full,
        (false, true, true, _) => Plan::MetricsOnly,
        (false, false, _, true) => Plan::MetricsOnly,
        (false, false, _, false) => Plan::Idle,
    }
}

struct Schedule {
    visible: bool,
    mini: bool,
    background: bool,
    interval: Option<Duration>,
}

impl Schedule {
    fn regular(&self) -> Plan {
        plan(self.visible, self.mini, self.background, self.interval.is_none())
    }

    fn due(&self, now: Instant, ready_at: Option<Instant>, forced: bool) -> Plan {
        // F5 等显式请求在暂停和预热期间也立即响应。未就绪的计数器由采样器保护。
        if forced && self.visible {
            return plan(true, self.mini, self.background, false);
        }
        if ready_at.is_some_and(|at| now < at) {
            return Plan::Idle;
        }
        self.regular()
    }

    fn wait(&self, now: Instant, ready_at: Option<Instant>) -> Option<Duration> {
        if self.regular() == Plan::Idle {
            return None;
        }
        // 进入迷你模式、切到后台和手动刷新都不改变首次自动补采的时刻。
        ready_at.map(|at| at.saturating_duration_since(now)).or(self.interval)
    }
}

#[derive(Clone)]
pub struct SamplerHandle {
    tx: Sender<Command>,
}

impl SamplerHandle {
    /// 离屏测试手动投递快照，并从接收端核对界面请求；不启动系统采样线程。
    #[cfg(all(test, feature = "renderer-software"))]
    pub fn test_channel() -> (Self, mpsc::Receiver<Command>) {
        let (tx, rx) = mpsc::channel();
        (Self { tx }, rx)
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }
}

/// 根据启动时的视图和可见列配置第一份快照。直接打开性能页时尽早补齐计数器读数。
/// `deliver` 在采样线程上调用，负责把快照投递到界面线程。
pub fn spawn(
    settings: &Settings,
    autostart: bool,
    deliver: impl Fn(Sample) + Send + 'static,
) -> SamplerHandle {
    let track_apps = settings.view == tml_core::ViewMode::Group;
    let track_gpu = details::needs_gpu(&settings.details);
    let track_active_gpus = details::needs_active_gpus(&settings.details);
    let track_eco = details::needs_eco(&settings.details);
    let track_services = details::needs_services(&settings.details) || settings.row_marks;
    let accurate_disk = settings.accurate_disk_io;
    let mut prime = settings.performance_start_interval(autostart);
    let mut schedule = Schedule {
        visible: true,
        mini: false,
        background: settings.background_sampling,
        interval: settings::sampling_interval(settings::DEFAULT_INTERVAL_INDEX),
    };
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("sampler".into())
        .spawn(move || {
            let mut sampler = Sampler::default();
            sampler.track_apps(track_apps);
            sampler.track_gpu_processes(track_gpu);
            sampler.track_active_gpus(track_active_gpus);
            sampler.track_eco_mode(track_eco);
            sampler.track_service_hosts(track_services);
            sampler.set_accurate_disk(accurate_disk);
            let mut forced = false;
            loop {
                match schedule.due(Instant::now(), sampler.performance_ready_at(), forced) {
                    Plan::Full => {
                        deliver(sampler.sample());
                        if let Some(interval) = prime.take() {
                            sampler.prime_performance_counters(interval);
                        }
                    }
                    Plan::MetricsOnly => deliver(sampler.sample_scope(Scope::Metrics)),
                    Plan::Idle => {}
                }
                forced = false;
                let cmd = match schedule.wait(Instant::now(), sampler.performance_ready_at()) {
                    Some(d) => match rx.recv_timeout(d) {
                        Ok(c) => c,
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => return,
                    },
                    None => match rx.recv() {
                        Ok(c) => c,
                        Err(_) => return,
                    },
                };
                match cmd {
                    Command::Wake => {
                        sampler.retry_gpu_memory();
                        forced = true;
                    }
                    Command::Interval(d) => schedule.interval = d,
                    Command::Visible(v) => schedule.visible = v,
                    Command::Background(on) => schedule.background = on,
                    Command::Mini(on) => schedule.mini = on,
                    Command::AccurateDisk(on) => sampler.set_accurate_disk(on),
                    Command::Gpu(on) => {
                        sampler.track_gpu_processes(on);
                        // 刚显示 GPU 列时立即补采一次（暂停时也一样），不必等下一个采样间隔。
                        forced = on;
                    }
                    Command::ActiveGpus(on) => {
                        sampler.track_active_gpus(on);
                        forced = on;
                    }
                    Command::GpuMemory(request) => {
                        // 与 F5 区分，打开弹层不打破用户暂停。
                        forced = request.is_some() && schedule.regular() == Plan::Full;
                        sampler.track_gpu_memory(request);
                    }
                    Command::Eco(on) => {
                        sampler.track_eco_mode(on);
                        // 刚显示“效率模式”列时立即补采一次，尽快有值。
                        forced = on;
                    }
                    Command::Services(on) => {
                        sampler.track_service_hosts(on);
                        // 刚显示“服务”列时立即补采一次，尽快有值。
                        forced = on;
                    }
                    Command::Apps(on) => {
                        sampler.track_apps(on);
                        // 暂停时也补采一次，让刚切换的视图有数据。
                        forced = on;
                    }
                }
            }
        })
        .expect("无法创建采样线程");
    SamplerHandle { tx }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_refresh_does_not_move_the_first_automatic_sample() {
        let now = Instant::now();
        let remaining = Duration::from_millis(135);
        let at = now + remaining;
        let mut schedule = Schedule {
            visible: true,
            mini: false,
            background: false,
            interval: Some(Duration::from_secs(1)),
        };
        assert_eq!(schedule.due(now, Some(at), false), Plan::Idle);
        assert_eq!(schedule.due(now, Some(at), true), Plan::Full);
        assert_eq!(schedule.wait(now, Some(at)), Some(remaining));
        schedule.interval = Some(Duration::from_secs(2));
        assert_eq!(schedule.wait(now, Some(at)), Some(remaining));
        assert_eq!(schedule.due(at, Some(at), false), Plan::Full);
        assert_eq!(schedule.wait(at, None), Some(Duration::from_secs(2)));
    }

    #[test]
    fn mini_and_background_sampling_respect_the_same_warmup() {
        let now = Instant::now();
        let remaining = Duration::from_millis(100);
        let at = now + remaining;
        for (visible, mini, background) in [(true, true, false), (false, false, true)] {
            let mut schedule = Schedule {
                visible, mini, background, interval: Some(Duration::from_millis(500)),
            };
            assert_eq!(schedule.due(now, Some(at), false), Plan::Idle);
            assert_eq!(schedule.wait(now, Some(at)), Some(remaining));
            assert_eq!(schedule.due(at, Some(at), false), Plan::MetricsOnly);
            schedule.interval = None;
            assert_eq!(schedule.due(at, Some(at), false), Plan::Idle);
            assert_eq!(schedule.wait(at, Some(at)), None);
            let manual = if visible { Plan::MetricsOnly } else { Plan::Idle };
            assert_eq!(schedule.due(now, Some(at), true), manual);
        }
    }

    #[test]
    fn hidden_window_waits_for_visibility_without_losing_the_deadline() {
        let now = Instant::now();
        let at = now + Duration::from_millis(100);
        let mut schedule = Schedule {
            visible: false,
            mini: false,
            background: false,
            interval: Some(Duration::from_secs(1)),
        };
        assert_eq!(schedule.wait(now, Some(at)), None);
        assert_eq!(schedule.due(at, Some(at), false), Plan::Idle);
        schedule.visible = true;
        assert_eq!(schedule.due(now, Some(at), false), Plan::Idle);
        assert_eq!(schedule.due(at, Some(at), false), Plan::Full);
        schedule.interval = None;
        assert_eq!(schedule.due(now, Some(at), true), Plan::Full);
        assert_eq!(schedule.wait(now, Some(at)), None);
    }

    #[test]
    fn visible_samples_fully_regardless_of_background() {
        assert_eq!(plan(true, false, false, false), Plan::Full);
        assert_eq!(plan(true, false, true, false), Plan::Full);
    }

    #[test]
    fn hidden_pauses_unless_background_is_on() {
        assert_eq!(plan(false, false, false, false), Plan::Idle);
        assert_eq!(plan(false, false, true, false), Plan::MetricsOnly);
    }

    #[test]
    fn user_pause_wins_over_everything() {
        for visible in [false, true] {
            for mini in [false, true] {
                for background in [false, true] {
                    assert_eq!(plan(visible, mini, background, true), Plan::Idle);
                }
            }
        }
    }

    #[test]
    fn mini_mode_samples_metrics_only() {
        assert_eq!(plan(true, true, false, false), Plan::MetricsOnly);
        // 迷你窗口隐藏到托盘时与完整窗口隐藏相同。
        assert_eq!(plan(false, true, false, false), Plan::Idle);
        assert_eq!(plan(false, true, true, false), Plan::MetricsOnly);
    }
}
