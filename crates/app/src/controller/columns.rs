//! 进程列表的“详细信息”列：列选择、列宽，以及静态信息（用户名、路径等）的按需读取。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicBool, Ordering};

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use tml_core::{DetailColumn, SortKey};

use super::{Controller, State};
use crate::column_motion::{Motion, animations_enabled};
use crate::sampling::Command;
use crate::details::{self, InfoWorker, SigWorker, Shown, needs_eco, needs_gpu, needs_services};
use crate::tables::{self, Table, Tables};
use crate::{AppWindow, Columns, DetailChoice, DetailHeader, Page, TableLayout};

/// 详细信息列在排序序号中的起点：序号 = 100 + 列在 `DetailColumn::ALL` 中的位置。
pub const SORT_BASE: i32 = 100;

pub fn sort_index(c: DetailColumn) -> i32 {
    SORT_BASE + DetailColumn::ALL.iter().position(|&x| x == c).unwrap_or(0) as i32
}

pub fn sort_column(i: i32) -> Option<DetailColumn> {
    let i = usize::try_from(i.checked_sub(SORT_BASE)?).ok()?;
    DetailColumn::ALL.get(i).copied()
}

/// 显示或隐藏一列：新显示的列追加在最右侧，使用默认宽度。
pub fn toggle(shown: &mut Vec<Shown>, column: DetailColumn) {
    if let Some(i) = shown.iter().position(|s| s.column == column) {
        shown.remove(i);
    } else {
        shown.push(Shown {
            column,
            width: details::default_width(column),
        });
    }
}

/// 隐藏了正在排序的列时，回到默认的按 CPU 降序。返回是否改动了排序。
pub fn fix_sort(state_sort: &mut SortKey, descending: &mut bool, shown: &[Shown]) -> bool {
    match *state_sort {
        SortKey::Detail(c) if !shown.iter().any(|s| s.column == c) => {
            *state_sort = SortKey::Cpu;
            *descending = true;
            true
        }
        _ => false,
    }
}

/// 原地更新模型：行数不变时只改有变化的行。整体换模型会让界面重建表头，正在拖动的分隔线随之失效。
fn assign<T: Clone + PartialEq + 'static>(m: &VecModel<T>, v: Vec<T>) {
    if m.row_count() != v.len() {
        m.set_vec(v);
        return;
    }
    for (i, x) in v.into_iter().enumerate() {
        if m.row_data(i).as_ref() != Some(&x) {
            m.set_row_data(i, x);
        }
    }
}

/// 签名结果刷新通知已投递、界面线程尚未处理。
static SIG_REFRESH_QUEUED: AtomicBool = AtomicBool::new(false);

/// 是否显示了需要读取静态信息的列。
fn needs_static(shown: &[Shown]) -> bool {
    shown.iter().any(|s| s.column.needs_static())
}

/// 各表的换列动画，由同一个定时器推进；全部静止后定时器停止。
#[derive(Default)]
pub(super) struct MotionState {
    all: RefCell<Vec<(SharedString, Motion)>>,
    timer: slint::Timer,
    last_step: Cell<Option<Instant>>,
    last_move: Cell<Option<Instant>>,
    animate: Cell<bool>,
}

impl MotionState {
    fn with<R>(&self, name: &str, f: impl FnOnce(&mut Motion) -> R) -> R {
        let mut all = self.all.borrow_mut();
        let i = all.iter().position(|(n, _)| n == name).unwrap_or_else(|| {
            all.push((name.into(), Motion::default()));
            all.len() - 1
        });
        f(&mut all[i].1)
    }

    fn dragging(&self) -> Option<(SharedString, f32)> {
        self.all.borrow().iter().find_map(|(n, m)| Some((n.clone(), m.dragging()?.1)))
    }
}

/// 一张表在页面宽度 `page` 下的布局，供界面使用。
pub(super) fn layout_of(tables: &Tables, motion: &MotionState, name: SharedString, page: f32, hidden: i32) -> TableLayout {
    let table = tables.get(&name);
    let widths = table.map(|t| t.widths(page, usize::try_from(hidden).ok())).unwrap_or_default();
    TableLayout {
        lefts: ModelRc::new(VecModel::from(table.map(|t| t.lefts(&widths)).unwrap_or_default())),
        motion: motion.with(&name, |m| ModelRc::from(m.model.clone())),
        name,
        page_width: page,
        hidden,
        row_width: Table::row_width(&widths, page),
        widths: ModelRc::new(VecModel::from(widths)),
    }
}

impl Controller {
    pub(super) fn bind_columns(self: &Rc<Self>, ui: &AppWindow) {
        let cols = ui.global::<Columns>();
        let c = Rc::downgrade(self);
        cols.set_extra(ModelRc::from(self.detail_headers.clone()));
        cols.set_choices(ModelRc::from(self.detail_choices.clone()));
        cols.on_toggle_detail(move |i| {
            let Some(c) = c.upgrade() else { return };
            let Some(&column) = usize::try_from(i)
                .ok()
                .and_then(|i| DetailColumn::ALL.get(i))
            else {
                return;
            };
            c.edit_columns(|s| toggle(&mut s.details, column));
        });
        let c = Rc::downgrade(self);
        cols.on_reset_details(move || {
            if let Some(c) = c.upgrade() {
                if let Some(ui) = c.ui.upgrade() {
                    ui.global::<Columns>().set_show_pid(false);
                }
                // 同时回到自动铺满（名称列取默认宽度，四个资源列等分其余宽度）。
                if let Some(t) = c.tables.borrow_mut().get_mut(tables::PROCESS) {
                    t.auto = true;
                }
                c.edit_columns(|s| s.details = details::default_shown());
                // 可选列换成默认的一组之后再排回默认顺序。
                if let Some(t) = c.tables.borrow_mut().get_mut(tables::PROCESS) {
                    t.reset_order();
                }
                c.refresh_tables();
            }
        });
        self.bind_tables(&ui.global::<crate::Tables>());
        self.sync_columns();
    }

    /// 改动显示的列：同步表头，按需开始或停止读取静态信息，并重建列表（排序可能因此改变）。
    fn edit_columns(&self, f: impl FnOnce(&mut State)) {
        {
            let mut guard = self.state.borrow_mut();
            let s = &mut *guard;
            let gpu_before = needs_gpu(&s.details);
            let active_before = details::needs_active_gpus(&s.details);
            let eco_before = needs_eco(&s.details);
            let marks = self.settings.borrow().row_marks;
            let services_before = needs_services(&s.details) || marks;
            f(s);
            fix_sort(&mut s.opts.sort_key, &mut s.opts.descending, &s.details);
            // GPU 列只有显示时才让采样线程做进程级聚合；刚显示时会立即补采一次，尽快有值。
            let gpu_after = needs_gpu(&s.details);
            if gpu_before != gpu_after {
                self.sampler.send(Command::Gpu(gpu_after));
            }
            let active_after = details::needs_active_gpus(&s.details);
            if active_before != active_after {
                self.sampler.send(Command::ActiveGpus(active_after));
            }
            // 效率模式列同理：只有显示时才按进程读取状态。
            let eco_after = needs_eco(&s.details);
            if eco_before != eco_after {
                self.sampler.send(Command::Eco(eco_after));
            }
            // “服务”列同理：只有显示时采样线程才枚举服务（带节流缓存）。
            let services_after = needs_services(&s.details) || marks;
            if services_before != services_after {
                self.sampler.send(Command::Services(services_after));
            }
        }
        self.sync_columns();
        self.track_info();
        self.track_signatures();
        self.refresh_rows();
    }

    /// 接上列表的布局、拖动与恢复。主窗口与详情窗口各有一份 `Tables` 全局量，都由同一份列宽驱动。
    pub(super) fn bind_tables(self: &Rc<Self>, g: &crate::Tables<'_>) {
        let c = Rc::downgrade(self);
        g.on_layout(move |name, page, hidden, _| {
            c.upgrade().map(|c| layout_of(&c.tables.borrow(), &c.motion, name, page, hidden)).unwrap_or_default()
        });
        let c = Rc::downgrade(self);
        g.on_resize(move |layout, i, width| {
            if let Some(c) = c.upgrade() {
                c.edit_table(&layout, i, |t, i, page, hidden| t.resize(i, width, page, hidden));
            }
        });
        let c = Rc::downgrade(self);
        g.on_reset(move |layout, i| {
            if let Some(c) = c.upgrade() {
                c.edit_table(&layout, i, Table::reset);
            }
        });
        let c = Rc::downgrade(self);
        g.on_drag(move |layout, i, pointer| {
            if let (Some(c), Ok(i)) = (c.upgrade(), usize::try_from(i)) {
                let now = Instant::now();
                let dt = c.motion.last_move.replace(Some(now)).map_or(0.0, |t| (now - t).as_secs_f32());
                c.move_columns(&layout, |m, t, page, hidden| m.drag(t, i, pointer, dt, page, hidden));
            }
        });
        let c = Rc::downgrade(self);
        g.on_drag_scrolled(move |layout, dx| {
            if let Some(c) = c.upgrade() {
                c.move_columns(&layout, |m, t, page, hidden| m.scrolled(t, dx, page, hidden));
            }
        });
        let c = Rc::downgrade(self);
        g.on_drop(move |layout| {
            if let Some(c) = c.upgrade() {
                c.move_columns(&layout, |m, _, _, _| {
                    m.release();
                    false
                });
            }
        });
        let c = Rc::downgrade(self);
        g.on_cancel_drag(move || {
            if let Some(c) = c.upgrade() {
                c.cancel_drag();
            }
        });
        // 接上回调之前求值过的布局需要重算。
        g.set_revision(g.get_revision() + 1);
    }

    /// 一张表各列的下限，供截图与测试核对。
    pub fn column_mins(&self, name: &str) -> Vec<f32> {
        self.tables.borrow().get(name).map(|t| t.columns.iter().map(|(s, _)| s.min).collect()).unwrap_or_default()
    }

    fn edit_table(&self, layout: &TableLayout, i: i32, f: impl FnOnce(&mut Table, usize, f32, Option<usize>)) {
        let Ok(i) = usize::try_from(i) else { return };
        {
            let mut tables = self.tables.borrow_mut();
            let Some(t) = tables.get_mut(&layout.name) else { return };
            f(t, i, layout.page_width, usize::try_from(layout.hidden).ok());
            if layout.name == tables::PROCESS {
                tables.store_details(&mut self.state.borrow_mut().details);
            }
        }
        self.refresh_tables();
    }

    /// 拖动、滚动、松手或取消：`f` 返回列顺序是否改变。
    fn move_columns(self: &Rc<Self>, layout: &TableLayout, f: impl FnOnce(&mut Motion, &mut Table, f32, Option<usize>) -> bool) {
        let was = self.motion.dragging();
        // 上一张表的拖动没有正常结束（页面中途被换掉）时先收尾，同一时刻只有一处在拖。
        if let Some((name, _)) = &was
            && *name != layout.name
        {
            self.motion.with(name, Motion::settle);
        }
        let reordered = {
            let mut tables = self.tables.borrow_mut();
            let Some(t) = tables.get_mut(&layout.name) else { return };
            self.motion.with(&layout.name, |m| f(m, t, layout.page_width, usize::try_from(layout.hidden).ok()))
        };
        if reordered {
            self.refresh_tables();
        }
        self.publish_drag();
        if was.is_none() {
            self.motion.animate.set(animations_enabled());
        }
        self.run_motion();
    }

    /// 取消当前拖动，恢复拖动前的列顺序。
    fn cancel_drag(&self) {
        let Some((name, _)) = self.motion.dragging() else { return };
        let changed = {
            let mut tables = self.tables.borrow_mut();
            tables.get_mut(&name).is_some_and(|t| self.motion.with(&name, |m| m.cancel(t)))
        };
        if changed {
            self.refresh_tables();
        }
        self.publish_drag();
    }

    /// 这张表是否还在屏幕上。拖动中表格被移除（详情窗口的进程退出、弹层或窗口关闭、切页）时，
    /// 表头收不到松手事件，要靠这个判断来收尾，否则按键会一直被拖动状态拦住。
    fn table_shown(&self, name: &str) -> bool {
        let Some(ui) = self.ui.upgrade() else { return false };
        let page = ui.get_page();
        match name {
            tables::PROCESS => page == Page::Processes,
            "startup" => page == Page::Startup,
            "services" => page == Page::Services,
            "connections" => page == Page::Connections,
            "gpu_memory" => ui.global::<crate::GpuMemoryData>().get_open(),
            _ => {
                let tab = match name {
                    tables::MODULES => 0,
                    "threads" => 1,
                    _ => 2,
                };
                self.details.shows_tab(tab)
            }
        }
    }

    /// 告诉界面哪张表正在拖动、指针在哪：表头据此自动横向滚动，Esc 据此取消。
    fn publish_drag(&self) {
        let (name, pointer) = self.motion.dragging().unwrap_or_default();
        if name.is_empty() {
            self.motion.last_move.set(None);
        }
        self.each_tables(|g| {
            g.set_dragging(name.clone());
            g.set_drag_pointer(pointer);
        });
    }

    /// 让动画定时器运转；已在运转时保持原来的节拍。
    fn run_motion(self: &Rc<Self>) {
        if self.motion.timer.running() {
            return;
        }
        self.motion.last_step.set(Some(Instant::now()));
        let c = Rc::downgrade(self);
        // 位置按实际经过的时间推算，间隔取得比一帧短，高刷新率屏幕上也连贯。
        self.motion.timer.start(slint::TimerMode::Repeated, Duration::from_millis(8), move || {
            if let Some(c) = c.upgrade() {
                let now = Instant::now();
                let last = c.motion.last_step.replace(Some(now)).unwrap_or(now);
                // 界面偶尔卡住时不把整段时间一次跳完。
                c.step_motion((now - last).as_secs_f32().min(0.032), c.motion.animate.get());
            }
        });
    }

    /// 推进全部换列动画；都静止后停下定时器。
    pub(super) fn step_motion(&self, dt: f32, animate: bool) {
        if let Some((name, _)) = self.motion.dragging()
            && !self.table_shown(&name)
        {
            self.cancel_drag();
        }
        let mut moving = false;
        for (_, m) in self.motion.all.borrow_mut().iter_mut() {
            moving |= m.step(dt, animate);
        }
        // 拖动中也要计时，才知道松手前指针是否已停住。
        if !moving && self.motion.dragging().is_none() {
            self.motion.timer.stop();
        }
    }

    /// 主窗口与详情窗口各有一份 `Tables` 全局量。
    fn each_tables(&self, f: impl Fn(crate::Tables<'_>)) {
        if let Some(ui) = self.ui.upgrade() {
            f(ui.global());
        }
        if let Some(w) = self.details.window.borrow().as_ref() {
            f(w.global());
        }
    }

    /// 列宽、列顺序或列的增减之后，让所有窗口重算表格布局。
    fn refresh_tables(&self) {
        self.each_tables(|g| g.set_revision(g.get_revision() + 1));
    }

    /// 进程列表各列从左到右的顺序，元素为列序号（含隐藏的 PID）。
    pub(super) fn process_order(&self) -> Vec<usize> {
        self.tables.borrow().get(tables::PROCESS).map(|t| t.order.clone()).unwrap_or_default()
    }

    /// 把显示中的列与列选择菜单的选项写入界面。
    pub(super) fn sync_columns(&self) {
        let s = self.state.borrow();
        self.tables.borrow_mut().set_details(&s.details);
        // 列序号变了，未完成的换列动画直接到位。
        self.motion.with(tables::PROCESS, Motion::settle);
        self.publish_drag();
        let headers: Vec<DetailHeader> = s
            .details
            .iter()
            .map(|d| DetailHeader {
                title: details::title(d.column).into(),
                right: details::right_aligned(d.column),
                active_gpus: d.column == DetailColumn::ActiveGpus,
                sort: sort_index(d.column),
                total: match d.column {
                    DetailColumn::Gpu => 1,
                    DetailColumn::Network => 2,
                    _ => 0,
                },
            })
            .collect();
        assign(&self.detail_headers, headers);
        // 系统不支持效率模式时不提供这一列（它排在 ALL 末尾，下标与 `on_toggle_detail` 仍对得上）。
        let eco_ok = tml_core::eco_supported();
        let choices: Vec<DetailChoice> = DetailColumn::ALL
            .iter()
            .filter(|&&c| eco_ok || c != DetailColumn::EcoMode)
            .map(|&c| DetailChoice {
                title: details::title(c).into(),
                shown: s.details.iter().any(|d| d.column == c),
            })
            .collect();
        assign(&self.detail_choices, choices);
        drop(s);
        self.refresh_tables();
    }

    /// 显示了静态信息列时，把新出现的进程交给后台读取；不再显示时释放缓存。
    pub(super) fn track_info(&self) {
        let fresh = {
            let mut guard = self.state.borrow_mut();
            let s = &mut *guard;
            if !needs_static(&s.details) {
                s.info.clear();
                return;
            }
            s.info.track(s.snapshot.processes.iter().map(|p| p.key))
        };
        if fresh.is_empty() {
            return;
        }
        let worker = self.info_worker.get_or_init(|| {
            InfoWorker::spawn(|batch| {
                let _ = slint::invoke_from_event_loop(move || {
                    crate::CONTROLLER.with(|c| {
                        if let Some(c) = c.borrow().as_ref() {
                            c.on_info(batch);
                        }
                    })
                });
            })
        });
        worker.read(fresh);
    }

    /// 显示了“签名”列时，把还没校验的路径交给签名校验线程（列没显示就不校验）。
    pub(super) fn track_signatures(&self) {
        let batch = {
            let mut guard = self.state.borrow_mut();
            let s = &mut *guard;
            if !s.details.iter().any(|d| d.column == DetailColumn::Signature) {
                return;
            }
            s.info.pending_signatures()
        };
        if batch.is_empty() {
            return;
        }
        let worker = self.sig_worker.get_or_init(|| {
            SigWorker::spawn(|| {
                // 界面线程还没处理上一次通知时不再重复投递：启动时几百个路径的结果合并成少数几次刷新。
                if SIG_REFRESH_QUEUED.swap(true, Ordering::AcqRel) {
                    return;
                }
                let _ = slint::invoke_from_event_loop(|| {
                    SIG_REFRESH_QUEUED.store(false, Ordering::Release);
                    crate::CONTROLLER.with(|c| {
                        if let Some(c) = c.borrow().as_ref() {
                            c.refresh_rows();
                            c.dump_signatures();
                        }
                    })
                });
            })
        });
        worker.verify(batch);
    }

    /// 自动化验收钩子：环境变量 `TML_SIGNATURE_DUMP=<文件>` 时，每次签名结果刷新把已校验的进程
    /// 写成制表符分隔文本（PID、结果、签名者），路径与进程名不写入。
    fn dump_signatures(&self) {
        let Some(file) = std::env::var_os("TML_SIGNATURE_DUMP") else { return };
        let s = self.state.borrow();
        let mut out = String::new();
        for p in &s.snapshot.processes {
            let Some(sig) = p.info.as_ref().and_then(|i| i.signature.as_ref()).and_then(|x| x.get()) else { continue };
            let (kind, name) = match sig {
                tml_core::Signature::Signed(n) => ("signed", n.as_str()),
                tml_core::Signature::Unsigned => ("unsigned", ""),
                tml_core::Signature::Invalid => ("invalid", ""),
            };
            out.push_str(&format!("{}	{kind}	{name}
", p.key.pid));
        }
        let _ = std::fs::write(file, out);
    }

    /// 后台读到的一批静态信息。
    fn on_info(&self, batch: Vec<(tml_core::ProcessKey, Option<tml_core::StaticInfo>)>) {
        let changed = {
            let mut s = self.state.borrow_mut();
            let mut changed = false;
            for (key, info) in batch {
                match info {
                    Some(info) => changed |= s.info.loaded(key, info),
                    None => s.info.forget(key),
                }
            }
            changed
        };
        if changed {
            self.track_signatures();
            self.refresh_rows();
        }
    }

    /// 当前进程行详细信息单元格的底色档位，与 `detail_cells` 一一对应。
    pub(super) fn detail_levels(s: &State, p: &tml_core::Process, totals: Option<&tml_core::Totals>) -> ModelRc<i32> {
        if s.details.is_empty() {
            return ModelRc::default();
        }
        ModelRc::new(VecModel::from(
            s.details.iter().map(|d| crate::heat::detail(p, d.column, totals)).collect::<Vec<_>>(),
        ))
    }

    /// 当前进程行的详细信息单元格文字。
    pub(super) fn detail_cells(s: &State, p: &tml_core::Process, totals: Option<&tml_core::Totals>) -> ModelRc<SharedString> {
        if s.details.is_empty() {
            return ModelRc::default();
        }
        ModelRc::new(VecModel::from(
            s.details
                .iter()
                .map(|d| SharedString::from(details::cell(p, d.column, totals)))
                .collect::<Vec<_>>(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_index_round_trips() {
        for c in DetailColumn::ALL {
            assert_eq!(sort_column(sort_index(c)), Some(c));
        }
        assert_eq!(sort_column(4), None);
        assert_eq!(
            sort_column(SORT_BASE + DetailColumn::ALL.len() as i32),
            None
        );
    }

    #[test]
    fn toggling_appends_and_removes() {
        let mut v = Vec::new();
        toggle(&mut v, DetailColumn::User);
        toggle(&mut v, DetailColumn::Threads);
        assert_eq!(
            v.iter().map(|s| s.column).collect::<Vec<_>>(),
            [DetailColumn::User, DetailColumn::Threads]
        );
        assert_eq!(v[0].width, details::default_width(DetailColumn::User));
        toggle(&mut v, DetailColumn::User);
        assert_eq!(
            v.iter().map(|s| s.column).collect::<Vec<_>>(),
            [DetailColumn::Threads]
        );
    }

    #[test]
    fn hiding_sorted_column_falls_back_to_cpu() {
        let shown = vec![Shown {
            column: DetailColumn::Threads,
            width: 72.0,
        }];
        let (mut k, mut d) = (SortKey::Detail(DetailColumn::Threads), false);
        assert!(!fix_sort(&mut k, &mut d, &shown));
        assert!(fix_sort(&mut k, &mut d, &[]));
        assert_eq!((k, d), (SortKey::Cpu, true));
        let (mut k, mut d) = (SortKey::Name, false);
        assert!(!fix_sort(&mut k, &mut d, &[]));
        assert_eq!((k, d), (SortKey::Name, false));
    }
}
