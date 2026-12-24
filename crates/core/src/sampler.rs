//! 采样器：每调用一次 `sample` 生成一个进程快照和一组系统级指标。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::apps::app_windows;
use crate::control::is_critical;
use crate::cpu::{CpuProbe, CpuSample};
use crate::diskio::rates;
use crate::etw::{DiskTrace, TraceState};
use crate::memory::{MemoryHardware, MemoryStatus, read_hardware, read_status};
use crate::nt::ProcessQuery;
use crate::snapshot::{Baseline, ProcessKey, ProcessSnapshot};
use crate::system::{CpuTimes, DiskCounters, SystemMetrics, cpu_times};

/// 进程承载的服务（#85）的枚举间隔：服务的启停远慢于采样，每个采样间隔都枚举没有必要。
pub const SERVICE_HOSTS_TTL: std::time::Duration = std::time::Duration::from_secs(5);

/// 首次读出物理磁盘和 GPU 的差值前，给计数器留出的累积时间。
const PERFORMANCE_WARMUP: Duration = Duration::from_millis(150);

/// 一次采样的范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// 系统指标 + 进程快照。
    Full,
    /// 只采系统级指标（CPU、内存、磁盘、网络、逐核），跳过进程枚举与窗口枚举：窗口不可见但要保持曲线连续时使用。
    /// 线程数、句柄数与压缩内存沿用最近一次完整采样的值。
    Metrics,
}

/// 进程磁盘速率的来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiskSource {
    /// 进程全部 I/O 字节数的差值（含管道、网络等非磁盘 I/O），偏高。
    #[default]
    Approximate,
    /// ETW 磁盘事件按发起进程累计，与原生任务管理器同源。
    Etw,
}

pub struct Sample {
    pub gpus: Vec<crate::Gpu>,
    /// 仅在请求显存明细且进行完整采样时返回。
    pub gpu_memory: Option<crate::GpuMemorySample>,
    /// 卡片曲线读数，按稳定实例 id 关联；None 表示尚无有效基线。
    pub readings: Vec<(String, Option<f64>)>,
    pub networks: Vec<crate::NetworkAdapter>,
    pub disks: Vec<crate::PhysicalDisk>,
    /// `Scope::Metrics` 采样或进程枚举失败时为空，此时 [`Sample::processes_fresh`] 为假，调用方应保留上一份快照。
    pub snapshot: ProcessSnapshot,
    /// 本次采样是否带有新的进程快照。
    pub processes_fresh: bool,
    pub system: SystemMetrics,
    /// 应用进程的 PID（见 [`crate::apps`]）；未开启 [`Sampler::track_apps`] 时为 `None`。
    pub app_pids: Option<HashSet<u32>>,
    /// 应用进程的主窗口句柄（`HWND` 裸值，与 `app_pids` 同时出现，键相同；见 [`crate::app_windows`]）。
    pub app_windows: Option<HashMap<u32, isize>>,
    pub cpu: CpuSample,
    /// 内存详情（组成、提交、内核池）。
    pub memory: MemoryStatus,
    /// 内存硬件信息（SMBIOS），只在读取完成的那次采样里出现一次。
    pub memory_hardware: Option<MemoryHardware>,
    /// 本次 `snapshot` 里 `disk_rate` 的来源。
    pub disk_source: DiskSource,
    /// 本次快照的峰值进程下标，GPU 的下标另存于每块显卡。只采系统指标时均为空。
    pub peaks: crate::Peaks,
}

/// 提前打开失败时仍保留常规采样的那次机会。没有 GPU 的机器不反复尝试。
#[derive(Default)]
enum GpuCounter {
    #[default]
    Pending,
    RetryAt(Instant),
    Ready(crate::gpu::GpuProbe),
    Unavailable,
}

impl GpuCounter {
    fn open_if_due(
        &mut self,
        now: Instant,
        retry_at: Option<Instant>,
        open: impl FnOnce() -> Option<crate::gpu::GpuProbe>,
    ) {
        let fallback = match self {
            Self::Pending => retry_at,
            Self::RetryAt(at) if now >= *at => None,
            _ => return,
        };
        *self = match open() {
            Some(probe) => Self::Ready(probe),
            None => fallback.map_or(Self::Unavailable, Self::RetryAt),
        };
    }
}

#[derive(Default)]
pub struct Sampler {
    gpu: GpuCounter,
    gpu_memory: Option<crate::gpu::MemoryProbe>,
    physical: Option<crate::disks::PhysicalCounters>,
    performance_ready_at: Option<Instant>,
    query: ProcessQuery,
    baseline: Baseline,
    cpu: CpuTimes,
    net: crate::network::NetworkProbe,
    last: Option<Instant>,
    /// 上一次进程快照的时间与当时的整机 CPU 总时间：进程占用率按两次快照之间的差计算，
    /// 中间夹着若干次只采系统指标的采样也不影响。
    last_processes: Option<Instant>,
    processes_cpu_total: u64,
    disk: Option<DiskCounters>,
    disk_tried: bool,
    hardware_tried: bool,
    critical: HashMap<ProcessKey, bool>,
    track_apps: bool,
    track_gpu_processes: bool,
    track_active_gpus: bool,
    track_eco_mode: bool,
    track_service_hosts: bool,
    /// 最近一次服务枚举的时间与结果（#85）；只在 `track_service_hosts` 开启时使用，隔 `SERVICE_HOSTS_TTL` 刷新一次。
    service_hosts: Option<(Instant, crate::services::HostMap)>,
    cpu_probe: CpuProbe,
    etw: Option<DiskTrace>,
    etw_tried: bool,
    /// 上一次采样时 ETW 已在运行：此时累计窗口与采样间隔一致，数据可用。
    etw_ready: bool,
    /// 是否启用 ETW 磁盘事件（设置项 `accurate_disk_io`，默认关闭）。关闭时完全不碰 ETW。
    accurate_disk: bool,
}

impl Sampler {
    /// 开启后每次采样都枚举窗口，找出应用进程（仅分组视图需要）。
    pub fn track_apps(&mut self, on: bool) {
        self.track_apps = on;
    }

    /// 开启后每次完整采样都按 PID 聚合进程级 GPU 占用（填入 `Process::gpu_usage`）。
    /// 关闭时不计算跨卡最大值，`gpu_usage` 恒为 `None`，各卡曲线仍记录峰值进程。
    pub fn track_gpu_processes(&mut self, on: bool) {
        self.track_gpu_processes = on;
    }

    /// 仅在“正使用的 GPU”列可见时记录各进程的活跃显卡，与百分比列独立。
    pub fn track_active_gpus(&mut self, on: bool) {
        self.track_active_gpus = on;
    }

    /// 关闭时立即释放额外查询。开启后直到下一次完整快照才创建计数器。
    pub fn track_gpu_memory(&mut self, request: Option<crate::GpuMemoryRequest>) {
        self.gpu_memory = request.map(crate::gpu::MemoryProbe::new);
    }

    pub fn retry_gpu_memory(&mut self) {
        if let Some(probe) = &mut self.gpu_memory { probe.retry_failed(); }
    }

    /// 开启后每次完整采样都按进程读取效率模式状态（填入 `Process::eco_mode`，#68）。
    /// 仅在进程列表显示了“效率模式”列时开启；关闭时不打开任何进程，`eco_mode` 恒为 `None`。
    pub fn track_eco_mode(&mut self, on: bool) {
        self.track_eco_mode = on;
    }

    /// 开启后每次完整采样都把进程承载的服务名填入 `Process::services`（#85）。
    /// 仅在进程列表显示了“服务”列时开启；服务枚举带节流缓存（见 `SERVICE_HOSTS_TTL`），关闭时不枚举、缓存清空。
    pub fn track_service_hosts(&mut self, on: bool) {
        self.track_service_hosts = on;
        if !on {
            self.service_hosts = None;
        }
    }

    /// 开关 ETW 磁盘事件（默认关闭，且需要管理员权限，见 ADR-0004）。运行中可随时切换：
    /// 开启后在下一次（非首次）采样时启动会话，关闭后立即停止会话并恢复近似速率。
    pub fn set_accurate_disk(&mut self, on: bool) {
        if on && !self.accurate_disk {
            // 重新开启时允许再试一次（例如上次因为未提权或启动失败而放弃）。
            self.etw_tried = false;
        }
        self.accurate_disk = on;
        if !on {
            // 立即停止会话：窗口不可见或暂停时没有采样，不能等下次 sample()；
            // 同时清掉就绪标记，下次开启的新会话从头算“半截窗口”。
            self.etw = None;
            self.etw_ready = false;
        }
    }

    pub fn sample(&mut self) -> Sample {
        self.sample_scope(Scope::Full)
    }

    pub fn sample_scope(&mut self, scope: Scope) -> Sample {
        self.sample_with(scope, ProcessQuery::query)
    }

    fn open_performance_counters(&mut self, now: Instant, retry_at: Option<Instant>) {
        if self.physical.is_none() {
            self.physical = crate::disks::PhysicalCounters::open();
        }
        self.gpu.open_if_due(now, retry_at, crate::gpu::GpuProbe::open);
    }

    /// 直接打开性能页时，首份快照发出后立即建立物理磁盘和 GPU 的基线。
    /// 提前打开 GPU 失败时，至少等到原定的采样间隔过去再重试。
    pub fn prime_performance_counters(&mut self, interval: Duration) {
        let now = Instant::now();
        self.open_performance_counters(now, Some(now + interval));
        if let Some(probe) = &mut self.physical {
            probe.sample();
        }
        if let GpuCounter::Ready(probe) = &mut self.gpu {
            probe.sample(&mut [], false, false);
        }
        self.performance_ready_at = Some(Instant::now() + PERFORMANCE_WARMUP);
    }

    /// 首次补采的最早时刻。此期间仍可手动刷新其他指标，不重置正在累积的基线。
    pub fn performance_ready_at(&self) -> Option<Instant> {
        self.performance_ready_at
    }

    fn sample_with(
        &mut self,
        scope: Scope,
        query: impl FnOnce(&mut ProcessQuery) -> windows::core::Result<Vec<crate::nt::RawProcess>>,
    ) -> Sample {
        let now = Instant::now();
        let elapsed = self
            .last
            .map_or(0.0, |t| now.duration_since(t).as_secs_f64());
        self.last = Some(now);

        let cpu = cpu_times();
        let first = self.cpu.total == 0;
        let total_delta = if first {
            0
        } else {
            cpu.total.saturating_sub(self.cpu.total)
        };
        let idle_delta = cpu.idle.saturating_sub(self.cpu.idle);
        self.cpu = cpu;
        let cpu_usage = if total_delta > 0 {
            (100.0 * (1.0 - idle_delta as f64 / total_delta as f64)).clamp(0.0, 100.0) as f32
        } else {
            0.0
        };

        // 枚举失败时沿用上一份列表和进程基线，不能把失败当成所有进程同时退出。
        let raw = match scope {
            Scope::Full => query(&mut self.query).ok(),
            Scope::Metrics => None,
        };
        let full = raw.is_some();
        let mut snapshot = if let Some(raw) = raw {
            // 进程基线与系统基线分开：上一次进程快照之后可能已有多次只采指标的采样。
            let proc_elapsed = self
                .last_processes
                .map_or(0.0, |t| now.duration_since(t).as_secs_f64());
            let proc_total_delta = if self.last_processes.is_some() {
                cpu.total.saturating_sub(self.processes_cpu_total)
            } else {
                0
            };
            self.last_processes = Some(now);
            self.processes_cpu_total = cpu.total;
            let mut seen = HashMap::with_capacity(raw.len());
            let cache = &mut self.critical;
            let snapshot = self
                .baseline
                .advance(raw, proc_total_delta, proc_elapsed, &mut |r| {
                    let key = ProcessKey {
                        pid: r.pid,
                        create_time: r.create_time,
                    };
                    let c = *cache.entry(key).or_insert_with(|| is_critical(r));
                    seen.insert(key, c);
                    c
                });
            // 只保留仍在运行的进程，避免缓存无限增长。
            self.critical = seen;
            snapshot
        } else {
            ProcessSnapshot::default()
        };

        let disk_source = self.apply_etw_disk(first, &mut snapshot, elapsed);

        let cpu_detail = self.cpu_probe.sample(first, self.query.totals);

        // 内存只读一次，SystemMetrics 与 MemoryStatus 共用同一份数据。
        let memory_status = read_status(self.query.compressed_working_set);
        let (memory_used, memory_total) = (memory_status.in_use(), memory_status.total);
        // SMBIOS 解析稍慢，放在首次采样之后，避免拖慢第一个快照。
        let memory_hardware =
            (!first && !std::mem::replace(&mut self.hardware_tried, true)).then(read_hardware);

        // PDH 初始化稍慢，放在首次采样之后，避免拖慢第一个快照。
        let (disk_active, disk_read, disk_write) = match &mut self.disk {
            Some(d) => d.read(),
            None => {
                if !first && !self.disk_tried {
                    self.disk_tried = true;
                    self.disk = DiskCounters::open();
                }
                (0.0, 0.0, 0.0)
            }
        };

        let ready = self.performance_ready_at.is_none_or(|at| now >= at);
        if ready {
            self.performance_ready_at = None;
            if !first {
                self.open_performance_counters(now, None);
            }
        }
        let disks = self
            .physical
            .as_mut()
            .filter(|_| ready)
            .map(|p| p.sample())
            .unwrap_or_default();
        // 完整采样复用同一份 PDH 读数选出各卡峰值进程，并按需填充进程列。
        let gpus = match &mut self.gpu {
            GpuCounter::Ready(probe) if ready => probe.sample(
                &mut snapshot.processes, self.track_gpu_processes, self.track_active_gpus,
            ),
            _ => Vec::new(),
        };
        let gpu_memory = self.gpu_memory.as_mut()
            .filter(|_| scope == Scope::Full)
            .map(|probe| probe.sample(full.then_some(&snapshot.processes)));
        if full && self.track_eco_mode {
            crate::procctl::apply_eco_modes(&mut snapshot.processes);
        }
        if full && self.track_service_hosts {
            self.apply_service_hosts(&mut snapshot.processes, now);
        }
        let networks = self.net.sample();
        // 汇总保持物理网卡口径，虚拟隧道与承载它的物理网卡不能重复累加。
        let net_recv = networks.iter().filter(|n| n.hardware).filter_map(|n| n.recv).sum();
        let net_send = networks.iter().filter(|n| n.hardware).filter_map(|n| n.send).sum();

        let app_windows = (full && self.track_apps).then(app_windows);
        let app_pids = app_windows.as_ref().map(|w| w.keys().copied().collect::<HashSet<u32>>());

        let mut readings = vec![
            ("cpu".into(), Some(cpu_usage as f64)),
            ("memory".into(), Some(memory_used as f64)),
        ];
        readings.extend(disks.iter().map(|d| (format!("disk:{}", d.number), d.active.map(f64::from))));
        readings.extend(networks.iter().map(|n| (n.id.clone(), n.recv.zip(n.send).map(|(r,s)| r+s))));
        readings.extend(gpus.iter().map(|g| (g.id.clone(), g.usage)));
        // 磁盘速率此时已是最终口径（含 ETW 覆盖）；单次扫描，不排序、不分配。
        let peaks = snapshot.peaks();
        Sample {
            peaks,
            gpus,
            gpu_memory,
            readings,
            networks,
            disks,
            snapshot,
            processes_fresh: full,
            app_pids,
            app_windows,
            system: SystemMetrics {
                cpu_usage,
                memory_used,
                memory_total,
                disk_active,
                disk_read,
                disk_write,
                net_recv,
                net_send,
            },
            cpu: cpu_detail,
            memory: memory_status,
            memory_hardware,
            disk_source,
        }
    }

    /// 有 ETW 会话时用按进程归属的磁盘字节数覆盖近似速率。会话在首次采样之后才启动，
    /// 并且需要管理员权限；未提权、启动中或失败时保持近似值。
    /// 把“PID → 服务名”填进进程：缓存超过 `SERVICE_HOSTS_TTL`（或还没有）才重新枚举，枚举失败沿用旧结果。
    fn apply_service_hosts(&mut self, processes: &mut [crate::Process], now: Instant) {
        let stale = self.service_hosts.as_ref().is_none_or(|(at, _)| now.duration_since(*at) >= SERVICE_HOSTS_TTL);
        if stale {
            let map = crate::services::hosted_services().ok();
            self.service_hosts = match (map, self.service_hosts.take()) {
                (Some(map), _) => Some((now, map)),
                // 失败：保留旧结果，但推迟到下一个周期再试，不在每次采样里反复枚举。
                (None, Some((_, old))) => Some((now, old)),
                (None, None) => Some((now, Default::default())),
            };
        }
        if let Some((_, map)) = &self.service_hosts {
            crate::services::apply_hosts(processes, map);
        }
    }

    fn apply_etw_disk(
        &mut self,
        first: bool,
        snapshot: &mut ProcessSnapshot,
        elapsed: f64,
    ) -> DiskSource {
        if !self.accurate_disk {
            // 关闭：丢弃会话（Drop 会停止它），其余什么也不做。
            self.etw = None;
            self.etw_ready = false;
            return DiskSource::Approximate;
        }
        if !first && !self.etw_tried {
            self.etw_tried = true;
            self.etw = DiskTrace::start().ok();
        }
        let Some(trace) = &self.etw else {
            return DiskSource::Approximate;
        };
        match trace.state() {
            TraceState::Starting => DiskSource::Approximate,
            TraceState::Failed(_) => {
                self.etw = None;
                self.etw_ready = false;
                DiskSource::Approximate
            }
            TraceState::Running => {
                let window = trace.take();
                // 刚就绪的这一次，累计窗口只有半截，丢弃；下一次起窗口与采样间隔一致。
                if !std::mem::replace(&mut self.etw_ready, true) {
                    return DiskSource::Approximate;
                }
                // 网络事件的 PID 直接来自负载，不受磁盘线程归属质量影响，先填。
                let net = rates(&window.net, elapsed);
                for p in &mut snapshot.processes {
                    p.net_rate = Some(net.get(&p.key.pid).copied().unwrap_or(0.0));
                }
                // 运行时校验：无法归属到发起线程的事件太多时，ETW 的按进程数据不可信，保持近似值。
                if !window.trustworthy() {
                    return DiskSource::Approximate;
                }
                let rate = rates(&window.bytes, elapsed);
                for p in &mut snapshot.processes {
                    p.disk_rate = rate.get(&p.key.pid).copied().unwrap_or(0.0);
                }
                DiskSource::Etw
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_gpu_failure_preserves_one_attempt_at_the_normal_interval() {
        let now = Instant::now();
        for interval in [500, 1000, 2000] {
            let retry_at = now + Duration::from_millis(interval);
            let mut gpu = GpuCounter::default();
            gpu.open_if_due(now, Some(retry_at), || None);
            assert!(matches!(gpu, GpuCounter::RetryAt(at) if at == retry_at));
            for at in [now + PERFORMANCE_WARMUP, retry_at - Duration::from_millis(1)] {
                gpu.open_if_due(at, None, || panic!("补采或手动刷新不能消耗常规重试"));
            }
            gpu.open_if_due(retry_at, None, || None);
            assert!(matches!(gpu, GpuCounter::Unavailable));
            gpu.open_if_due(retry_at + Duration::from_secs(10), None, || panic!("常规失败后不再重试"));
        }
    }

    #[test]
    fn normal_gpu_failure_does_not_retry() {
        let mut gpu = GpuCounter::default();
        let now = Instant::now();
        gpu.open_if_due(now, None, || None);
        assert!(matches!(gpu, GpuCounter::Unavailable));
        gpu.open_if_due(now + Duration::from_secs(1), None, || panic!("普通启动仍只尝试一次"));
    }

    #[test]
    fn early_refresh_keeps_pending_counters_until_the_deadline() {
        let mut s = Sampler::default();
        s.sample();
        // 用可控的截止时刻代替实际等待，不要求测试机有可用的 GPU。
        let deadline = Instant::now() + Duration::from_secs(60);
        s.performance_ready_at = Some(deadline);
        for scope in [Scope::Full, Scope::Metrics] {
            let sample = s.sample_scope(scope);
            assert_eq!(sample.processes_fresh, scope == Scope::Full);
            assert!(sample.gpus.is_empty() && sample.disks.is_empty());
            assert!(matches!(s.gpu, GpuCounter::Pending));
            assert_eq!(s.performance_ready_at(), Some(deadline));
        }
        s.performance_ready_at = Some(Instant::now());
        s.sample_scope(Scope::Metrics);
        assert_eq!(s.performance_ready_at(), None);
        assert!(!matches!(s.gpu, GpuCounter::Pending));
    }

    #[test]
    fn gpu_memory_requires_request_and_full_snapshot() {
        let mut s = Sampler::default();
        assert!(s.sample().gpu_memory.is_none());
        let request = crate::GpuMemoryRequest { id: "gpu:luid_test:0".into(), generation: 1 };
        s.track_gpu_memory(Some(request.clone()));
        assert!(s.sample_scope(Scope::Metrics).gpu_memory.is_none());
        let failed = s.sample_with(Scope::Full, |_| Err(windows::Win32::Foundation::E_FAIL.into()));
        let sample = failed.gpu_memory.unwrap();
        assert_eq!(sample.request, request);
        assert_eq!(sample.error, Some(crate::GpuMemoryError::NoSnapshot));
        assert!(sample.entries.is_empty());
        assert_eq!(s.sample().gpu_memory.unwrap().request, request);
        s.track_gpu_memory(None);
        assert!(s.gpu_memory.is_none());
        assert!(s.sample().gpu_memory.is_none());
    }

    #[test]
    fn failed_query_preserves_process_baseline_but_empty_success_replaces_it() {
        let mut s = Sampler::default();
        let first = s.sample();
        assert!(first.processes_fresh && !first.snapshot.processes.is_empty());
        let baseline = (s.last_processes, s.processes_cpu_total, s.critical.len());
        let failed = s.sample_with(Scope::Full, |_| Err(windows::Win32::Foundation::E_FAIL.into()));
        assert!(!failed.processes_fresh);
        assert_eq!((s.last_processes, s.processes_cpu_total, s.critical.len()), baseline);
        let empty = s.sample_with(Scope::Full, |_| Ok(Vec::new()));
        assert!(empty.processes_fresh && empty.snapshot.processes.is_empty());
        assert!(s.critical.is_empty());
    }

    /// 服务列（#85）：默认不枚举；开启后进程带上所承载的服务（RpcSs 的宿主进程必有），
    /// 缓存期内不重复枚举，关闭后清空缓存且进程不再带服务。
    #[test]
    fn service_hosts_are_filled_only_when_tracked_and_throttled() {
        let mut s = Sampler::default();
        assert!(s.sample().snapshot.processes.iter().all(|p| p.services.is_none()));
        assert!(s.service_hosts.is_none());
        s.track_service_hosts(true);
        let got = s.sample();
        assert!(got.snapshot.processes.iter().any(|p| p.services.as_ref().is_some_and(|v| v.iter().any(|n| n.eq_ignore_ascii_case("RpcSs")))));
        let first = s.service_hosts.as_ref().map(|(at, _)| *at).unwrap();
        s.sample();
        assert_eq!(s.service_hosts.as_ref().map(|(at, _)| *at), Some(first), "缓存期内不重新枚举");
        s.track_service_hosts(false);
        assert!(s.service_hosts.is_none());
        assert!(s.sample().snapshot.processes.iter().all(|p| p.services.is_none()));
    }

    /// 默认关闭：不创建任何 ETW 会话，来源恒为近似。
    #[test]
    fn etw_is_off_by_default() {
        let mut s = Sampler::default();
        for _ in 0..3 {
            assert_eq!(s.sample().disk_source, DiskSource::Approximate);
        }
        assert!(s.etw.is_none() && !s.etw_tried);
    }

    /// 开启后在非首次采样才尝试；未提权时放弃并保持近似，关闭后清空状态，再次开启允许重试。
    #[test]
    fn toggling_at_runtime_starts_and_drops_the_trace() {
        if crate::control::is_elevated() {
            return; // 提权环境会真的创建会话，交给验收脚本
        }
        let mut s = Sampler::default();
        s.set_accurate_disk(true);
        assert_eq!(s.sample().disk_source, DiskSource::Approximate);
        assert!(!s.etw_tried, "首次采样不启动会话");
        assert_eq!(s.sample().disk_source, DiskSource::Approximate);
        assert!(s.etw_tried && s.etw.is_none(), "未提权：放弃，不创建会话");
        s.set_accurate_disk(false);
        s.sample();
        s.set_accurate_disk(true);
        assert!(!s.etw_tried);
    }

    /// 关闭开关立即生效，不必等下一次采样；旧会话的就绪标记不会带到新会话。
    #[test]
    fn turning_off_drops_the_trace_without_sampling() {
        let mut s = Sampler::default();
        s.accurate_disk = true;
        s.etw_ready = true;
        s.etw_tried = true;
        s.set_accurate_disk(false);
        assert!(s.etw.is_none() && !s.etw_ready);
        // 关→开中间没有采样：重新开启后仍是未就绪状态。
        s.set_accurate_disk(true);
        assert!(!s.etw_ready && !s.etw_tried);
    }
}
