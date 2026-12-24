//! PDH 查询与计数器读取。句柄只由所属的探针在采样线程内使用。
//! 打开失败如何降级、哪些读数算无效由各调用方决定。

use windows::Win32::System::Performance::*;
use windows::core::PCWSTR;

use crate::win::wide;

/// PDH 查询；关闭时连同其下的计数器一起释放。
pub(crate) struct Query(PDH_HQUERY);

impl Drop for Query {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.0);
        }
    }
}

impl Query {
    pub(crate) fn open() -> Result<Self, u32> {
        let mut query = PDH_HQUERY::default();
        let status = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
        if status != 0 {
            return Err(status);
        }
        Ok(Self(query))
    }

    /// 按英文名添加计数器（中文系统上本地化计数器名不同）。
    pub(crate) fn counter(&self, path: &str) -> Result<PDH_HCOUNTER, u32> {
        let path = wide(path);
        let mut counter = PDH_HCOUNTER::default();
        let status = unsafe { PdhAddEnglishCounterW(self.0, PCWSTR(path.as_ptr()), 0, &mut counter) };
        if status != 0 {
            return Err(status);
        }
        Ok(counter)
    }

    pub(crate) fn collect(&mut self) -> Result<(), u32> {
        let status = unsafe { PdhCollectQueryData(self.0) };
        if status != 0 {
            return Err(status);
        }
        Ok(())
    }
}

/// 单实例计数器的当前值；格式化失败时为 `None`。
pub(crate) fn counter_value(counter: PDH_HCOUNTER) -> Option<f64> {
    unsafe {
        let mut v = PDH_FMT_COUNTERVALUE::default();
        (PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, None, &mut v) == 0).then(|| v.Anonymous.doubleValue)
    }
}

/// 通配计数器一次读出的全部实例，未做任何过滤。
pub(crate) struct CounterArray {
    // 项目数组与它们指向的实例名都在这块缓冲区内；u64 保证对齐。
    buf: Vec<u64>,
    count: usize,
}

impl CounterArray {
    pub(crate) fn items(&self) -> &[PDH_FMT_COUNTERVALUE_ITEM_W] {
        if self.count == 0 {
            return &[];
        }
        // SAFETY: PDH 成功时在缓冲区开头写入 count 个项目。
        unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast(), self.count) }
    }
}

pub(crate) fn counter_array(counter: PDH_HCOUNTER) -> Result<CounterArray, u32> {
    unsafe {
        let (mut bytes, mut count) = (0, 0);
        let status = PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, None);
        if status != PDH_MORE_DATA && status != 0 {
            return Err(status);
        }
        if bytes == 0 {
            return Ok(CounterArray { buf: Vec::new(), count: 0 });
        }
        let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
        let status =
            PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, Some(buf.as_mut_ptr().cast()));
        if status != 0 {
            return Err(status);
        }
        Ok(CounterArray { buf, count: count as usize })
    }
}

/// 通配计数器的有效读数（实例名, 值）：丢掉状态异常、非有限和负值的实例。
/// 有实例但全部无效时返回错误。
pub(crate) fn counter_rows(counter: PDH_HCOUNTER) -> Result<Vec<(String, f64)>, u32> {
    let array = counter_array(counter)?;
    let items = array.items();
    let rows: Vec<_> = items
        .iter()
        .filter_map(|v| {
            if v.FmtValue.CStatus > 1 {
                return None;
            }
            // SAFETY: 按 PDH_FMT_DOUBLE 读取；实例名指向 array 的缓冲区内。
            let value = unsafe { v.FmtValue.Anonymous.doubleValue };
            (value.is_finite() && value >= 0.0).then(|| unsafe { v.szName.to_string() }.ok().map(|n| (n, value))).flatten()
        })
        .collect();
    if rows.is_empty() && !items.is_empty() {
        let code = items[0].FmtValue.CStatus;
        return Err(if code > 1 { code } else { PDH_INVALID_DATA });
    }
    Ok(rows)
}
