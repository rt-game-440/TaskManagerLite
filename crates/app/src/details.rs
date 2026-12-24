//! “详细信息”列在界面侧的部分：列的标题与默认宽度、单元格文字，以及静态信息的后台读取与缓存。
//!
//! 静态信息（用户名、路径、命令行、架构、是否提权、描述、公司）只在显示了这类列时才读取：
//! 新出现的进程交给后台线程读一次，结果按进程缓存到进程退出，不进采样热路径。

use crate::i18n::{tr, trf};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};

use tml_core::{DetailColumn, Process, ProcessKey, SigSlot, Signature, StaticInfo, StaticReader};

use crate::format;
use crate::tables::{self, Spec};

/// 列标题。
pub fn title(c: DetailColumn) -> &'static str {
    match c {
        DetailColumn::Status => tr("状态"),
        DetailColumn::User => tr("用户名"),
        DetailColumn::Session => tr("会话 ID"),
        DetailColumn::Priority => tr("优先级"),
        DetailColumn::Handles => tr("句柄"),
        DetailColumn::Threads => tr("线程"),
        DetailColumn::WorkingSet => tr("工作集"),
        DetailColumn::PeakWorkingSet => tr("峰值工作集"),
        DetailColumn::Commit => tr("提交大小"),
        DetailColumn::CpuTime => tr("CPU 时间"),
        DetailColumn::StartTime => tr("启动时间"),
        DetailColumn::Path => tr("映像路径"),
        DetailColumn::CommandLine => tr("命令行"),
        DetailColumn::Arch => tr("架构"),
        DetailColumn::Elevated => tr("已提权"),
        DetailColumn::Description => tr("描述"),
        DetailColumn::Company => tr("公司"),
        DetailColumn::Gpu => "GPU",
        DetailColumn::ActiveGpus => tr("正使用的 GPU"),
        DetailColumn::EcoMode => tr("效率模式"),
        DetailColumn::Services => tr("服务"),
        DetailColumn::Network => tr("网络"),
        DetailColumn::Signature => tr("签名"),
    }
}

/// 默认显示的“详细信息”列（首次启动与“恢复默认列”）：GPU。
pub fn default_shown() -> Vec<Shown> {
    vec![Shown { column: DetailColumn::Gpu, width: default_width(DetailColumn::Gpu) }]
}

/// 列宽规则：下限按该列常见最长内容加留白取（见 `tables.rs`），长文字列保证能看到开头一段。
pub fn spec(c: DetailColumn) -> Spec {
    let (min, default) = match c {
        DetailColumn::Session => (76.0, 76.0),
        DetailColumn::Threads => (60.0, 72.0),
        DetailColumn::Arch => (64.0, 72.0),
        DetailColumn::Gpu => (80.0, 80.0),
        DetailColumn::Elevated | DetailColumn::Handles => (72.0, 76.0),
        DetailColumn::EcoMode => (84.0, 88.0),
        DetailColumn::Network => (104.0, 104.0),
        DetailColumn::Status | DetailColumn::Priority => (80.0, 88.0),
        DetailColumn::CpuTime => (88.0, 88.0),
        DetailColumn::WorkingSet | DetailColumn::PeakWorkingSet | DetailColumn::Commit => (100.0, 108.0),
        DetailColumn::User => (120.0, 120.0),
        DetailColumn::StartTime => (156.0, 156.0),
        DetailColumn::Services | DetailColumn::Company => (120.0, 180.0),
        DetailColumn::Signature => (120.0, 200.0),
        DetailColumn::Description => (120.0, 220.0),
        DetailColumn::Path | DetailColumn::ActiveGpus => (120.0, 300.0),
        DetailColumn::CommandLine => (120.0, 360.0),
    };
    Spec { id: c.id(), min, default, fill: tables::detail_fill(c) }
}

pub fn default_width(c: DetailColumn) -> f32 {
    spec(c).default
}

/// 数值列右对齐，文字列左对齐。
pub fn right_aligned(c: DetailColumn) -> bool {
    matches!(
        c,
        DetailColumn::Session
            | DetailColumn::Handles
            | DetailColumn::Threads
            | DetailColumn::WorkingSet
            | DetailColumn::PeakWorkingSet
            | DetailColumn::Commit
            | DetailColumn::CpuTime
            | DetailColumn::Gpu
            | DetailColumn::Network
    )
}

/// 数值与时间默认降序，文字默认升序。“正使用的 GPU”首次点击优先显示有负载的进程。
pub fn default_descending(c: DetailColumn) -> bool {
    right_aligned(c)
        || matches!(
            c,
            DetailColumn::Status | DetailColumn::Priority | DetailColumn::Elevated | DetailColumn::EcoMode
                | DetailColumn::ActiveGpus
        )
}

/// 基本优先级的名称，与原生任务管理器一致；不在常见档位上的显示数值。
fn priority(base: i32) -> String {
    match base {
        24.. => tr("实时").into(),
        13..=23 => tr("高").into(),
        10..=12 => tr("高于正常").into(),
        8 | 9 => tr("正常").into(),
        6 | 7 => tr("低于正常").into(),
        1..=5 => tr("低").into(),
        other => other.to_string(),
    }
}

/// CPU 时间（100ns）显示为 `时:分:秒`。
pub fn cpu_time(t: u64) -> String {
    let secs = t / 10_000_000;
    format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

pub fn active_gpus<'a>(p: &'a Process, totals: Option<&'a tml_core::Totals>) -> Option<&'a [tml_core::ActiveGpu]> {
    totals.map_or(p.active_gpus.as_deref(), |t| t.active_gpus.as_deref())
}

/// 单元格文字。静态信息尚未读到或读不到时为空。
/// 分组视图的应用行优先使用整组的资源统计。
pub fn cell(p: &Process, c: DetailColumn, totals: Option<&tml_core::Totals>) -> String {
    let n = &p.counters;
    let info = p.info.as_deref();
    let text =
        |f: fn(&StaticInfo) -> Option<&str>| info.and_then(f).unwrap_or_default().to_string();
    match c {
        DetailColumn::Status => if p.exited {
            tr("已退出")
        } else if n.suspended {
            tr("已挂起")
        } else {
            tr("正在运行")
        }
        .into(),
        DetailColumn::Session => n.session_id.to_string(),
        DetailColumn::Priority => priority(n.base_priority),
        DetailColumn::Handles => n.handles.to_string(),
        DetailColumn::Threads => n.threads.to_string(),
        DetailColumn::WorkingSet => format::megabytes(n.working_set),
        DetailColumn::PeakWorkingSet => format::megabytes(n.peak_working_set),
        DetailColumn::Commit => format::megabytes(n.commit),
        DetailColumn::CpuTime => cpu_time(n.cpu_time),
        DetailColumn::StartTime => tml_core::local_time_text(p.key.create_time),
        DetailColumn::User => text(|i| i.user.as_deref()),
        DetailColumn::Path => info
            .and_then(|i| i.path.as_ref())
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        DetailColumn::CommandLine => text(|i| i.command_line.as_deref()),
        DetailColumn::Arch => info
            .and_then(|i| i.arch)
            .map(|a| a.label())
            .unwrap_or_default(),
        DetailColumn::Elevated => match info.and_then(|i| i.elevated) {
            Some(true) => tr("是").into(),
            Some(false) => tr("否").into(),
            None => String::new(),
        },
        DetailColumn::Description => text(|i| i.description.as_deref()),
        DetailColumn::Company => text(|i| i.company.as_deref()),
        DetailColumn::Gpu => format::gpu_percent(totals.map_or(p.gpu_usage, |t| t.gpu_usage)),
        DetailColumn::ActiveGpus => crate::texts::active_gpus(active_gpus(p, totals), false),
        DetailColumn::Network => format::net_rate(totals.map_or(p.net_rate, |t| t.net_rate)),
        DetailColumn::Signature => signature_text(info),
        // 没有读数（进程打不开或系统不支持）留空；应用行显示应用自身进程的状态。
        DetailColumn::EcoMode => match p.eco_mode {
            Some(true) => tr("已启用").into(),
            Some(false) => tr("未启用").into(),
            None => String::new(),
        },
        DetailColumn::Services => p.services.as_deref().map(services_text).unwrap_or_default(),
    }
}

/// “签名”列文字：校验没完成（含静态信息还没读到）显示“…”，读不到路径的进程留空。
pub fn signature_text(info: Option<&StaticInfo>) -> String {
    let Some(info) = info else { return "…".into() };
    let Some(slot) = &info.signature else { return String::new() };
    match slot.get() {
        None => "…".into(),
        Some(Signature::Signed(name)) if name.is_empty() => tr("已验证").into(),
        Some(Signature::Signed(name)) => trf("已验证 · {0}", &[&name]),
        Some(Signature::Unsigned) => tr("未签名").into(),
        Some(Signature::Invalid) => tr("校验失败").into(),
    }
}

/// “服务”列最多逐个列出的服务名个数；更多的写成“…（共 N 个）”，完整列表在服务页（右键“转到服务”）。
pub const SERVICES_SHOWN: usize = 6;

/// 服务名用“、”连接；超过 [`SERVICES_SHOWN`] 个时只列前几个并注明总数。界面与 CSV 导出共用。
pub fn services_text(names: &[String]) -> String {
    let shown = names.iter().take(SERVICES_SHOWN).map(String::as_str).collect::<Vec<_>>().join(tr("、"));
    if names.len() > SERVICES_SHOWN {
        trf("{0}…（共 {1} 个）", &[&shown, &(names.len())])
    } else {
        shown
    }
}

/// 百分比和活跃显卡列表各自按列开关，采样线程共用同一次计数器读取。
pub fn needs_gpu(shown: &[Shown]) -> bool {
    shown.iter().any(|s| s.column == DetailColumn::Gpu)
}

pub fn needs_active_gpus(shown: &[Shown]) -> bool {
    shown.iter().any(|s| s.column == DetailColumn::ActiveGpus)
}

/// 是否显示了“效率模式”列：只有显示时采样线程才按进程读取效率模式状态。
pub fn needs_eco(shown: &[Shown]) -> bool {
    shown.iter().any(|s| s.column == DetailColumn::EcoMode)
}

/// 是否显示了“服务”列：只有显示时采样线程才（节流地）枚举服务，建立 PID → 服务名的映射。
pub fn needs_services(shown: &[Shown]) -> bool {
    shown.iter().any(|s| s.column == DetailColumn::Services)
}

/// 显示中的可选列（有序）与各自宽度。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shown {
    pub column: DetailColumn,
    pub width: f32,
}

/// 静态信息缓存：按进程存放后台读到的结果，进程退出后清除。
#[derive(Default)]
pub struct InfoCache {
    /// `None` 表示已交给后台、结果未到。
    procs: HashMap<ProcessKey, Option<Arc<StaticInfo>>>,
    /// 已交给签名校验线程的路径：每个路径只校验一次。
    sig_queued: HashSet<PathBuf>,
}

impl InfoCache {
    /// 以最新快照的存活进程同步缓存，返回新出现、需要后台读取的进程。
    pub fn track(&mut self, live: impl IntoIterator<Item = ProcessKey>) -> Vec<ProcessKey> {
        let live: HashSet<ProcessKey> = live.into_iter().collect();
        self.procs.retain(|k, _| live.contains(k));
        let mut fresh = Vec::new();
        for key in live {
            self.procs.entry(key).or_insert_with(|| {
                fresh.push(key);
                None
            });
        }
        fresh
    }

    /// 后台读到结果。读取期间进程已退出（不在缓存里）时丢弃，返回是否被采用。
    pub fn loaded(&mut self, key: ProcessKey, info: StaticInfo) -> bool {
        match self.procs.get_mut(&key) {
            Some(slot @ None) => {
                *slot = Some(Arc::new(info));
                true
            }
            _ => false,
        }
    }

    /// 读取期间 PID 被复用（读不到）：从缓存里去掉，下次快照时重新读取。
    pub fn forget(&mut self, key: ProcessKey) {
        self.procs.remove(&key);
    }

    pub fn get(&self, key: ProcessKey) -> Option<Arc<StaticInfo>> {
        self.procs.get(&key)?.clone()
    }

    /// 不再显示静态列时释放全部缓存。
    pub fn clear(&mut self) {
        self.procs.clear();
        self.sig_queued.clear();
    }

    /// 还没交给校验线程的路径及其结果槽位（每个路径只返回一次）。
    pub fn pending_signatures(&mut self) -> Vec<(PathBuf, SigSlot)> {
        let mut out = Vec::new();
        for info in self.procs.values().flatten() {
            let (Some(path), Some(slot)) = (&info.path, &info.signature) else { continue };
            if slot.get().is_none() && self.sig_queued.insert(path.clone()) {
                out.push((path.clone(), slot.clone()));
            }
        }
        out
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.procs.len()
    }
}

/// 后台读取结果每读完这么多个进程投递一次。
const CHUNK: usize = 32;

/// 后台读取线程。结果分块送回：每读完 [`CHUNK`] 个进程投递一次，界面每块只重建一次列表。
#[derive(Clone)]

pub struct InfoWorker {
    tx: Sender<Vec<ProcessKey>>,
}

impl InfoWorker {
    /// `deliver` 在后台线程上调用，负责把结果投递到界面线程。
    pub fn spawn(deliver: impl Fn(Vec<(ProcessKey, Option<StaticInfo>)>) + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel::<Vec<ProcessKey>>();
        std::thread::Builder::new()
            .name("details".into())
            .spawn(move || {
                let mut reader = StaticReader::default();
                while let Ok(keys) = rx.recv() {
                    // 分块投递：首次显示静态列时要读几百个进程，个别读取（网络路径上的版本资源、
                    // 域账户名）可能很慢，不让它们拖住全部结果。
                    for chunk in keys.chunks(CHUNK) {
                        deliver(chunk.iter().map(|&k| (k, reader.read(k))).collect());
                    }
                }
            })
            .expect("无法创建详细信息线程");
        Self { tx }
    }

    pub fn read(&self, keys: Vec<ProcessKey>) {
        if !keys.is_empty() {
            let _ = self.tx.send(keys);
        }
    }
}

/// 签名校验线程：最低优先级、单线程串行，不与采样和界面抢 CPU。
#[derive(Clone)]
pub struct SigWorker {
    tx: Sender<Vec<(PathBuf, SigSlot)>>,
}

impl SigWorker {
    /// `notify` 在后台线程上每校验完一个路径调用一次，负责（合并后）通知界面线程刷新。
    pub fn spawn(notify: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel::<Vec<(PathBuf, SigSlot)>>();
        std::thread::Builder::new()
            .name("signature".into())
            .spawn(move || {
                tml_core::lower_current_thread_priority();
                while let Ok(batch) = rx.recv() {
                    for (path, slot) in batch {
                        slot.set(tml_core::verify_signature(&path));
                        notify();
                        // 稍作停顿，让出 CPU 给采样与界面。
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                }
            })
            .expect("无法创建签名校验线程");
        Self { tx }
    }

    pub fn verify(&self, batch: Vec<(PathBuf, SigSlot)>) {
        if !batch.is_empty() {
            let _ = self.tx.send(batch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(pid: u32) -> ProcessKey {
        ProcessKey {
            pid,
            create_time: pid as u64,
        }
    }

    #[test]
    fn signatures_are_queued_once_per_path_and_texts_follow_state() {
        let slot = SigSlot::default();
        let info = StaticInfo { path: Some("C:/a.exe".into()), signature: Some(slot.clone()), ..Default::default() };
        let mut c = InfoCache::default();
        c.track([key(1), key(2)]);
        assert!(c.loaded(key(1), info.clone()));
        assert!(c.loaded(key(2), info.clone()));
        assert_eq!(c.pending_signatures().len(), 1);
        assert!(c.pending_signatures().is_empty());
        assert_eq!(signature_text(None), "…");
        assert_eq!(signature_text(Some(&info)), "…");
        assert_eq!(signature_text(Some(&StaticInfo::default())), "");
        slot.set(Signature::Signed("Microsoft Windows".into()));
        assert_eq!(signature_text(Some(&info)), "已验证 · Microsoft Windows");
        let other = SigSlot::default();
        other.set(Signature::Unsigned);
        assert_eq!(signature_text(Some(&StaticInfo { signature: Some(other), ..Default::default() })), "未签名");
    }

    #[test]
    fn cache_reads_each_process_once_and_forgets_exited_ones() {
        let mut c = InfoCache::default();
        assert_eq!(c.track([key(1), key(2)]).len(), 2);
        assert!(
            c.track([key(1), key(2)]).is_empty(),
            "已在读取中的进程不重复请求"
        );
        assert!(c.loaded(
            key(1),
            StaticInfo {
                user: Some("u".into()),
                ..Default::default()
            }
        ));
        assert!(!c.loaded(key(1), StaticInfo::default()), "重复结果不覆盖");
        assert_eq!(c.get(key(1)).unwrap().user.as_deref(), Some("u"));
        assert!(c.get(key(2)).is_none(), "结果未到");
        assert_eq!(c.track([key(2), key(3)]), vec![key(3)]);
        assert_eq!(c.len(), 2, "退出的进程被清除");
        assert!(
            !c.loaded(key(1), StaticInfo::default()),
            "已退出进程的迟到结果被丢弃"
        );
        c.forget(key(2));
        assert_eq!(
            c.track([key(2), key(3)]),
            vec![key(2)],
            "读不到的进程下次重新读取"
        );
    }

    #[test]
    fn gpu_column_is_detected_for_sampling() {
        let shown = |c| vec![Shown { column: c, width: 72.0 }];
        assert!(needs_gpu(&shown(DetailColumn::Gpu)));
        assert!(!needs_gpu(&shown(DetailColumn::Threads)));
        assert!(!needs_gpu(&[]));
    }

    #[test]
    fn every_column_has_title_and_sane_width() {
        for c in DetailColumn::ALL {
            assert!(!title(c).is_empty());
            assert_eq!(spec(c).clamp(default_width(c)), default_width(c));
        }
    }

    #[test]
    fn formats_priority_and_cpu_time() {
        assert_eq!(priority(8), "正常");
        assert_eq!(priority(13), "高");
        assert_eq!(priority(4), "低");
        assert_eq!(priority(24), "实时");
        assert_eq!(priority(6), "低于正常");
        assert_eq!(priority(10), "高于正常");
        assert_eq!(cpu_time(0), "0:00:00");
        // 1 小时 2 分 3 秒。
        assert_eq!(cpu_time(3723 * 10_000_000 + 9_999_999), "1:02:03");
    }

    #[test]
    fn static_cells_are_blank_until_loaded() {
        let p = Process {
            key: key(9),
            parent_pid: 0,
            name: "x".into(),
            cpu_usage: 0.0,
            private_working_set: 0,
            disk_rate: 0.0,
            gpu_usage: None,
            active_gpus: None,
            net_rate: None,
            exited: false,
            eco_mode: None,
            services: None,
            critical: false,
            counters: tml_core::Counters {
                suspended: true,
                handles: 12,
                ..Default::default()
            },
            info: None,
        };
        assert_eq!(cell(&p, DetailColumn::Status, None), "已挂起");
        assert_eq!(cell(&p, DetailColumn::Handles, None), "12");
        assert_eq!(cell(&p, DetailColumn::User, None), "");
        let p = Process {
            info: Some(Arc::new(StaticInfo {
                elevated: Some(true),
                ..Default::default()
            })),
            ..p
        };
        assert_eq!(cell(&p, DetailColumn::Elevated, None), "是");
    }

    #[test]
    fn gpu_cell_distinguishes_unavailable_from_idle() {
        let p = Process {
            key: key(9),
            parent_pid: 0,
            name: "x".into(),
            cpu_usage: 0.0,
            private_working_set: 0,
            disk_rate: 0.0,
            gpu_usage: None,
            active_gpus: None,
            net_rate: None,
            exited: false,
            eco_mode: None,
            services: None,
            critical: false,
            counters: Default::default(),
            info: None,
        };
        assert_eq!(cell(&p, DetailColumn::EcoMode, None), "");
        let on = Process { eco_mode: Some(true), ..p.clone() };
        let off = Process { eco_mode: Some(false), ..p.clone() };
        assert_eq!(cell(&on, DetailColumn::EcoMode, None), "已启用");
        assert_eq!(cell(&off, DetailColumn::EcoMode, None), "未启用");
        // 服务列（#85）：不承载服务为空；多个服务用“、”连接；过多时截断并注明总数。
        assert_eq!(cell(&p, DetailColumn::Services, None), "");
        let names = |n: usize| (1..=n).map(|i| format!("S{i}")).collect::<Vec<_>>();
        let hosting = |n: usize| Process { services: Some(names(n).into()), ..p.clone() };
        assert_eq!(cell(&hosting(1), DetailColumn::Services, None), "S1");
        assert_eq!(cell(&hosting(3), DetailColumn::Services, None), "S1、S2、S3");
        assert_eq!(cell(&hosting(SERVICES_SHOWN), DetailColumn::Services, None), "S1、S2、S3、S4、S5、S6");
        assert_eq!(cell(&hosting(SERVICES_SHOWN + 4), DetailColumn::Services, None), "S1、S2、S3、S4、S5、S6…（共 10 个）");
        assert!(needs_services(&[Shown { column: DetailColumn::Services, width: 180.0 }]));
        assert!(!needs_services(&[Shown { column: DetailColumn::Gpu, width: 72.0 }]));
        assert!(needs_eco(&[Shown { column: DetailColumn::EcoMode, width: 88.0 }]));
        assert!(!needs_eco(&[Shown { column: DetailColumn::Gpu, width: 72.0 }]));
        assert_eq!(cell(&p, DetailColumn::Gpu, None), "—");
        assert_eq!(cell(&Process { gpu_usage: Some(0.0), ..p.clone() }, DetailColumn::Gpu, None), "0%");
        assert_eq!(cell(&Process { gpu_usage: Some(37.46), ..p.clone() }, DetailColumn::Gpu, None), "37.5%");
        assert!(right_aligned(DetailColumn::Gpu) && default_descending(DetailColumn::Gpu));
    }
}
