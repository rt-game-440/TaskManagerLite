//! 进程页资源占用底色的分档：数值 → 档位 0–4，颜色见 theme.slint 的 `Theme.heat-level`。
//! 分档线与色值记录在 `docs/design/配色.md`，三处需同步修改。

use tml_core::{DetailColumn, Process, Totals};


/// 不填色：该列不表示当前占用，或没有读数。
pub const NONE: i32 = -1;

const MB: u64 = 1024 * 1024;

fn level<T: PartialOrd>(value: T, bounds: [T; 4]) -> i32 {
    bounds.iter().filter(|b| value >= **b).count() as i32
}

/// 单个进程的 CPU / GPU 占用百分比。
pub fn percent(v: f32) -> i32 {
    // 与单元格文字一样保留一位小数后再分档，显示“10.0%”就按 10% 算。
    level((f64::from(v) * 10.0).round_ties_even() / 10.0, [1.0, 10.0, 25.0, 50.0])
}

/// 内存类字节数。
pub fn memory(bytes: u64) -> i32 {
    level(bytes, [50 * MB, 200 * MB, 500 * MB, 1536 * MB])
}

/// 磁盘速率，字节/秒。
pub fn disk(rate: f64) -> i32 {
    const M: f64 = MB as f64;
    level(rate, [0.1 * M, 2.0 * M, 10.0 * M, 40.0 * M])
}

/// 网络速率，字节/秒；按界面显示的 Mbps 分档。
pub fn network(rate: f64) -> i32 {
    level(rate * 8.0 / 1_000_000.0, [1.0, 20.0, 100.0, 300.0])
}

/// 表头的整机占用百分比。
pub fn total(v: Option<f64>) -> i32 {
    // 按表头显示的整数分档（与 `header_totals::text` 的取整一致），数字和颜色不打架。
    v.map_or(NONE, |v| level(v.round_ties_even(), [30.0, 50.0, 70.0, 90.0]))
}

/// “详细信息”列的档位，取值口径与 `details::cell` 一致。
pub fn detail(p: &Process, column: DetailColumn, totals: Option<&Totals>) -> i32 {
    let n = &p.counters;
    match column {
        DetailColumn::Gpu => totals.map_or(p.gpu_usage, |t| t.gpu_usage).map_or(NONE, percent),
        DetailColumn::Network => totals.map_or(p.net_rate, |t| t.net_rate).map_or(NONE, network),
        DetailColumn::WorkingSet => memory(n.working_set),
        DetailColumn::Commit => memory(n.commit),
        _ => NONE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_belong_to_the_higher_level() {
        assert_eq!([0.0, 0.9, 1.0, 10.0, 25.0, 50.0, 100.0].map(percent), [0, 0, 1, 2, 3, 4, 4]);
        assert_eq!([0, 50 * MB - 1, 50 * MB, 200 * MB, 500 * MB, 1536 * MB].map(memory), [0, 0, 1, 2, 3, 4]);
        let m = MB as f64;
        assert_eq!([0.0, 0.1 * m, 2.0 * m, 10.0 * m, 40.0 * m].map(disk), [0, 1, 2, 3, 4]);
        // 125 000 字节/秒 = 1 Mbps。
        assert_eq!([0.0, 125_000.0, 2_500_000.0, 12_500_000.0, 37_500_000.0].map(network), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn header_totals_have_their_own_bounds() {
        assert_eq!([0.0, 30.0, 50.0, 70.0, 90.0].map(|v| total(Some(v))), [0, 1, 2, 3, 4]);
        assert_eq!(total(None), NONE);
        // 显示“30%”“90%”时就用对应档位的颜色。
        assert_eq!([29.4, 29.6, 89.6].map(|v| total(Some(v))), [0, 1, 4]);
    }
}
