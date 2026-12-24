//! 显存明细只读当前显卡。计数器按进程计入共享资源，不能求和替代整卡读数。
use super::{identity, split_pid};
use crate::pdh::{Query, counter_rows};
use crate::{Process, ProcessKey};
use std::collections::HashMap;
use windows::Win32::System::Performance::PDH_HCOUNTER;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuMemoryRequest {
    pub id: String,
    /// 暂停或重开同一张卡时，旧请求的结果也必须丢弃。
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuMemoryEntry {
    pub key: ProcessKey,
    pub dedicated: Option<u64>,
    pub shared: Option<u64>,
}

impl GpuMemoryEntry {
    pub fn total(&self) -> Option<u64> {
        self.dedicated?.checked_add(self.shared?)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuMemoryError {
    Query(u32),
    Counters { dedicated: Option<u32>, shared: Option<u32> },
    NoReadings,
    NoSnapshot,
}

#[derive(Debug)]
pub struct GpuMemorySample {
    pub request: GpuMemoryRequest,
    /// 单项缺失时仍保留有读数的行。
    pub entries: Vec<GpuMemoryEntry>,
    pub error: Option<GpuMemoryError>,
}

struct Counters {
    query: Query,
    dedicated: Result<PDH_HCOUNTER, u32>,
    shared: Result<PDH_HCOUNTER, u32>,
}

// 与 GpuProbe 相同，查询与所属计数器仅由采样线程访问。
unsafe impl Send for Counters {}

impl Counters {
    fn open() -> Result<Self, u32> {
        let query = Query::open()?;
        Ok(Self {
            dedicated: query.counter(r"\GPU Process Memory(*)\Dedicated Usage"),
            shared: query.counter(r"\GPU Process Memory(*)\Shared Usage"),
            query,
        })
    }
}

pub(crate) struct MemoryProbe {
    request: GpuMemoryRequest,
    counters: Option<Result<Counters, u32>>,
}

impl MemoryProbe {
    pub fn new(request: GpuMemoryRequest) -> Self {
        Self { request, counters: None }
    }

    /// 手动刷新时重试初始化失败的计数器，不在自动刷新中反复创建不可用的查询。
    pub fn retry_failed(&mut self) {
        if self.counters.as_ref().is_some_and(|result| match result {
            Err(_) => true,
            Ok(c) => c.dedicated.is_err() || c.shared.is_err(),
        }) {
            self.counters = None;
        }
    }

    pub fn sample(&mut self, processes: Option<&[Process]>) -> GpuMemorySample {
        let mut sample = GpuMemorySample {
            request: self.request.clone(), entries: Vec::new(), error: None,
        };
        let Some(processes) = processes else {
            sample.error = Some(GpuMemoryError::NoSnapshot);
            return sample;
        };
        // 两项都是瞬时字节数，首次读取不需要引擎计数器的差分预热。
        match self.counters.get_or_insert_with(Counters::open) {
            Err(code) => sample.error = Some(GpuMemoryError::Query(*code)),
            Ok(c) => {
                if (c.dedicated.is_ok() || c.shared.is_ok()) && let Err(code) = c.query.collect() {
                    sample.error = Some(GpuMemoryError::Query(code));
                    return sample;
                }
                let dedicated = c.dedicated.and_then(counter_rows);
                let shared = c.shared.and_then(counter_rows);
                sample.error = aggregate(&self.request.id, processes, dedicated, shared, &mut sample.entries);
            }
        }
        sample
    }
}

type Readings = Result<Vec<(String, f64)>, u32>;

pub(super) fn aggregate(
    id: &str, processes: &[Process], dedicated: Readings, shared: Readings,
    entries: &mut Vec<GpuMemoryEntry>,
) -> Option<GpuMemoryError> {
    let Some((luid, phys)) = id.strip_prefix("gpu:").and_then(|s| s.split_once(':')) else {
        return Some(GpuMemoryError::NoReadings);
    };
    let mut by_pid = HashMap::<u32, [Option<u64>; 2]>::new();
    let mut valid = [false; 2];
    let mut codes = [None; 2];
    for (i, result) in [dedicated, shared].into_iter().enumerate() {
        let rows = match result {
            Ok(rows) => rows,
            Err(code) => { codes[i] = Some(code); continue; }
        };
        for (name, value) in rows {
            let Some((pid, device)) = split_pid(&name) else { continue };
            let Some((adapter, physical)) = identity(device) else { continue };
            if !adapter.eq_ignore_ascii_case(luid) || physical != phys { continue; }
            valid[i] = true;
            let slot = &mut by_pid.entry(pid).or_default()[i];
            *slot = Some(slot.unwrap_or_default().saturating_add(value as u64));
        }
    }
    for p in processes.iter().filter(|p| !p.exited) {
        let Some(&[dedicated, shared]) = by_pid.get(&p.key.pid) else { continue };
        if dedicated.unwrap_or_default() > 0 || shared.unwrap_or_default() > 0 {
            entries.push(GpuMemoryEntry { key: p.key, dedicated, shared });
        }
    }
    if codes != [None, None] {
        Some(GpuMemoryError::Counters { dedicated: codes[0], shared: codes[1] })
    } else if valid != [true, true] {
        Some(GpuMemoryError::NoReadings)
    } else {
        None
    }
}
