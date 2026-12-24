//! 系统级指标：CPU、内存、磁盘、网络。

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Performance::PDH_HCOUNTER;
use windows::Win32::System::Threading::GetSystemTimes;

use crate::pdh::{Query, counter_value};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SystemMetrics {
    /// 0–100。
    pub cpu_usage: f32,
    pub memory_used: u64,
    pub memory_total: u64,
    /// 磁盘活动时间，0–100。
    pub disk_active: f32,
    /// 字节/秒。
    pub disk_read: f64,
    pub disk_write: f64,
    pub net_recv: f64,
    pub net_send: f64,
}

pub(crate) fn filetime(ft: FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

/// 整机 CPU 时间累计值（100ns）。`total` 是所有逻辑处理器的可用时间之和。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct CpuTimes {
    pub idle: u64,
    pub total: u64,
}

pub(crate) fn cpu_times() -> CpuTimes {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    if unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.is_err() {
        return CpuTimes::default();
    }
    // 内核时间已包含空闲时间。
    CpuTimes { idle: filetime(idle), total: filetime(kernel) + filetime(user) }
}

/// 通过 PDH 英文计数器读取磁盘活动（中文系统上本地化计数器名不同，必须用英文接口）。
pub(crate) struct DiskCounters {
    query: Query,
    idle: PDH_HCOUNTER,
    read: PDH_HCOUNTER,
    write: PDH_HCOUNTER,
}

// PDH 句柄只在采样线程内使用。
unsafe impl Send for DiskCounters {}

impl DiskCounters {
    pub fn open() -> Option<Self> {
        let mut query = Query::open().ok()?;
        let idle = query.counter(r"\PhysicalDisk(_Total)\% Idle Time").ok()?;
        let read = query.counter(r"\PhysicalDisk(_Total)\Disk Read Bytes/sec").ok()?;
        let write = query.counter(r"\PhysicalDisk(_Total)\Disk Write Bytes/sec").ok()?;
        // 速率类计数器需要两次收集，先收一次作为基线。
        let _ = query.collect();
        Some(Self { query, idle, read, write })
    }

    /// 返回 (活动时间 %, 读 B/s, 写 B/s)。
    pub fn read(&mut self) -> (f32, f64, f64) {
        let _ = self.query.collect();
        let value = |c: PDH_HCOUNTER| counter_value(c).unwrap_or(0.0);
        let idle = value(self.idle).clamp(0.0, 100.0);
        ((100.0 - idle) as f32, value(self.read), value(self.write))
    }
}
