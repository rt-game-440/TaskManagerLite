//! `NtQuerySystemInformation(SystemProcessInformation)` 的原始读取。

use windows::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS, SystemProcessInformation,
};

use crate::cpu::ProcessTotals;

/// `SYSTEM_EXTENDED_PROCESS_INFORMATION`：windows crate 没有公开这个常量。
const SYSTEM_EXTENDED_PROCESS_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(57);

const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;

/// 一个进程在某一时刻的原始计数器，尚未与上一次采样做差。
#[derive(Debug, Clone)]
pub struct RawProcess {
    pub pid: u32,
    pub parent_pid: u32,
    pub name: String,
    /// FILETIME 单位（100ns，自 1601 年起）。
    pub create_time: u64,
    /// 用户态 + 内核态 CPU 时间，100ns 单位。
    pub cpu_time: u64,
    pub private_working_set: u64,
    /// 累计读写字节数。
    pub io_bytes: u64,
    pub session_id: u32,
    pub base_priority: i32,
    pub handles: u32,
    pub threads: u32,
    pub working_set: u64,
    pub peak_working_set: u64,
    /// 提交大小（私有页面），字节。
    pub commit: u64,
    /// 所有线程都因挂起而等待（与原生任务管理器的“已挂起”一致）。
    pub suspended: bool,
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

/// 完整的 SYSTEM_PROCESS_INFORMATION 布局（windows crate 只公开了裁剪版）。
#[repr(C)]
struct SystemProcessInfo {
    next_entry_offset: u32,
    number_of_threads: u32,
    working_set_private_size: i64,
    hard_fault_count: u32,
    number_of_threads_high_watermark: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: UnicodeString,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
    handle_count: u32,
    session_id: u32,
    unique_process_key: usize,
    peak_virtual_size: usize,
    virtual_size: usize,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_page_count: usize,
    read_operation_count: i64,
    write_operation_count: i64,
    other_operation_count: i64,
    read_transfer_count: i64,
    write_transfer_count: i64,
    other_transfer_count: i64,
}

/// SYSTEM_THREAD_INFORMATION：紧跟在每个进程条目之后，共 `number_of_threads` 个。
#[repr(C)]
#[derive(Clone, Copy)]
struct SystemThreadInfo {
    kernel_time: i64,
    user_time: i64,
    create_time: i64,
    wait_time: u32,
    start_address: usize,
    unique_process: usize,
    unique_thread: usize,
    priority: i32,
    base_priority: i32,
    context_switches: u32,
    thread_state: u32,
    wait_reason: u32,
}

/// KTHREAD_STATE::Waiting 与 KWAIT_REASON::Suspended。
const THREAD_STATE_WAITING: u32 = 5;
const WAIT_REASON_SUSPENDED: u32 = 5;

/// 线程是否因挂起而等待（进程“已挂起”与线程页签的“已挂起”共用这个判定）。
pub(crate) fn thread_is_suspended(state: u32, wait_reason: u32) -> bool {
    state == THREAD_STATE_WAITING && wait_reason == WAIT_REASON_SUSPENDED
}

/// 进程是否处于挂起状态：至少有一个线程，且所有线程都在因挂起而等待。
fn all_suspended(threads: &[SystemThreadInfo]) -> bool {
    !threads.is_empty() && threads.iter().all(|t| thread_is_suspended(t.thread_state, t.wait_reason))
}

/// 复用缓冲区的进程枚举器。
pub struct ProcessQuery {
    buffer: Vec<u64>,
    /// 最近一次枚举中 Memory Compression 进程的工作集（字节），没有该进程时为 0。
    pub compressed_working_set: u64,
    /// 最近一次查询里全部进程的线程数与句柄数之和。
    pub totals: ProcessTotals,
}

impl Default for ProcessQuery {
    fn default() -> Self {
        Self { buffer: vec![0; 256 * 1024 / 8], compressed_working_set: 0, totals: ProcessTotals::default() }
    }
}

impl ProcessQuery {
    pub fn query(&mut self) -> windows::core::Result<Vec<RawProcess>> {
        loop {
            let mut needed = 0u32;
            let byte_len = (self.buffer.len() * 8) as u32;
            let status = unsafe {
                NtQuerySystemInformation(
                    SystemProcessInformation,
                    self.buffer.as_mut_ptr().cast(),
                    byte_len,
                    &mut needed,
                )
            };
            if status.0 == STATUS_INFO_LENGTH_MISMATCH {
                // 留出余量，进程数在两次调用之间可能增长。
                let want = (needed as usize).max(byte_len as usize) * 3 / 2;
                self.buffer.resize(want.div_ceil(8), 0);
                continue;
            }
            status.ok()?;
            return Ok(self.parse());
        }
    }

    fn parse(&mut self) -> Vec<RawProcess> {
        self.compressed_working_set = 0;
        let buffer_end = self.buffer.len() * 8;
        let mut out = Vec::with_capacity(512);
        let mut totals = ProcessTotals::default();
        let base = self.buffer.as_ptr().cast::<u8>();
        let mut offset = 0usize;
        loop {
            // SAFETY: 系统保证每个条目按 8 字节对齐，且 next_entry_offset 链在缓冲区内。
            let info = unsafe { &*base.add(offset).cast::<SystemProcessInfo>() };
            let pid = info.unique_process_id as u32;
            totals.threads += info.number_of_threads;
            totals.handles += info.handle_count;
            let name = if info.image_name.buffer.is_null() {
                if pid == 0 { "System Idle Process".into() } else { String::new() }
            } else {
                let units = unsafe {
                    std::slice::from_raw_parts(info.image_name.buffer, info.image_name.length as usize / 2)
                };
                String::from_utf16_lossy(units)
            };
            if name == "Memory Compression" {
                self.compressed_working_set = info.working_set_size as u64;
            }
            // 线程数组紧跟在进程条目之后；条目链里的下一项（或缓冲区末尾）是它的上界。
            let threads_at = offset + size_of::<SystemProcessInfo>();
            let limit = if info.next_entry_offset == 0 { buffer_end } else { offset + info.next_entry_offset as usize };
            let count = (info.number_of_threads as usize).min(limit.saturating_sub(threads_at) / size_of::<SystemThreadInfo>());
            // SAFETY: 上面已把线程数截断到条目边界之内；条目 8 字节对齐，线程结构大小是 8 的倍数。
            let threads = unsafe { std::slice::from_raw_parts(base.add(threads_at).cast::<SystemThreadInfo>(), count) };
            out.push(RawProcess {
                pid,
                parent_pid: info.inherited_from_unique_process_id as u32,
                name,
                create_time: info.create_time.max(0) as u64,
                cpu_time: (info.user_time + info.kernel_time).max(0) as u64,
                private_working_set: info.working_set_private_size.max(0) as u64,
                io_bytes: (info.read_transfer_count + info.write_transfer_count).max(0) as u64,
                session_id: info.session_id,
                base_priority: info.base_priority,
                handles: info.handle_count,
                threads: info.number_of_threads,
                working_set: info.working_set_size as u64,
                peak_working_set: info.peak_working_set_size as u64,
                commit: info.private_page_count as u64,
                suspended: all_suspended(threads),
            });
            if info.next_entry_offset == 0 {
                break;
            }
            offset += info.next_entry_offset as usize;
        }
        self.totals = totals;
        out
    }
}

/// SYSTEM_EXTENDED_THREAD_INFORMATION（`SYSTEM_EXTENDED_PROCESS_INFORMATION`，类 57）：基础线程信息之后多了栈与 Win32 起始地址。
#[repr(C)]
struct SystemExtendedThreadInfo {
    base: SystemThreadInfo,
    stack_base: usize,
    stack_limit: usize,
    win32_start_address: usize,
    teb_base: usize,
    reserved: [usize; 3],
}

/// 一个线程在某一时刻的原始信息（#90）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawThread {
    pub tid: u32,
    /// 当前优先级与基本优先级。
    pub priority: i32,
    pub base_priority: i32,
    /// KTHREAD_STATE 与 KWAIT_REASON 的原始值。
    pub state: u32,
    pub wait_reason: u32,
    /// 用户态 + 内核态 CPU 时间，100ns 单位。
    pub cpu_time: u64,
    pub context_switches: u32,
    /// Win32 起始地址（线程函数），不可用时为 0。
    pub start_address: u64,
}

/// 部分系统在扩展快照里返回零地址。仅在线程详情页按需补查，
/// 用同一个句柄核对所属进程和线程创建时间，避免 TID 复用时读到其他线程。
fn thread_start(pid: u32, t: &SystemExtendedThreadInfo) -> Option<usize> {
    use windows::Wdk::System::Threading::{NtQueryInformationThread, ThreadQuerySetWin32StartAddress};
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetProcessIdOfThread, GetThreadTimes, OpenThread, THREAD_QUERY_INFORMATION};

    if t.win32_start_address != 0 {
        return Some(t.win32_start_address);
    }
    let handle = unsafe { OpenThread(THREAD_QUERY_INFORMATION, false, t.base.unique_thread as u32) }.ok()?;
    let thread = crate::control::OwnedHandle::from_raw(handle);
    if unsafe { GetProcessIdOfThread(thread.raw()) } != pid {
        return None;
    }
    let mut times = [FILETIME::default(); 4];
    let [created, exit, kernel, user] = &mut times;
    unsafe { GetThreadTimes(thread.raw(), created, exit, kernel, user) }.ok()?;
    if crate::system::filetime(*created) != t.base.create_time as u64 {
        return None;
    }
    let mut address = 0usize;
    // SAFETY: 此信息类返回一个指针宽度的地址，缓冲区大小与之相符。
    let status = unsafe {
        NtQueryInformationThread(
            thread.raw(),
            ThreadQuerySetWin32StartAddress,
            (&raw mut address).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    status.is_ok().then_some(address)
}

/// 读取指定进程的线程数组；进程不存在或创建时间不符（PID 被复用）返回 `Ok(None)`。
pub(crate) fn threads_of(pid: u32, create_time: u64) -> windows::core::Result<Option<Vec<RawThread>>> {
    let mut buffer: Vec<u64> = vec![0; 512 * 1024 / 8];
    loop {
        let byte_len = (buffer.len() * 8) as u32;
        let mut needed = 0u32;
        // SAFETY: 缓冲区长度与传入的字节数一致。
        let status = unsafe {
            NtQuerySystemInformation(SYSTEM_EXTENDED_PROCESS_INFORMATION, buffer.as_mut_ptr().cast(), byte_len, &mut needed)
        };
        if status.0 == STATUS_INFO_LENGTH_MISMATCH {
            let want = (needed as usize).max(byte_len as usize) * 3 / 2;
            buffer.resize(want.div_ceil(8), 0);
            continue;
        }
        status.ok()?;
        break;
    }
    let buffer_end = buffer.len() * 8;
    let base = buffer.as_ptr().cast::<u8>();
    let mut offset = 0usize;
    loop {
        // SAFETY: 同 `ProcessQuery::parse`，条目按 8 字节对齐且链在缓冲区内。
        let info = unsafe { &*base.add(offset).cast::<SystemProcessInfo>() };
        if info.unique_process_id as u32 == pid {
            if info.create_time.max(0) as u64 != create_time {
                return Ok(None);
            }
            let threads_at = offset + size_of::<SystemProcessInfo>();
            let limit = if info.next_entry_offset == 0 { buffer_end } else { offset + info.next_entry_offset as usize };
            let count =
                (info.number_of_threads as usize).min(limit.saturating_sub(threads_at) / size_of::<SystemExtendedThreadInfo>());
            // SAFETY: 线程数已截断到条目边界之内；条目 8 字节对齐，扩展线程结构大小是 8 的倍数。
            let threads =
                unsafe { std::slice::from_raw_parts(base.add(threads_at).cast::<SystemExtendedThreadInfo>(), count) };
            return Ok(Some(
                threads
                    .iter()
                    .map(|t| RawThread {
                        tid: t.base.unique_thread as u32,
                        priority: t.base.priority,
                        base_priority: t.base.base_priority,
                        state: t.base.thread_state,
                        wait_reason: t.base.wait_reason,
                        cpu_time: (t.base.user_time + t.base.kernel_time).max(0) as u64,
                        context_switches: t.base.context_switches,
                        start_address: thread_start(pid, t).unwrap_or_default() as u64,
                    })
                    .collect(),
            ));
        }
        if info.next_entry_offset == 0 {
            return Ok(None);
        }
        offset += info.next_entry_offset as usize;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_the_64_bit_abi() {
        assert_eq!(size_of::<SystemProcessInfo>(), 256);
        assert_eq!(size_of::<SystemThreadInfo>(), 80);
        assert_eq!(std::mem::offset_of!(SystemThreadInfo, thread_state), 0x44);
    }

    #[test]
    fn own_process_has_threads_handles_and_is_running() {
        let me = std::process::id();
        let procs = ProcessQuery::default().query().unwrap();
        let p = procs.iter().find(|p| p.pid == me).expect("快照里应有本进程");
        assert!(p.threads >= 1 && p.handles > 0, "{p:?}");
        assert!(p.working_set > 0 && p.peak_working_set >= p.working_set && p.commit > 0, "{p:?}");
        assert!(!p.suspended);
        // CI 的执行器可能以非正常优先级运行测试，按本进程实际的优先级类核对。
        // SAFETY: 伪句柄，无需关闭。
        let class = unsafe {
            windows::Win32::System::Threading::GetPriorityClass(windows::Win32::System::Threading::GetCurrentProcess())
        };
        let expected = match class {
            0x40 => 4,
            0x4000 => 6,
            0x8000 => 10,
            0x80 => 13,
            0x100 => 24,
            _ => 8,
        };
        assert_eq!(p.base_priority, expected, "基本优先级应与本进程的优先级类 {class:#x} 一致");
    }

    #[test]
    fn process_created_suspended_is_reported_suspended() {
        use std::os::windows::process::CommandExt;
        const CREATE_SUSPENDED: u32 = 0x4;
        let mut child = std::process::Command::new("ping.exe")
            .args(["-n", "30", "127.0.0.1"])
            .creation_flags(CREATE_SUSPENDED)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let procs = ProcessQuery::default().query().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        let p = procs.iter().find(|p| p.pid == child.id()).expect("快照里应有子进程");
        assert!(p.suspended, "{p:?}");
    }

    #[test]
    fn suspended_means_every_thread_waits_for_suspension() {
        let t = |state, reason| SystemThreadInfo {
            kernel_time: 0,
            user_time: 0,
            create_time: 0,
            wait_time: 0,
            start_address: 0,
            unique_process: 0,
            unique_thread: 0,
            priority: 0,
            base_priority: 0,
            context_switches: 0,
            thread_state: state,
            wait_reason: reason,
        };
        assert!(all_suspended(&[t(5, 5), t(5, 5)]));
        assert!(!all_suspended(&[t(5, 5), t(5, 6)]));
        assert!(!all_suspended(&[t(2, 0)]));
        assert!(!all_suspended(&[]));
    }
}
