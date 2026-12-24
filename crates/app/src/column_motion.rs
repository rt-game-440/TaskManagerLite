//! 拖动表头换列的动画：每列相对静止位置的偏移由临界阻尼弹簧拉回 0，被拖的列跟随指针。
//!
//! 静止位置由 `tables.rs` 的列顺序与列宽决定。换位时把静止位置的变化量加进偏移，画面上的位置不变，
//! 速度也保留，所以动画中途反复换位、再次抓起或取消都从当前状态接着走，不会跳变。

use std::rc::Rc;

use slint::{Model, VecModel};

use crate::ColumnMotion;
use crate::tables::Table;

/// 弹簧角频率（1/秒）：约 0.2 秒走完 95% 的路程，无过冲。
const OMEGA: f32 = 25.0;
/// 松手时继承的指针速度上限（像素/秒），避免甩动后冲过目标太远。
const MAX_RELEASE: f32 = 1500.0;
/// 指针停下超过这个时间（秒）后松手，不再继承速度。
const STALE: f32 = 0.05;
/// 被拖的列离落点不足这个距离后才开始放下，此时已不压着旁边的列，淡出底色不会透出它们。
const LAND: f32 = 4.0;
/// 模型的行数，不少于进程列表的全部列。
const MAX_COLUMNS: usize = 48;

/// 向目标收敛的临界阻尼弹簧，按解析解推进，结果与帧间隔无关。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Spring {
    x: f32,
    v: f32,
}

impl Spring {
    fn step(&mut self, target: f32, dt: f32, tolerance: f32) {
        let d = self.x - target;
        let k = self.v + OMEGA * d;
        let e = (-OMEGA * dt).exp();
        self.x = target + (d + k * dt) * e;
        self.v = (self.v - OMEGA * k * dt) * e;
        if (self.x - target).abs() < tolerance && self.v.abs() < tolerance * OMEGA {
            *self = Self { x: target, v: 0.0 };
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Column {
    offset: Spring,
    lift: Spring,
}

#[derive(Debug, Clone, PartialEq)]
struct Drag {
    column: usize,
    /// 指针在表格内容坐标中的位置，以及它与被拖列左缘的距离。
    pointer: f32,
    grab: f32,
    velocity: f32,
    /// 距上次指针移动的时间。
    idle: f32,
    /// 拖动前的列顺序，取消时恢复。
    undo: Vec<usize>,
    page: f32,
    hidden: Option<usize>,
}

/// 一张表的换列动画状态。
pub struct Motion {
    columns: Vec<Column>,
    drag: Option<Drag>,
    pub model: Rc<VecModel<ColumnMotion>>,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            columns: vec![Column::default(); MAX_COLUMNS],
            drag: None,
            model: Rc::new(VecModel::from(vec![ColumnMotion::default(); MAX_COLUMNS])),
        }
    }
}

impl Motion {
    /// 被拖的列与指针位置。
    pub fn dragging(&self) -> Option<(usize, f32)> {
        self.drag.as_ref().map(|d| (d.column, d.pointer))
    }

    /// 指针拖着第 `column` 列移到 `pointer`；第一次调用即抓起。`dt` 为距上次移动的秒数。返回列顺序是否改变。
    pub fn drag(&mut self, t: &mut Table, column: usize, pointer: f32, dt: f32, page: f32, hidden: Option<usize>) -> bool {
        // 首列固定在最左。
        if column == 0 || column >= t.columns.len() || Some(column) == hidden || !pointer.is_finite() {
            return false;
        }
        match &mut self.drag {
            Some(d) if d.column == column => {
                if dt > 0.0 {
                    // 鼠标上报间隔很短且不均匀，平滑约 20 毫秒再作为松手速度。
                    let k = 1.0 - (-dt / 0.02).exp();
                    d.velocity += ((pointer - d.pointer) / dt - d.velocity) * k;
                }
                d.pointer = pointer;
                d.idle = 0.0;
            }
            _ => {
                let left = t.lefts(&t.widths(page, hidden))[column] + self.columns[column].offset.x;
                let undo = t.order.clone();
                self.drag = Some(Drag { column, pointer, grab: pointer - left, velocity: 0.0, idle: 0.0, undo, page, hidden });
            }
        }
        self.follow(t, page, hidden)
    }

    /// 自动横向滚动：指针不动、内容移过 `dx`。返回列顺序是否改变。
    pub fn scrolled(&mut self, t: &mut Table, dx: f32, page: f32, hidden: Option<usize>) -> bool {
        let Some(d) = &mut self.drag else { return false };
        d.pointer += dx;
        self.follow(t, page, hidden)
    }

    /// 让被拖的列贴住指针；越过相邻列的中线就换位。
    fn follow(&mut self, t: &mut Table, page: f32, hidden: Option<usize>) -> bool {
        let Some(d) = &mut self.drag else { return false };
        (d.page, d.hidden) = (page, hidden);
        let (column, at) = (d.column, d.pointer - d.grab);
        let widths = t.widths(page, hidden);
        let before = t.lefts(&widths);
        let end: f32 = widths.iter().sum();
        let left = at.min(end - widths[column]).max(widths[0]);
        let mut rest: Vec<usize> = t.order.iter().copied().filter(|&i| i != column).collect();
        // 其余可见列紧挨着排开时，被拖列的左缘越过几列的中线，就排在几列之后。隐藏列跟着它前面的列。
        let mut x = widths[0];
        let mut slot = 1;
        for (k, &i) in rest.iter().enumerate().skip(1) {
            if Some(i) == hidden {
                continue;
            }
            if left <= x + widths[i] / 2.0 {
                break;
            }
            x += widths[i];
            slot = k + 1;
        }
        // 位置没变时保持原顺序，隐藏列不会被悄悄挪动。
        let visible = |o: &[usize]| -> Vec<usize> { o.iter().copied().filter(|&i| Some(i) != hidden).collect() };
        rest.insert(slot, column);
        let moved = visible(&rest) != visible(&t.order);
        if moved {
            self.reorder(t, rest, &before, &widths);
        }
        self.columns[column].offset = Spring { x: left - t.lefts(&widths)[column], v: 0.0 };
        self.publish();
        moved
    }

    /// 改变列顺序，同时补偿偏移，让每列留在画面上的原位置。
    fn reorder(&mut self, t: &mut Table, order: Vec<usize>, before: &[f32], widths: &[f32]) {
        t.order = order;
        for ((c, old), new) in self.columns.iter_mut().zip(before).zip(t.lefts(widths)) {
            c.offset.x += old - new;
        }
    }

    /// 松手：被拖的列带着指针的速度滑到落点。
    pub fn release(&mut self) {
        if let Some(d) = self.drag.take() {
            let v = if d.idle > STALE { 0.0 } else { d.velocity };
            self.columns[d.column].offset.v = v.clamp(-MAX_RELEASE, MAX_RELEASE);
            self.publish();
        }
    }

    /// 取消：恢复拖动前的顺序，各列从当前位置滑回。返回列顺序是否改变。
    pub fn cancel(&mut self, t: &mut Table) -> bool {
        let Some(d) = self.drag.take() else { return false };
        let widths = t.widths(d.page, d.hidden);
        let before = t.lefts(&widths);
        let changed = d.undo != t.order;
        self.reorder(t, d.undo, &before, &widths);
        self.publish();
        changed
    }

    /// 立即停在静止位置：显示的列增减时，列序号已经变了。
    pub fn settle(&mut self) {
        self.drag = None;
        self.columns.fill(Column::default());
        self.publish();
    }

    /// 推进 `dt` 秒。返回是否还有列在动。`animate` 为假（系统关闭了动画效果）时直接到位。
    pub fn step(&mut self, dt: f32, animate: bool) -> bool {
        let held = self.drag.as_ref().map(|d| d.column);
        if let Some(d) = &mut self.drag {
            d.idle += dt;
        }
        let mut moving = false;
        for (i, c) in self.columns.iter_mut().enumerate() {
            let held = held == Some(i);
            if !animate {
                *c = Column {
                    offset: if held { c.offset } else { Spring::default() },
                    lift: Spring { x: f32::from(held), v: 0.0 },
                };
                continue;
            }
            if !held {
                c.offset.step(0.0, dt, 0.1);
            }
            // 还没滑到落点时保持浮起。
            let lift = if held { 1.0 } else if c.offset.x.abs() > LAND { c.lift.x } else { 0.0 };
            c.lift.step(lift, dt, 0.01);
            moving |= (!held && c.offset != Spring::default()) || c.lift != Spring { x: f32::from(held), v: 0.0 };
        }
        self.publish();
        moving
    }

    fn publish(&self) {
        let held = self.drag.as_ref().map(|d| d.column);
        for (i, c) in self.columns.iter().enumerate() {
            let level = if held == Some(i) { 2 } else if c.lift.x > 0.0 { 1 } else { 0 };
            let row = ColumnMotion { offset: c.offset.x, lift: c.lift.x.clamp(0.0, 1.0), level };
            if self.model.row_data(i).as_ref() != Some(&row) {
                self.model.set_row_data(i, row);
            }
        }
    }
}

/// Windows 设置里的“动画效果”是否开启。
pub fn animations_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut on = windows::core::BOOL(1);
    // SAFETY: 该参数要求 pvParam 指向一个 BOOL，`on` 在调用期间有效。
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
    };
    ok.is_err() || on.as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tables::{PID, Tables, PROCESS, blank};

    const PAGE: f32 = 900.0;
    const DT: f32 = 0.008;

    /// 各列当前画在哪里。
    fn shown(m: &Motion, t: &Table, hidden: Option<usize>) -> Vec<f32> {
        t.lefts(&t.widths(PAGE, hidden)).iter().zip(&m.columns).map(|(l, c)| l + c.offset.x).collect()
    }

    #[test]
    fn 弹簧不过冲且与帧间隔无关() {
        let (mut fine, mut coarse) = (Spring { x: 100.0, v: 0.0 }, Spring { x: 100.0, v: 0.0 });
        for _ in 0..25 {
            let last = fine.x;
            fine.step(0.0, 0.008, 0.0);
            assert!(fine.x >= 0.0 && fine.x <= last);
        }
        coarse.step(0.0, 0.2, 0.0);
        assert!((fine.x - coarse.x).abs() < 0.01 && fine.x < 5.0, "0.2 秒走完 95%：{}", fine.x);
    }

    #[test]
    fn 越过中线才换位且首列固定() {
        let (_, mut t) = blank("services").unwrap();
        let mut m = Motion::default();
        let w = t.widths(PAGE, None);
        let l = t.lefts(&w);
        assert!(!m.drag(&mut t, 0, 5.0, 0.0, PAGE, None) && m.dragging().is_none(), "首列不能拖");
        // 状态列（3）往左越过显示名称列（2）的中线。
        m.drag(&mut t, 3, l[3] + 5.0, 0.0, PAGE, None);
        assert!(!m.drag(&mut t, 3, l[3] + 5.0 - w[2] / 2.0 + 1.0, DT, PAGE, None));
        assert!(m.drag(&mut t, 3, l[3] + 5.0 - w[2] / 2.0 - 1.0, DT, PAGE, None));
        assert_eq!(t.order, [0, 1, 3, 2, 4, 5]);
        // 一次跨过多列；拖到最左也越不过首列，拖到最右停在末尾。
        m.drag(&mut t, 3, -5000.0, DT, PAGE, None);
        assert_eq!(t.order, [0, 3, 1, 2, 4, 5]);
        assert_eq!(shown(&m, &t, None)[3], w[0]);
        m.drag(&mut t, 3, 5000.0, DT, PAGE, None);
        assert_eq!(t.order, [0, 1, 2, 4, 5, 3]);
        assert!(m.cancel(&mut t));
        assert_eq!(t.order, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn 隐藏列不参与换位也不被挪动() {
        let mut all = Tables::default();
        let t = all.get_mut(PROCESS).unwrap();
        let mut m = Motion::default();
        let l = t.lefts(&t.widths(PAGE, Some(PID)));
        assert!(!m.drag(t, PID, 300.0, 0.0, PAGE, Some(PID)));
        m.drag(t, 2, l[2] + 5.0, 0.0, PAGE, Some(PID));
        assert!(!m.drag(t, 2, l[2] + 9.0, DT, PAGE, Some(PID)));
        assert_eq!(t.order, [0, 1, 2, 3, 4]);
        assert!(m.drag(t, 2, 5000.0, DT, PAGE, Some(PID)));
        assert_eq!(t.order, [0, 1, 3, 4, 2]);
    }

    /// 中途换位、松手、再抓起、改抓另一列、取消：画面位置始终连续，其余列的速度也连续。
    #[test]
    fn 任何时刻打断都没有跳变() {
        let (_, mut t) = blank("services").unwrap();
        let mut m = Motion::default();
        let l = t.lefts(&t.widths(PAGE, None));
        // 不经过时间推进的操作前后，所有没被抓住的列位置、速度都不变。
        fn check(m: &mut Motion, t: &mut Table, held: Option<usize>, f: impl FnOnce(&mut Motion, &mut Table)) {
            let (at, v): (Vec<f32>, Vec<f32>) = (shown(m, t, None), m.columns.iter().map(|c| c.offset.v).collect());
            f(m, t);
            for (i, now) in shown(m, t, None).into_iter().enumerate().filter(|(i, _)| Some(*i) != held) {
                assert!((now - at[i]).abs() < 0.01, "第 {i} 列跳了 {}", now - at[i]);
                assert_eq!(m.columns[i].offset.v, v[i], "第 {i} 列速度突变");
            }
        }
        let run = |m: &mut Motion, n: usize| (0..n).for_each(|_| { m.step(DT, true); });
        check(&mut m, &mut t, None, |m, t| { m.drag(t, 1, l[1] + 20.0, 0.0, PAGE, None); });
        // 来回快拖，每次只推进几帧，动画远没有结束。
        for x in [400.0, 150.0, 700.0, 200.0, 850.0, 420.0] {
            check(&mut m, &mut t, Some(1), |m, t| { m.drag(t, 1, x, DT, PAGE, None); });
            assert!(m.columns.iter().any(|c| c.offset.x != 0.0));
            run(&mut m, 3);
        }
        // 松手只给被拖的列一个速度，不改位置。
        check(&mut m, &mut t, Some(1), |m, _| m.release());
        run(&mut m, 4);
        // 落定途中再次抓起：从当前位置拿起。
        let x = shown(&m, &t, None)[1] + 30.0;
        let before = shown(&m, &t, None);
        m.drag(&mut t, 1, x, 0.0, PAGE, None);
        assert!((shown(&m, &t, None)[1] - before[1]).abs() < 0.01);
        m.release();
        run(&mut m, 2);
        // 上一列还在滑，就去抓另一列，再取消。
        let x = shown(&m, &t, None)[4] + 10.0;
        check(&mut m, &mut t, Some(4), |m, t| { m.drag(t, 4, x, 0.0, PAGE, None); });
        check(&mut m, &mut t, Some(4), |m, t| { m.drag(t, 4, 180.0, DT, PAGE, None); });
        run(&mut m, 3);
        let order = m.drag.as_ref().unwrap().undo.clone();
        let held = shown(&m, &t, None)[4];
        check(&mut m, &mut t, None, |m, t| { m.cancel(t); });
        assert!((shown(&m, &t, None)[4] - held).abs() < 0.01);
        assert_eq!(t.order, order);
        // 逐帧推进，最终完全静止；单帧位移不超过弹簧允许的速度。
        let mut last = shown(&m, &t, None);
        let mut frames = 0;
        while m.step(DT, true) {
            let now = shown(&m, &t, None);
            assert!(now.iter().zip(&last).all(|(a, b)| (a - b).abs() < 90.0));
            last = now;
            frames += 1;
            assert!(frames < 150, "动画应在约 1 秒内结束");
        }
        assert!(m.columns.iter().all(|c| *c == Column::default()));
        assert!(m.model.iter().all(|c| c == ColumnMotion::default()));
    }

    #[test]
    fn 关闭系统动画时直接到位() {
        let (_, mut t) = blank("services").unwrap();
        let mut m = Motion::default();
        m.drag(&mut t, 1, 180.0, 0.0, PAGE, None);
        m.drag(&mut t, 1, 800.0, DT, PAGE, None);
        assert!(!m.step(DT, false));
        assert!(m.columns.iter().enumerate().all(|(i, c)| i == 1 || *c == Column::default()));
        m.release();
        assert!(!m.step(DT, false));
        assert!(m.columns.iter().all(|c| *c == Column::default()));
    }
}
