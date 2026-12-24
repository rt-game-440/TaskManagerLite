//! 所有列表共用的列宽与列顺序规则：每列的下限、默认宽度，以及自动铺满、拖动与双击恢复。
//! 界面侧只有 `ui/table.slint` 一份表头与单元格，宽度与位置一律由这里算出，不在 Slint 里另写数值。
//! 拖动换列的过程与动画见 `column_motion.rs`。

use tml_core::DetailColumn;

use crate::details::{self, Shown};
use crate::settings::ColumnWidths;

/// 列宽上限（逻辑像素）。
pub const MAX_WIDTH: f32 = 1200.0;
/// 表格右侧留白，最后一列的分隔线不贴着窗口边缘。
const END_PADDING: f32 = 10.0;

/// 进程列表的表名；其余表名见 [`OTHERS`]。
pub const PROCESS: &str = "process";
/// 进程列表中排在可选列之前的基本列数量。
const PROCESS_BASE: usize = PROCESS_COLUMNS.len();
/// 基本列 PID 的序号，它可以隐藏。
#[cfg(test)]
pub const PID: usize = 1;

/// 自动铺满（用户还没拖过列宽）时，一列怎样取宽度。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fill {
    /// 保持自己的宽度。
    Fixed,
    /// 取默认宽度，地方不够时先让出空间，最窄到所给的值；双击分隔线让整张表回到自动铺满。
    Lead(f32),
    /// 与其他同类列平分剩余宽度。
    Share,
    /// 同样平分剩余宽度，但它是表格的伸缩列：双击分隔线让整张表回到自动铺满。
    Rest,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spec {
    /// 设置文件里的列名。
    pub id: &'static str,
    /// 用户能拖到的最小宽度：保证该列的常见内容仍可读。
    pub min: f32,
    pub default: f32,
    pub fill: Fill,
}

const fn spec(id: &'static str, min: f32, default: f32, fill: Fill) -> Spec {
    Spec { id, min, default, fill }
}

impl Spec {
    pub fn clamp(&self, width: f32) -> f32 {
        width.clamp(self.min, MAX_WIDTH)
    }
}

use Fill::{Fixed, Lead, Rest, Share};

/// 数值列文字两侧共留 28，文字列共留 20（见 table.slint 的 `TableCell`）；下限按“常见最长内容 + 留白”取。
pub const PROCESS_COLUMNS: [Spec; 5] = [
    spec("name", 160.0, 300.0, Lead(180.0)),
    spec("pid", 76.0, 76.0, Fixed),
    spec("cpu", 80.0, 80.0, Share),
    spec("memory", 100.0, 108.0, Share),
    spec("disk", 104.0, 108.0, Share),
];

pub const MODULES: &str = "modules";
/// 旧版设置里模块表五个可调列（名称、基址、大小、描述、公司）在 `modules` 表中的序号。
pub const LEGACY_MODULE_COLUMNS: [usize; 5] = [0, 2, 3, 4, 5];

/// 进程列表以外的表。
pub const OTHERS: [(&str, &[Spec]); 7] = [
    ("startup", &[
        spec("name", 140.0, 260.0, Rest),
        spec("publisher", 100.0, 180.0, Fixed),
        spec("state", 76.0, 80.0, Fixed),
        spec("source", 120.0, 200.0, Fixed),
    ]),
    ("services", &[
        spec("name", 100.0, 170.0, Fixed),
        spec("pid", 76.0, 76.0, Fixed),
        spec("display", 120.0, 240.0, Rest),
        spec("state", 76.0, 86.0, Fixed),
        spec("start_type", 96.0, 136.0, Fixed),
        spec("group", 90.0, 150.0, Lead(90.0)),
    ]),
    ("connections", &[
        spec("name", 130.0, 200.0, Rest),
        spec("pid", 76.0, 76.0, Fixed),
        spec("protocol", 64.0, 64.0, Fixed),
        // 放得下最长的 IPv4 地址加端口。
        spec("local", 166.0, 200.0, Rest),
        spec("remote", 166.0, 200.0, Rest),
        spec("state", 96.0, 96.0, Fixed),
    ]),
    (MODULES, &[
        spec("name", 100.0, 180.0, Fixed),
        spec("path", 160.0, 320.0, Rest),
        spec("base", 140.0, 150.0, Fixed),
        spec("size", 80.0, 90.0, Fixed),
        spec("description", 100.0, 200.0, Fixed),
        spec("company", 100.0, 160.0, Fixed),
    ]),
    ("threads", &[
        spec("tid", 76.0, 80.0, Fixed),
        spec("priority", 72.0, 80.0, Fixed),
        spec("state", 100.0, 190.0, Fixed),
        spec("cpu", 96.0, 110.0, Fixed),
        spec("start", 160.0, 240.0, Rest),
        spec("switches", 96.0, 100.0, Fixed),
    ]),
    ("handles", &[
        spec("kind", 90.0, 150.0, Fixed),
        spec("name", 160.0, 320.0, Rest),
        spec("value", 80.0, 100.0, Fixed),
        spec("access", 100.0, 110.0, Fixed),
    ]),
    ("gpu_memory", &[
        spec("name", 140.0, 320.0, Lead(160.0)),
        spec("pid", 76.0, 82.0, Fixed),
        spec("dedicated", 116.0, 128.0, Share),
        spec("shared", 116.0, 128.0, Share),
        spec("total", 116.0, 128.0, Share),
    ]),
];

/// 一张表的列宽状态。
#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub columns: Vec<(Spec, f32)>,
    /// 从左到右的显示顺序，元素为 `columns` 的序号；首列固定在最左。
    pub order: Vec<usize>,
    /// 自动铺满窗口；拖过任一分隔线后变为假，此后放不下就横向滚动、放得下右侧留空。
    pub auto: bool,
}

impl Table {
    fn new(specs: &[Spec]) -> Self {
        Self { columns: specs.iter().map(|s| (*s, s.default)).collect(), order: (0..specs.len()).collect(), auto: true }
    }

    /// 各列静止时的左缘，按列序号排列。
    pub fn lefts(&self, widths: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0; widths.len()];
        let mut x = 0.0;
        for &i in &self.order {
            out[i] = x;
            x += widths[i];
        }
        out
    }

    /// 显示顺序对应的列名，用于保存；默认顺序为 `None`。
    pub fn order_ids(&self) -> Option<Vec<&'static str>> {
        (!self.order.is_sorted()).then(|| self.order.iter().map(|&i| self.columns[i].0.id).collect())
    }

    /// 按列名恢复顺序：未知与重复的列名跳过，没提到的列排在最后。
    pub fn set_order<S: AsRef<str>>(&mut self, ids: &[S]) {
        let mut order = vec![0];
        let named = ids.iter().filter_map(|id| self.columns.iter().position(|(s, _)| s.id == id.as_ref()));
        for i in named.chain(0..self.columns.len()) {
            if !order.contains(&i) {
                order.push(i);
            }
        }
        self.order = order;
    }

    pub fn reset_order(&mut self) {
        self.order = (0..self.columns.len()).collect();
    }

    /// 各列在页面宽度 `page` 下的实际宽度；`hidden` 列为 0。
    pub fn widths(&self, page: f32, hidden: Option<usize>) -> Vec<f32> {
        let mut out: Vec<f32> =
            self.columns.iter().enumerate().map(|(i, (s, w))| if Some(i) == hidden { 0.0 } else { s.clamp(*w) }).collect();
        if !self.auto {
            return out;
        }
        let shown = |i: &usize| Some(*i) != hidden;
        let pick = |f: fn(Fill) -> bool| -> Vec<usize> {
            (0..self.columns.len()).filter(shown).filter(|&i| f(self.columns[i].0.fill)).collect()
        };
        let mut sharing = pick(|f| matches!(f, Share | Rest));
        let mut rest = page - END_PADDING - pick(|f| f == Fixed).iter().map(|&i| out[i]).sum::<f32>();
        for i in pick(|f| matches!(f, Lead(_))) {
            let s = self.columns[i].0;
            let Lead(floor) = s.fill else { continue };
            let wanted: f32 = sharing.iter().map(|&k| self.columns[k].0.default).sum();
            out[i] = (rest - wanted).clamp(floor, s.default);
            rest -= out[i];
        }
        // 平分剩余宽度；不够自己下限的列先取下限，其余列再平分。
        while !sharing.is_empty() {
            let each = rest / sharing.len() as f32;
            let short: Vec<usize> = sharing.iter().copied().filter(|&i| self.columns[i].0.min > each).collect();
            if short.is_empty() {
                for &i in &sharing {
                    out[i] = each;
                }
                break;
            }
            for &i in &short {
                out[i] = self.columns[i].0.min;
                rest -= out[i];
            }
            sharing.retain(|i| !short.contains(i));
        }
        out
    }

    /// 表格（表头与行）的宽度：至少铺满页面。平分宽度的舍入误差不算超出，否则会冒出多余的横向滚动条。
    pub fn row_width(widths: &[f32], page: f32) -> f32 {
        let total = widths.iter().sum::<f32>() + END_PADDING;
        if total <= page + 0.5 { page } else { total }
    }

    /// 把当前的实际宽度固化为设定值，之后改一列不会牵动其他列。
    fn freeze(&mut self, page: f32, hidden: Option<usize>) {
        if !self.auto {
            return;
        }
        for (i, w) in self.widths(page, hidden).into_iter().enumerate() {
            if Some(i) != hidden {
                self.columns[i].1 = self.columns[i].0.clamp(w);
            }
        }
        self.auto = false;
    }

    /// 拖动第 `i` 列的分隔线到目标宽度；到下限为止。
    pub fn resize(&mut self, i: usize, width: f32, page: f32, hidden: Option<usize>) {
        if i >= self.columns.len() || !width.is_finite() {
            return;
        }
        self.freeze(page, hidden);
        self.columns[i].1 = self.columns[i].0.clamp(width);
    }

    /// 双击第 `i` 列的分隔线：恢复默认宽度；伸缩列则让整张表回到自动铺满。
    pub fn reset(&mut self, i: usize, page: f32, hidden: Option<usize>) {
        let Some(&(s, _)) = self.columns.get(i) else { return };
        if matches!(s.fill, Lead(_) | Rest) {
            self.auto = true;
        } else {
            self.freeze(page, hidden);
            self.columns[i].1 = s.default;
        }
    }
}

/// 全部列表的列宽，由控制器持有。
pub struct Tables {
    process: Table,
    others: Vec<(&'static str, Table)>,
}

impl Default for Tables {
    fn default() -> Self {
        Self {
            process: Table::new(&PROCESS_COLUMNS),
            others: OTHERS.iter().map(|(id, specs)| (*id, Table::new(specs))).collect(),
        }
    }
}

impl Tables {
    pub fn get(&self, id: &str) -> Option<&Table> {
        if id == PROCESS { Some(&self.process) } else { self.others.iter().find(|(k, _)| *k == id).map(|(_, t)| t) }
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Table> {
        if id == PROCESS { Some(&mut self.process) } else { self.others.iter_mut().find(|(k, _)| *k == id).map(|(_, t)| t) }
    }

    /// 从设置恢复进程列表的基本列；没有保存名称列宽度表示自动铺满。
    pub fn set_process_base(&mut self, name: Option<f32>, w: ColumnWidths) {
        self.process.auto = name.is_none();
        let widths = [name.unwrap_or(PROCESS_COLUMNS[0].default), w.pid, w.cpu, w.memory, w.disk];
        for ((spec, slot), v) in self.process.columns.iter_mut().zip(widths) {
            *slot = spec.clamp(v);
        }
    }

    /// 与 [`Self::set_process_base`] 相反，用于保存。
    pub fn process_base(&self) -> (Option<f32>, ColumnWidths) {
        let w = |i: usize| self.process.columns[i].1;
        ((!self.process.auto).then(|| w(0)), ColumnWidths { pid: w(1), cpu: w(2), memory: w(3), disk: w(4) })
    }

    /// 进程列表的可选列随用户的选择增减，接在基本列之后；新增的列显示在最右侧。
    pub fn set_details(&mut self, shown: &[Shown]) {
        let order: Vec<_> = self.process.order.iter().map(|&i| self.process.columns[i].0.id).collect();
        self.process.columns.truncate(PROCESS_BASE);
        self.process.columns.extend(shown.iter().map(|d| (details::spec(d.column), d.width)));
        self.process.set_order(&order);
    }

    /// 拖动后把可选列的宽度写回显示列表。
    pub fn store_details(&self, shown: &mut [Shown]) {
        for (d, (_, w)) in shown.iter_mut().zip(&self.process.columns[PROCESS_BASE..]) {
            d.width = *w;
        }
    }

    /// 用户改动过的其他表，用于保存。
    pub fn changed(&self) -> Vec<(&'static str, Table)> {
        self.others
            .iter()
            .filter(|(_, t)| !t.auto || !t.order.is_sorted() || t.columns.iter().any(|(s, w)| *w != s.default))
            .cloned()
            .collect()
    }

    pub fn restore(&mut self, saved: &[(&'static str, Table)]) {
        for (id, t) in saved {
            if let Some(slot) = self.get_mut(id) {
                *slot = t.clone();
            }
        }
    }
}

/// 名为 `id` 的其他表的初始状态。
pub fn blank(id: &str) -> Option<(&'static str, Table)> {
    OTHERS.iter().find(|(k, _)| *k == id).map(|(k, specs)| (*k, Table::new(specs)))
}

/// “详细信息”列的规则：只有 GPU 列参与平分。
pub fn detail_fill(c: DetailColumn) -> Fill {
    if c == DetailColumn::Gpu { Share } else { Fixed }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Vec<Table> {
        let mut t = Tables::default();
        t.set_details(&DetailColumn::ALL.map(|column| Shown { column, width: details::spec(column).default }));
        std::iter::once(t.process).chain(t.others.into_iter().map(|(_, t)| t)).collect()
    }

    #[test]
    fn 每列默认宽度不低于下限且拖不过下限() {
        for table in all() {
            for i in 0..table.columns.len() {
                let s = table.columns[i].0;
                assert!(s.min >= 60.0 && s.default >= s.min && s.default <= MAX_WIDTH, "{s:?}");
                if let Lead(floor) = s.fill {
                    assert!(floor >= s.min && floor <= s.default, "{s:?}");
                }
                for (target, want) in [(-500.0, s.min), (0.0, s.min), (9999.0, MAX_WIDTH), (s.min + 7.0, s.min + 7.0)] {
                    let mut t = table.clone();
                    let before = t.widths(900.0, None);
                    t.resize(i, target, 900.0, None);
                    let after = t.widths(900.0, None);
                    assert_eq!(after[i], want, "{s:?}");
                    for k in (0..after.len()).filter(|&k| k != i) {
                        assert_eq!(after[k], before[k], "只改被拖的那一列");
                    }
                }
            }
        }
    }

    #[test]
    fn 自动铺满时用满页面且各列不低于下限() {
        for table in all() {
            for page in [0.0, 300.0, 640.0, 712.0, 864.0, 920.0, 1080.0, 1333.0, 1920.0, 5000.0] {
                let w = table.widths(page, None);
                for ((s, _), w) in table.columns.iter().zip(&w) {
                    assert!(*w >= s.min, "{s:?} 在 {page} 下为 {w}");
                }
                let total: f32 = w.iter().sum();
                assert!(total + END_PADDING >= page - 0.1, "右侧不应留空：{total} / {page}");
                let floors: f32 = table.columns.iter().zip(&w).map(|((s, _), w)| if s.fill == Fixed { *w } else { s.min.max(if let Lead(f) = s.fill { f } else { 0.0 }) }).sum();
                if floors + END_PADDING <= page {
                    assert_eq!(Table::row_width(&w, page), page, "放得下时不应出现横向滚动");
                }
            }
        }
    }

    #[test]
    fn 主页面默认列在最小窗口内不出现横向滚动() {
        for id in ["startup", "services", "connections"] {
            let (_, t) = blank(id).unwrap();
            assert_eq!(Table::row_width(&t.widths(712.0, None), 712.0), 712.0, "{id}");
        }
        let mut t = Tables::default();
        t.set_details(&details::default_shown());
        let w = t.process.widths(712.0, Some(PID));
        assert_eq!(w[PID], 0.0);
        assert_eq!(Table::row_width(&w, 712.0), 712.0);
        assert!(w[0] >= 180.0);
    }

    #[test]
    fn 列顺序按列名保存与恢复() {
        for t in all() {
            let mut ids: Vec<_> = t.columns.iter().map(|(s, _)| s.id).collect();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(ids.len(), t.columns.len(), "同一张表的列名不能重复");
        }
        let (_, mut t) = blank("startup").unwrap();
        assert_eq!(t.order_ids(), None);
        // 首列被写到后面、未知、重复、缺少的列名都能容错。
        t.set_order(&["source", "name", "nope", "source", "publisher"]);
        assert_eq!(t.order, [0, 3, 1, 2]);
        assert_eq!(t.lefts(&[10.0, 20.0, 30.0, 40.0]), [0.0, 50.0, 70.0, 10.0]);
        assert_eq!(t.order_ids().unwrap(), ["name", "source", "publisher", "state"]);
    }

    #[test]
    fn 增减可选列时保留其他列的顺序() {
        let shown = |c: &[DetailColumn]| c.iter().map(|&column| Shown { column, width: 100.0 }).collect::<Vec<_>>();
        let mut t = Tables::default();
        t.set_details(&shown(&[DetailColumn::Gpu, DetailColumn::User]));
        t.process.set_order(&["name", "user", "disk", "gpu", "cpu"]);
        t.set_details(&shown(&[DetailColumn::User, DetailColumn::Threads]));
        assert_eq!(t.process.order_ids().unwrap(), ["name", "user", "disk", "cpu", "pid", "memory", "threads"]);
    }

    #[test]
    fn 双击恢复默认宽度或自动铺满() {
        let mut t = Tables::default().process;
        t.resize(2, 300.0, 900.0, Some(PID));
        assert!(!t.auto);
        t.reset(2, 900.0, Some(PID));
        assert_eq!((t.auto, t.columns[2].1), (false, PROCESS_COLUMNS[2].default));
        t.reset(0, 900.0, Some(PID));
        assert!(t.auto);
        let (_, mut s) = blank("services").unwrap();
        s.resize(0, 400.0, 900.0, None);
        s.reset(2, 900.0, None);
        assert_eq!((s.auto, s.columns[0].1), (true, 400.0), "伸缩列回到铺满，其他列保留用户设定");
    }
}
