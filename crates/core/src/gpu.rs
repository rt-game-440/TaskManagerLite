//! GPU PDH 采样。按物理引擎先跨进程求和，再取最忙引擎作为整卡利用率。
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use windows::core::PCWSTR;
use windows::Win32::System::Performance::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};

mod memory;
pub use memory::{GpuMemoryEntry, GpuMemoryError, GpuMemoryRequest, GpuMemorySample};
pub(crate) use memory::MemoryProbe;

#[derive(Clone, Debug, Default)]
pub struct Gpu {
    pub id: String,
    pub name: String,
    pub dedicated_total: u64,
    pub shared_total: u64,
    pub usage: Option<f64>,
    /// 本卡利用率最高的进程在同次采样 snapshot.processes 中的下标。
    pub peak_process: Option<usize>,
    pub dedicated: Option<f64>,
    pub shared: Option<f64>,
    pub engines: Vec<(String, f64)>,
}

/// 编号与型号来自同一份采样的性能页设备清单，保留旧快照时也不会串卡。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ActiveGpu {
    pub index: usize,
    pub name: Arc<str>,
}

// DXGI 是设备清单的来源；PDH 还可能包含软件渲染器等实例，不能直接拿来生成卡片。
fn adapters() -> Option<Vec<Gpu>> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut result = Vec::new();
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(i) else { break; };
            let Ok(desc) = adapter.GetDesc1() else { continue; };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 { continue; }
            let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            result.push(Gpu {
                id: format!("gpu:luid_0x{:08X}_0x{:08X}:0", desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart),
                name: String::from_utf16_lossy(&desc.Description[..end]),
                dedicated_total: desc.DedicatedVideoMemory as u64,
                shared_total: desc.SharedSystemMemory as u64,
                ..Default::default()
            });
        }
        Some(result)
    }
}

fn attach_readings(adapters: &[Gpu], readings: Vec<Gpu>) -> Vec<Gpu> {
    // 取交集：排除软件 PDH 实例，以及 DXGI 中没有活动 PDH 实例的重复/失效适配器。
    // 不能按名称去重，同型号的多张物理显卡应当各自显示。
    adapters.iter().filter_map(|adapter| {
        let mut g = readings.iter().find(|g| g.id == adapter.id).cloned()?;
        g.name = adapter.name.clone();
        g.dedicated_total = adapter.dedicated_total;
        g.shared_total = adapter.shared_total;
        Some(g)
    }).collect()
}

fn identity(name: &str) -> Option<(&str, &str)> {
    let name = name.get(name.find("luid_")?..)?;
    let (luid, rest) = name.split_once("_phys_")?;
    let end = rest.find('_').unwrap_or(rest.len());
    Some((luid, &rest[..end]))
}

/// 整卡和按需明细各持有一份查询，明细的启停不影响引擎的差分基线。
struct Query(PDH_HQUERY);
impl Drop for Query {
    fn drop(&mut self) { unsafe { PdhCloseQuery(self.0); } }
}

impl Query {
    fn open() -> Result<Self, u32> {
        let mut query = PDH_HQUERY::default();
        let status = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
        if status != 0 { return Err(status); }
        Ok(Self(query))
    }

    fn counter(&self, path: &str) -> Result<PDH_HCOUNTER, u32> {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let mut counter = PDH_HCOUNTER::default();
        let status = unsafe { PdhAddEnglishCounterW(self.0, PCWSTR(wide.as_ptr()), 0, &mut counter) };
        if status != 0 { return Err(status); }
        Ok(counter)
    }

    fn collect(&mut self) -> Result<(), u32> {
        let status = unsafe { PdhCollectQueryData(self.0) };
        if status != 0 { return Err(status); }
        Ok(())
    }
}

fn counter_rows(counter: PDH_HCOUNTER) -> Result<Vec<(String, f64)>, u32> {
    unsafe {
        let (mut bytes, mut count) = (0, 0);
        let status = PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, None);
        if status != PDH_MORE_DATA && status != 0 { return Err(status); }
        if bytes == 0 { return Ok(Vec::new()); }
        let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
        let status = PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, Some(buf.as_mut_ptr().cast()));
        if status != 0 { return Err(status); }
        let items = std::slice::from_raw_parts(buf.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(), count as usize);
        let rows: Vec<_> = items.iter().filter_map(|v| {
            if v.FmtValue.CStatus > 1 { return None; }
            let value = v.FmtValue.Anonymous.doubleValue;
            (value.is_finite() && value >= 0.0).then(|| v.szName.to_string().ok().map(|n| (n, value))).flatten()
        }).collect();
        if rows.is_empty() && !items.is_empty() {
            let code = items[0].FmtValue.CStatus;
            return Err(if code > 1 { code } else { PDH_INVALID_DATA });
        }
        Ok(rows)
    }
}

pub(crate) struct GpuProbe {
    query: Query,
    counters: [PDH_HCOUNTER; 3],
    ready: bool,
    adapters: Vec<Gpu>,
    refreshed: std::time::Instant,
}
unsafe impl Send for GpuProbe {}
impl GpuProbe {
    pub fn open() -> Option<Self> {
        let mut query = Query::open().ok()?;
        let counters = [
            query.counter(r"\GPU Engine(*)\Utilization Percentage").ok()?,
            query.counter(r"\GPU Adapter Memory(*)\Dedicated Usage").ok()?,
            query.counter(r"\GPU Adapter Memory(*)\Shared Usage").ok()?,
        ];
        let _ = query.collect();
        Some(Self { query, counters, ready: false, adapters: adapters().unwrap_or_default(),
            refreshed: std::time::Instant::now() })
    }
    /// 两个进程列按需共享同一次 GPU Engine 读取。只采系统指标时传空切片。
    pub fn sample(&mut self, processes: &mut [crate::Process], usage: bool, active: bool) -> Vec<Gpu> {
        if self.refreshed.elapsed().as_secs() >= 5 {
            if let Some(adapters) = adapters() { self.adapters = adapters; }
            self.refreshed = std::time::Instant::now();
        }
        if self.query.collect().is_err() { return vec![]; }
        let ready = std::mem::replace(&mut self.ready, true);
        let arrays = self.counters.map(|c| counter_rows(c).unwrap_or_default());
        let mut gpus = attach_readings(&self.adapters, aggregate(&arrays, ready));
        if ready && !processes.is_empty() {
            apply_process_readings(processes, &mut gpus, &arrays[0], usage, active);
        }
        gpus
    }
}

/// 复用每个进程在各引擎上的合计。只有进程列需要区分“空闲”和“不可用”。
fn apply_process_readings(
    processes: &mut [crate::Process], gpus: &mut [Gpu], rows: &[(String, f64)], usage: bool, active: bool,
) {
    let engines = engine_totals(rows, usage || active);
    if usage {
        apply_usage(processes, process_usage(&engines).as_ref());
    }
    let cards: HashMap<_, _> = gpus.iter().enumerate().filter_map(|(index, gpu)| {
        Some((gpu.id.strip_prefix("gpu:")?.split_once(':')?, index))
    }).collect();
    let mut by_card = HashMap::<(u32, usize), f64>::new();
    let mut available = false;
    for ((pid, engine), value) in engines {
        if value <= 0.0 && (!active || available) { continue; }
        let Some((device, engine)) = engine.split_once("_eng_") else { continue };
        let Some((number, kind)) = engine.split_once("_engtype_") else { continue };
        if number.parse::<u32>().is_err() || kind.is_empty() { continue; }
        let Some(&index) = identity(device).and_then(|key| cards.get(&key)) else { continue };
        available = true;
        if value > 0.0 {
            let slot = by_card.entry((pid, index)).or_default();
            *slot = slot.max(value.min(100.0));
        }
    }
    if active {
        for p in processes.iter_mut() {
            p.active_gpus = available.then(Vec::new);
        }
    }
    // 按快照顺序选峰值，排除已退出的 PID，并列保留先出现的进程。显卡顺序与性能页一致。
    for (index, gpu) in gpus.iter_mut().enumerate() {
        gpu.peak_process = None;
        if by_card.is_empty() { continue; }
        let mut highest = 0.0;
        let card = active.then(|| ActiveGpu { index, name: gpu.name.as_str().into() });
        for (i, p) in processes.iter_mut().enumerate() {
            let Some(&value) = by_card.get(&(p.key.pid, index)) else { continue };
            if value > highest {
                highest = value;
                gpu.peak_process = Some(i);
            }
            if let (Some(card), Some(list)) = (&card, &mut p.active_gpus) {
                list.push(card.clone());
            }
        }
    }
}

/// 各进程的 GPU 占用，百分比（0–100），键为 PID。只含当前有 GPU 引擎实例的进程；
/// 不在表里的进程没有任何 GPU 上下文，视为 0。
type ProcessUsage = HashMap<u32, f32>;

/// 从实例名 `pid_<PID>_luid_..._phys_..._eng_..._engtype_...` 取出 PID 和 PID 之后的引擎标识。
/// 名字不符合格式时返回 `None`（调用方忽略该实例，不报错）。
fn split_pid(name: &str) -> Option<(u32, &str)> {
    let (pid, engine) = name.strip_prefix("pid_")?.split_once('_')?;
    // PID 只接受纯数字：`parse` 会放过 "+5"。
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) { return None; }
    Some((pid.parse().ok()?, engine))
}

/// 把聚合结果写到快照的每个进程上。`usage` 为 `None`（计数器不可用或尚无有效基线）时保持 `None`（显示“—”）；
/// 否则不在表里的进程记为 0。
fn apply_usage(processes: &mut [crate::snapshot::Process], usage: Option<&ProcessUsage>) {
    for p in processes {
        p.gpu_usage = usage.map(|u| u.get(&p.key.pid).copied().unwrap_or(0.0));
    }
}

/// 同一进程在同一引擎的实例先相加。仅用于曲线时跳过大量空闲引擎。
fn engine_totals(rows: &[(String, f64)], include_idle: bool) -> HashMap<(u32, &str), f64> {
    let mut per_engine = HashMap::new();
    for (name, value) in rows {
        if !include_idle && *value == 0.0 { continue; }
        let Some((pid, engine)) = split_pid(name) else { continue; };
        *per_engine.entry((pid, engine)).or_default() += value;
    }
    per_engine
}

/// GPU 百分比列跨引擎、跨显卡取最大值，包括尚未匹配到硬件清单的实例。
fn process_usage(per_engine: &HashMap<(u32, &str), f64>) -> Option<ProcessUsage> {
    if per_engine.is_empty() { return None; }
    let mut usage = ProcessUsage::new();
    for (&(pid, _), &value) in per_engine {
        let value = value.clamp(0.0, 100.0) as f32;
        let slot = usage.entry(pid).or_insert(0.0);
        *slot = slot.max(value);
    }
    Some(usage)
}

fn aggregate(arrays: &[Vec<(String, f64)>], ready: bool) -> Vec<Gpu> {
    let mut gpus = BTreeMap::<String, Gpu>::new();
    let mut engines = BTreeMap::<(String, String, String), f64>::new();
    for (index, values) in arrays.iter().enumerate() {
        for (name, value) in values {
            let Some((luid, phys)) = identity(name) else { continue; };
            let id = format!("gpu:{luid}:{phys}");
            let gpu = gpus.entry(id.clone()).or_insert_with(|| Gpu { id: id.clone(), ..Default::default() });
            match index {
                0 if ready => {
                    let Some((_, engine)) = name.split_once("_eng_") else { continue; };
                    let Some((number, kind)) = engine.split_once("_engtype_") else { continue; };
                    *engines.entry((id, number.into(), kind.into())).or_default() += value;
                }
                1 => gpu.dedicated = Some(value + gpu.dedicated.unwrap_or(0.0)),
                2 => gpu.shared = Some(value + gpu.shared.unwrap_or(0.0)),
                _ => {}
            }
        }
    }
    for ((id, _, kind), value) in engines {
        let gpu = gpus.get_mut(&id).unwrap();
        let value = value.clamp(0.0, 100.0);
        gpu.usage = Some(gpu.usage.unwrap_or(0.0).max(value));
        if let Some(e) = gpu.engines.iter_mut().find(|e| e.0 == kind) { e.1 = e.1.max(value); }
        else { gpu.engines.push((kind, value)); }
    }
    gpus.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hardware_inventory_filters_extra_pdh_instances_and_preserves_capacity() {
        let adapters = vec![Gpu { id: "integrated".into(), name: "核显".into(), shared_total: 24 << 30, ..Default::default() },
            Gpu { id: "discrete".into(), name: "独显".into(), dedicated_total: 8 << 30, ..Default::default() },
            Gpu { id: "stale".into(), name: "独显".into(), ..Default::default() }];
        let readings = vec![Gpu { id: "software".into(), usage: Some(1.0), ..Default::default() },
            Gpu { id: "integrated".into(), ..Default::default() },
            Gpu { id: "discrete".into(), usage: Some(60.0), dedicated: Some(4e9), ..Default::default() }];
        let result = attach_readings(&adapters, readings);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].name, "核显");
        assert_eq!(result[0].shared_total, 24 << 30);
        assert_eq!(result[0].usage, None);
        assert_eq!(result[1].dedicated_total, 8 << 30);
        assert_eq!(result[1].usage, Some(60.0));
    }
    #[test]
    fn sums_processes_per_engine_but_does_not_sum_independent_engines() {
        let rows = vec![
            ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D".into(), 40.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_0_engtype_3D".into(), 30.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_1_engtype_Copy".into(), 60.0),
            ("pid_2_luid_0x0_0x2_phys_0_eng_0_engtype_3D".into(), 20.0),
        ];
        let gpus = aggregate(&[rows.clone()], true);
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].usage, Some(70.0));
        assert_eq!(gpus[1].usage, Some(20.0));
        assert_eq!(aggregate(&[rows], false)[0].usage, None);
    }

    fn rows(items: &[(&str, f64)]) -> Vec<(String, f64)> {
        items.iter().map(|&(n, v)| (n.to_string(), v)).collect()
    }

    fn column_usage(rows: &[(String, f64)]) -> Option<ProcessUsage> {
        process_usage(&engine_totals(rows, true))
    }

    #[test]
    fn splits_pid_from_instance_name() {
        assert_eq!(split_pid("pid_1234_luid_0x0_0x1_phys_0_eng_0_engtype_3D"), Some((1234, "luid_0x0_0x1_phys_0_eng_0_engtype_3D")));
        assert_eq!(split_pid("pid_0_luid_x"), Some((0, "luid_x")));
    }

    #[test]
    fn malformed_instance_names_are_ignored_without_panic() {
        for bad in ["", "pid_", "pid_12", "pid__luid", "pid_x_luid_1", "pid_-5_luid", "pid_+5_luid", "pid_99999999999_luid_1",
            "luid_0x0_0x1_phys_0", "_total", "pid_1_", "中文实例名", "pid_中_luid"] {
            // 只要求不 panic；能解析出来的（如 "pid_1_"）PID 也必须是合法数字。
            if let Some((pid, _)) = split_pid(bad) { assert!(pid == 1, "{bad}"); }
        }
        assert_eq!(split_pid("pid_12"), None);
        assert_eq!(split_pid("pid_+5_luid"), None);
        assert_eq!(split_pid("pid_99999999999_luid_1"), None);
        // 全是坏名字：当作计数器不可用。
        assert_eq!(column_usage(&rows(&[("garbage", 5.0), ("pid_x_luid", 5.0)])), None);
    }

    #[test]
    fn process_takes_max_over_engines_and_gpus() {
        let usage = column_usage(&rows(&[
            ("pid_7_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 30.0),
            ("pid_7_luid_0x0_0x1_phys_0_eng_1_engtype_Copy", 55.0),
            ("pid_7_luid_0x0_0x2_phys_0_eng_0_engtype_3D", 80.0),
            ("pid_8_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 12.5),
            ("pid_9_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 0.0),
        ])).unwrap();
        // 不跨引擎相加：取最大值。
        assert_eq!(usage[&7], 80.0);
        assert_eq!(usage[&8], 12.5);
        assert_eq!(usage[&9], 0.0);
        assert_eq!(usage.len(), 3);
    }

    #[test]
    fn same_engine_instances_add_then_clamp() {
        // 同 PID、同引擎的重复实例相加；不同引擎不相加；结果限制在 100。
        let usage = column_usage(&rows(&[
            ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 60.0),
            ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 70.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 30.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_1_engtype_3D", 30.0),
            ("pid_3_luid_0x0_0x1_phys_0_eng_0_engtype_3D", -4.0),
        ])).unwrap();
        assert_eq!(usage[&1], 100.0);
        assert_eq!(usage[&2], 30.0);
        assert_eq!(usage[&3], 0.0);
    }

    #[test]
    fn no_rows_means_unavailable() {
        assert_eq!(column_usage(&[]), None);
    }

    fn process(pid: u32) -> crate::Process {
        use crate::snapshot::{Process, ProcessKey};
        Process {
            key: ProcessKey { pid, create_time: 1 }, parent_pid: 0, name: "p".into(), cpu_usage: 0.0, private_working_set: 0,
            disk_rate: 0.0, gpu_usage: Some(99.0), active_gpus: None, net_rate: None, exited: false,
            eco_mode: None, services: None, critical: false, counters: Default::default(), info: None,
        }
    }

    #[test]
    fn gpu_memory_matches_device_and_process_without_engine_activity() {
        let mut processes = [process(7), process(8), process(9), process(10)];
        for p in &mut processes { p.gpu_usage = None; }
        processes[2].exited = true;
        let dedicated = rows(&[
            ("pid_7_luid_0x0_0xaa_phys_0", 100.0),
            ("pid_7_luid_0x0_0xbb_phys_0", 900.0),
            ("pid_7_luid_0x0_0xaa_phys_1", 800.0),
            ("pid_8_luid_0x0_0xaa_phys_0", 0.0),
            ("pid_9_luid_0x0_0xaa_phys_0", 500.0),
            ("pid_10_luid_0x0_0xaa_phys_0", 0.0),
            ("pid_11_luid_0x0_0xaa_phys_0", 500.0),
            ("invalid", 500.0),
        ]);
        let shared = rows(&[
            ("pid_7_luid_0x0_0xaa_phys_0", 50.0),
            ("pid_8_luid_0x0_0xaa_phys_0", 75.0),
            ("pid_10_luid_0x0_0xaa_phys_0", 0.0),
        ]);
        let mut entries = Vec::new();
        assert_eq!(memory::aggregate("gpu:luid_0x0_0xAA:0", &processes, Ok(dedicated.clone()), Ok(shared), &mut entries), None);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].total(), Some(150));
        assert_eq!(entries[1].dedicated, Some(0));
        assert_eq!(entries[1].total(), Some(75));
        processes[0].key.create_time += 1;
        entries.clear();
        let error = memory::aggregate("gpu:luid_0x0_0xbb:0", &processes, Ok(dedicated), Err(123), &mut entries);
        assert_eq!(error, Some(GpuMemoryError::Counters { dedicated: None, shared: Some(123) }));
        assert_eq!(entries, [GpuMemoryEntry { key: processes[0].key, dedicated: Some(900), shared: None }]);
        assert_eq!(entries[0].total(), None);
    }

    #[test]
    fn gpu_memory_distinguishes_idle_and_missing_counters() {
        let id = "gpu:luid_a:0";
        let p = [process(1)];
        let idle = rows(&[("pid_1_luid_a_phys_0", 0.0)]);
        let mut entries = Vec::new();
        assert_eq!(memory::aggregate(id, &p, Ok(idle.clone()), Ok(idle), &mut entries), None);
        assert_eq!(memory::aggregate(id, &p, Ok(vec![]), Ok(vec![]), &mut entries), Some(GpuMemoryError::NoReadings));
        assert!(memory::aggregate(id, &p, Err(8), Err(9), &mut entries).is_some());
        assert!(entries.is_empty());
    }

    #[test]
    fn active_gpus_follow_hardware_order_and_current_engine_activity() {
        let mut gpus = [2, 1].map(|id| Gpu {
            id: format!("gpu:luid_0x0_0x{id}:0"), name: "同型号".into(), ..Default::default()
        });
        let mut procs = [process(7), process(8), process(9)];
        let input = rows(&[
            ("pid_7_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 2.0),
            ("pid_7_luid_0x0_0x2_phys_0_eng_1_engtype_Copy", 0.001),
            ("pid_7_luid_0x0_0x1_phys_0_eng_1_engtype_Copy", 8.0),
            ("pid_8_luid_0x0_0x2_phys_0_eng_0_engtype_3D", 0.0),
            ("pid_8_luid_0x0_0x3_phys_0_eng_0_engtype_3D", 1.0),
            ("pid_9_luid_0x0_0x1_phys_1_eng_0_engtype_3D", 3.0),
        ]);
        let card = |index| ActiveGpu { index, name: "同型号".into() };
        apply_process_readings(&mut procs, &mut gpus, &input, false, true);
        assert_eq!(procs[0].active_gpus, Some(vec![card(0), card(1)]));
        assert_eq!(procs[1].active_gpus, Some(vec![]));
        assert_eq!(procs[2].active_gpus, Some(vec![]));
        assert_eq!(procs[0].gpu_usage, Some(99.0));
        for (i, expected) in [(0, 1), (1, 0)] {
            apply_process_readings(&mut procs, &mut gpus, &input[i..=i], false, true);
            assert_eq!(procs[0].active_gpus, Some(vec![card(expected)]));
        }
        apply_process_readings(&mut procs, &mut gpus, &input[3..4], false, true);
        assert_eq!(procs[0].active_gpus, Some(vec![]));
        for invalid in [&input[4..], &input[..0]] {
            apply_process_readings(&mut procs, &mut gpus, invalid, false, true);
            assert!(procs.iter().all(|p| p.active_gpus.is_none()));
        }
    }

    #[test]
    fn peaks_are_per_card_even_with_both_columns_hidden() {
        let input = rows(&[
            ("pid_7_luid_a_phys_0_eng_0_engtype_3D", 21.0),
            ("pid_7_luid_a_phys_0_eng_0_engtype_3D", 20.0),
            ("pid_8_luid_a_phys_0_eng_0_engtype_3D", 30.0),
            ("pid_8_luid_a_phys_0_eng_1_engtype_Copy", 30.0),
            ("pid_7_luid_b_phys_0_eng_0_engtype_3D", 65.0),
            ("pid_8_luid_b_phys_0_eng_0_engtype_3D", 65.0),
            ("pid_99_luid_b_phys_0_eng_0_engtype_3D", 99.0),
            ("pid_7_luid_b_phys_0_eng_0_engtype_3D", 0.0),
        ]);
        for (usage, active) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut procs = [process(8), process(7)];
            let mut gpus = ["b", "a"].map(|id| Gpu {
                id: format!("gpu:luid_{id}:0"), name: "同型号".into(), ..Default::default()
            });
            apply_process_readings(&mut procs, &mut gpus, &input, usage, active);
            assert_eq!(gpus[0].peak_process, Some(0), "并列时按快照顺序，忽略已退出进程");
            assert_eq!(gpus[1].peak_process, Some(1), "只合并同一引擎");
            assert_eq!(procs[0].gpu_usage, Some(if usage { 65.0 } else { 99.0 }));
            assert_eq!(procs[0].active_gpus.is_some(), active);
            apply_process_readings(&mut procs, &mut gpus[..1], &input[4..5], usage, active);
            assert_eq!(gpus[0].peak_process, Some(1));
            for empty in [&input[7..], &input[..0]] {
                apply_process_readings(&mut procs, &mut gpus, empty, usage, active);
                assert!(gpus.iter().all(|g| g.peak_process.is_none()));
            }
        }
    }

    #[test]
    fn apply_marks_missing_as_zero_and_unavailable_as_none() {
        let mut procs = vec![process(7), process(8)];
        let usage: ProcessUsage = [(7, 42.0)].into_iter().collect();
        apply_usage(&mut procs, Some(&usage));
        assert_eq!((procs[0].gpu_usage, procs[1].gpu_usage), (Some(42.0), Some(0.0)));
        apply_usage(&mut procs, None);
        assert_eq!((procs[0].gpu_usage, procs[1].gpu_usage), (None, None));
    }
}
