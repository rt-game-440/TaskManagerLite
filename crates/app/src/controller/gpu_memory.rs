//! 显存明细沿用整卡读数、同次进程快照及图标缓存。仅保存弹层当前显示的一帧。
use super::*;
use crate::{GpuMemoryData, GpuMemoryRow};
use std::cmp::Ordering;
use tml_core::{Gpu, GpuMemoryEntry, GpuMemoryRequest, GpuMemorySample};

struct Entry {
    usage: GpuMemoryEntry,
    name: String,
}

#[derive(Default)]
pub(super) struct GpuMemoryState {
    generation: Cell<u64>,
    request: RefCell<Option<GpuMemoryRequest>>,
    entries: RefCell<Vec<Entry>>,
    rows: Rc<VecModel<GpuMemoryRow>>,
    // 排序和图标异步到达时不能用后续采样的整卡读数重判异常。
    dedicated: Cell<Option<f64>>,
    shared: Cell<Option<f64>>,
}

fn compare(a: &Entry, b: &Entry, column: i32, descending: bool) -> Ordering {
    let order = |o: Ordering| if descending { o.reverse() } else { o };
    let bytes = |e: &GpuMemoryEntry| match column {
        2 => e.dedicated,
        3 => e.shared,
        _ => e.total(),
    };
    match column {
        0 => order(a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        1 => order(a.usage.key.pid.cmp(&b.usage.key.pid)),
        _ => match (bytes(&a.usage), bytes(&b.usage)) {
            (Some(x), Some(y)) => order(x.cmp(&y)),
            (x, y) => y.is_some().cmp(&x.is_some()),
        },
    }.then_with(|| a.usage.key.pid.cmp(&b.usage.key.pid))
}

fn high(value: Option<u64>, adapter: Option<f64>) -> bool {
    value.zip(adapter).is_some_and(|(v, used)| {
        v as f64 - used > (used * 0.05).max((16_u64 << 20) as f64)
    })
}

#[test]
fn gpu_memory_warning_threshold() {
    const MB: u64 = 1 << 20;
    for (used, limit) in [(32, 16), (2000, 100)] {
        let adapter = Some((used * MB) as f64);
        assert!(!high(Some((used + limit) * MB), adapter));
        assert!(high(Some((used + limit) * MB + 1), adapter));
        assert!(!high(None, adapter));
    }
    assert!(!high(Some(2000 * MB), None));
}

fn amount(value: Option<u64>) -> SharedString {
    match value {
        None => "—".into(),
        Some(v) => format::gpu_megabytes(v).into(),
    }
}

impl GpuMemoryState {
    fn summary(&self, data: &GpuMemoryData, gpus: &[Gpu], id: &str) {
        let Some((index, gpu)) = gpus.iter().enumerate().find(|(_, g)| g.id == id) else { return };
        let ratio = |used: Option<f64>, total: u64| {
            used.filter(|_| total > 0).map_or(-1.0, |v| (v / total as f64) as f32)
        };
        self.dedicated.set(gpu.dedicated);
        self.shared.set(gpu.shared);
        data.set_title(format!("GPU {index} · {}", gpu.name).into());
        data.set_dedicated(format::memory_ratio(gpu.dedicated, gpu.dedicated_total).into());
        data.set_shared(format::memory_ratio(gpu.shared, gpu.shared_total).into());
        data.set_dedicated_ratio(ratio(gpu.dedicated, gpu.dedicated_total));
        data.set_shared_ratio(ratio(gpu.shared, gpu.shared_total));
    }

    fn render(&self, data: &GpuMemoryData, icons: &IconCache<Image>, blank: &Image) {
        let mut entries = self.entries.borrow_mut();
        let (column, descending) = (data.get_sort_key(), data.get_descending());
        entries.sort_by(|a, b| compare(a, b, column, descending));
        // 保留 ListView 的模型，进程增减只调整尾部，不重置滚动位置。
        for (i, entry) in entries.iter().enumerate() {
            let e = entry.usage;
            let row = GpuMemoryRow {
                name: entry.name.as_str().into(),
                icon: icons.icon_or_default(Some(e.key)).unwrap_or(blank).clone(),
                pid: e.key.pid.to_string().into(),
                dedicated: amount(e.dedicated),
                shared: amount(e.shared),
                total: amount(e.total()),
                dedicated_high: high(e.dedicated, self.dedicated.get()),
                shared_high: high(e.shared, self.shared.get()),
            };
            if let Some(old) = self.rows.row_data(i) {
                if old != row { self.rows.set_row_data(i, row); }
            } else {
                self.rows.push(row);
            }
        }
        while self.rows.row_count() > entries.len() {
            self.rows.remove(self.rows.row_count() - 1);
        }
    }
}

impl Controller {
    pub(super) fn bind_gpu_memory(self: &Rc<Self>, ui: &AppWindow) {
        let data = ui.global::<GpuMemoryData>();
        data.set_rows(ModelRc::from(self.gpu_memory.rows.clone()));
        let weak = Rc::downgrade(self);
        data.on_show(move || {
            if let Some(c) = weak.upgrade() { c.open_gpu_memory(); }
        });
        let weak = Rc::downgrade(self);
        data.on_close(move || {
            let Some(c) = weak.upgrade() else { return };
            let m = &c.gpu_memory;
            if m.request.take().is_none() { return; }
            c.sampler.send(Command::GpuMemory(None));
            if let Some(ui) = c.ui.upgrade() { ui.global::<GpuMemoryData>().set_open(false); }
            m.rows.set_vec(Vec::new());
            m.entries.borrow_mut().clear();
        });
        let weak = Rc::downgrade(self);
        data.on_sort(move |column| {
            let Some(c) = weak.upgrade() else { return };
            let Some(ui) = c.ui.upgrade() else { return };
            let data = ui.global::<GpuMemoryData>();
            if !data.get_open() { return; }
            data.set_descending(if data.get_sort_key() == column { !data.get_descending() } else { column >= 2 });
            data.set_sort_key(column);
            c.gpu_memory.render(&data, &c.state.borrow().icons, &c.blank_icon);
        });
    }

    fn request_gpu_memory(&self, id: String) {
        let m = &self.gpu_memory;
        let generation = m.generation.get().wrapping_add(1);
        m.generation.set(generation);
        let request = GpuMemoryRequest { id, generation };
        m.request.replace(Some(request.clone()));
        self.sampler.send(Command::GpuMemory(Some(request)));
    }

    pub(super) fn pause_gpu_memory(&self) {
        // 暂停命令已先入队，新请求不会触发采样。旧帧不能覆盖冻结的明细，F5 会使用新请求。
        if let Some(old) = self.gpu_memory.request.take() {
            self.request_gpu_memory(old.id);
        }
    }

    fn open_gpu_memory(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let data = ui.global::<GpuMemoryData>();
        let s = self.state.borrow();
        let id = s.resources.selected();
        if ui.get_page() != settings::PERFORMANCE_PAGE || data.get_open() || s.mini
            || !s.gpus.iter().any(|g| g.id == id) { return; }
        self.gpu_memory.summary(&data, &s.gpus, id);
        data.set_sort_key(4);
        data.set_descending(true);
        data.set_loading(true);
        data.set_unavailable(false);
        data.set_open(true);
        self.request_gpu_memory(id.into());
    }

    pub(super) fn check_gpu_memory_target(&self) {
        let changed = self.gpu_memory.request.borrow().as_ref()
            .is_some_and(|r| r.id != self.state.borrow().resources.selected());
        if changed && let Some(ui) = self.ui.upgrade() { ui.invoke_close_gpu_memory(); }
    }

    pub(super) fn gpu_memory_tick(&self, sample: Option<GpuMemorySample>, fresh: bool) {
        self.check_gpu_memory_target();
        let Some(sample) = sample else { return };
        let m = &self.gpu_memory;
        if m.request.borrow().as_ref() != Some(&sample.request) { return; }
        let Some(ui) = self.ui.upgrade() else { return };
        let data = ui.global::<GpuMemoryData>();
        let s = self.state.borrow();
        m.summary(&data, &s.gpus, &sample.request.id);
        data.set_loading(false);
        data.set_unavailable(!fresh || sample.error.is_some());
        let mut entries = m.entries.borrow_mut();
        entries.clear();
        if fresh {
            let names: HashMap<_, _> = s.snapshot.processes.iter().filter(|p| !p.exited)
                .map(|p| (p.key, &p.name)).collect();
            entries.extend(sample.entries.into_iter().filter_map(|usage| {
                Some(Entry { name: (*names.get(&usage.key)?).clone(), usage })
            }));
        }
        drop(entries);
        m.render(&data, &s.icons, &self.blank_icon);
    }

    pub(super) fn update_gpu_memory_icons(&self) {
        let m = &self.gpu_memory;
        if m.request.borrow().is_none() { return; }
        let s = self.state.borrow();
        for (i, entry) in m.entries.borrow().iter().enumerate() {
            let icon = s.icons.icon_or_default(Some(entry.usage.key)).unwrap_or(&self.blank_icon);
            if let Some(mut row) = m.rows.row_data(i) && row.icon != *icon {
                row.icon = icon.clone();
                m.rows.set_row_data(i, row);
            }
        }
    }
}
