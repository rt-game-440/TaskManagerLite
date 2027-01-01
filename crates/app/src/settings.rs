//! 用户设置：安装版使用 AppData，便携版使用程序旁的 data 目录。
//!
//! - 读取逐项容错：文件缺失、损坏、字段缺失或类型不对时，对应项回退默认值，不影响启动。
//! - 未识别的字段原样保留并在保存时写回，后续版本新增的字段不会被旧版本丢掉。
//! - 保存先写临时文件再改名，避免崩溃时留下半截文件。
//! - 新增设置项：在 `Settings` 加字段，并在 `from_value` / `apply_to` 中各补一行。

use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Map, Number, Value};
use tml_core::{DetailColumn, SortKey, ViewMode};

use crate::details::{self, Shown};
use crate::history::Window;
use crate::{Page, tables};

const FILE_NAME: &str = "settings.json";
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// 性能页在侧边栏和设置文件中共用的页码。
impl Page {
    /// 设置文件里的页面编号（与界面日志里的 `page=` 一致）。
    pub fn number(self) -> i32 {
        match self {
            Page::Processes => 0,
            Page::Performance => 1,
            Page::Settings => 2,
            Page::Startup => 3,
            Page::Services => 4,
            Page::Connections => 5,
        }
    }

    /// 可从设置恢复的页面；设置页不记录，编号 2 与越界值一样无效。
    fn from_saved_number(number: i32) -> Option<Self> {
        [Page::Processes, Page::Performance, Page::Startup, Page::Services, Page::Connections]
            .into_iter()
            .find(|p| p.number() == number)
    }
}
pub const DEFAULT_INTERVAL_INDEX: i32 = 1;

/// 刷新选项与实际间隔的映射，暂停时不安排定时采样。
pub fn sampling_interval(index: i32) -> Option<Duration> {
    match index {
        0 => Some(Duration::from_millis(500)),
        1 => Some(Duration::from_secs(1)),
        2 => Some(Duration::from_secs(2)),
        _ => None,
    }
}

/// 窗口外框位置（物理像素）与客户区大小（逻辑像素，换到不同缩放的显示器上也保持相同的视觉大小）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: f32,
    pub height: f32,
}

/// 进程详情窗口的尺寸（#74）；各页签的列宽在 `Settings::tables`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetailsWindow {
    pub width: f32,
    pub height: f32,
}

/// 迷你模式（#19）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MiniSettings {
    /// 退出时处于迷你模式：下次启动直接进入。
    pub active: bool,
    /// 迷你窗口左上角（物理像素）；从未进入过迷你模式时为 `None`。
    pub position: Option<(i32, i32)>,
    /// 迷你窗口置顶，默认开启。
    pub on_top: bool,
    /// 不透明度百分比，见 [`MiniSettings::OPACITIES`]。
    pub opacity: u8,
}

impl MiniSettings {
    /// 右键菜单提供的不透明度档位。
    pub const OPACITIES: [u8; 5] = [100, 90, 80, 70, 60];
}

impl Default for MiniSettings {
    fn default() -> Self {
        Self { active: false, position: None, on_top: true, opacity: 100 }
    }
}

/// 进程列表中可调宽度的列，单位为逻辑像素；名称列另存在 `Settings::name_width`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColumnWidths {
    pub pid: f32,
    pub cpu: f32,
    pub memory: f32,
    pub disk: f32,
}

impl Default for ColumnWidths {
    fn default() -> Self {
        let [_, pid, cpu, memory, disk] = tables::PROCESS_COLUMNS.map(|s| s.default);
        Self { pid, cpu, memory, disk }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub window: Option<WindowRect>,
    /// 进程详情窗口（#74）：宽、高。
    pub details_window: Option<DetailsWindow>,
    pub maximized: bool,
    /// 采样间隔：0 = 0.5 秒，1 = 1 秒，2 = 2 秒，3 = 暂停。
    pub interval_index: i32,
    /// 进程列表的视图模式：平铺、树形、分组。
    pub view: ViewMode,
    pub sort_key: SortKey,
    pub descending: bool,
    /// 0 = 进程，1 = 性能，3 = 启动项，4 = 服务，5 = 连接。设置页（2）不记录：恢复其之前的页面。
    pub page: Page,
    /// 性能页选中的资源实例 id（`cpu`、`memory`、`disk`、`network`……）。
    pub resource: String,
    pub columns: ColumnWidths,
    /// 进程列表以外各表的列宽，只含用户改动过的表。
    pub tables: Vec<(&'static str, tables::Table)>,
    /// 进程列表名称列的宽度：`None` 表示自动填满（默认）；用户拖过表头分隔线后固定为具体宽度，
    /// 不低于该列下限。存在 `columns.name`。
    pub name_width: Option<f32>,
    /// 进程列表是否显示 PID 列（默认隐藏，表头右键菜单切换）。存在 `columns.pid_shown`。
    pub show_pid: bool,
    /// 进程列表的列顺序（列名）；`None` 为默认顺序。存在 `columns.order`。
    pub column_order: Option<Vec<String>>,
    /// 显示中的“详细信息”列，按显示顺序。
    pub details: Vec<Shown>,
    /// 用 ETW 统计进程磁盘速率（需要管理员权限，默认关闭，见 ADR-0004）。
    pub accurate_disk_io: bool,
    /// 新启动 / 刚退出的进程行短暂高亮（#79，默认开）。
    pub highlight_changes: bool,
    /// 高亮保留的毫秒数（只在设置文件里调，限制在 500–5000）。
    pub highlight_ms: u32,
    /// 进程行首的类型色条（#80，默认关）。
    pub row_marks: bool,
    /// 窗口置顶。
    pub always_on_top: bool,
    /// 用户选择用本程序接管 Ctrl+Shift+Esc（IFEO 登记，见 ADR 0003）。这只是意愿，登记是否有效以注册表为准。
    pub replace_taskmgr: bool,
    /// 已回应启动提醒，独立于登记意愿和 Windows 上的实际状态。
    pub skip_taskmgr_prompt: bool,
    /// 后台继续采样：窗口最小化或隐藏时继续采系统指标，曲线不断开。默认关闭。
    pub background_sampling: bool,
    /// 关闭窗口时最小化到托盘（窗口隐藏、进程常驻、托盘图标可唤起）。默认关闭，此时关闭窗口即退出。
    pub close_to_tray: bool,
    /// 主题：0 跟随系统，1 浅色，2 深色。
    pub theme: i32,
    /// 界面语言：0 跟随系统，1 简体中文，2 English（缺省按跟随系统）。
    pub language: i32,
    /// 左侧边栏折叠为仅图标。默认展开；窗口过窄时界面会自行收成图标，不改这个值。
    pub sidebar_collapsed: bool,
    pub mini: MiniSettings,
    /// “运行新任务”的输入历史，最新在前，最多 [`RUN_HISTORY_MAX`] 条。
    pub run_history: Vec<String>,
    /// 性能页曲线的时间窗口（#86）；缺失或不认识的值按 60 秒处理。迷你模式固定 60 秒，不受它影响。
    pub history_window: Window,
    /// 性能页左栏宽度（逻辑像素，#97）；缺失按默认，越界钳制到 [`PERF_SIDEBAR_MIN`]–[`PERF_SIDEBAR_MAX`]。
    pub perf_sidebar_width: u32,
    /// 本版本不认识的顶层字段，保存时原样写回。
    extra: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            window: None,
            details_window: None,
            maximized: false,
            interval_index: DEFAULT_INTERVAL_INDEX,
            view: ViewMode::Flat,
            sort_key: SortKey::Cpu,
            descending: true,
            page: Page::Processes,
            resource: "cpu".into(),
            columns: ColumnWidths::default(),
            tables: Vec::new(),
            name_width: None,
            show_pid: false,
            column_order: None,
            details: details::default_shown(),
            accurate_disk_io: false,
            highlight_changes: true,
            highlight_ms: 1500,
            row_marks: false,
            always_on_top: false,
            replace_taskmgr: false,
            skip_taskmgr_prompt: false,
            background_sampling: false,
            close_to_tray: false,
            theme: 0,
            language: 0,
            sidebar_collapsed: false,
            mini: MiniSettings::default(),
            run_history: Vec::new(),
            history_window: Window::default(),
            perf_sidebar_width: PERF_SIDEBAR_DEFAULT,
            extra: Map::new(),
        }
    }
}

/// 性能页左栏宽度：默认、最小、最大（逻辑像素，#97）。界面里的最大值还会随窗口宽度再收紧。
pub const PERF_SIDEBAR_DEFAULT: u32 = 240;
pub const PERF_SIDEBAR_MIN: u32 = 180;
pub const PERF_SIDEBAR_MAX: u32 = 480;

/// 运行新任务的输入历史保留条数。
pub const RUN_HISTORY_MAX: usize = 10;
/// 单条历史的最大字符数；更长的输入（几乎不可能是手敲的命令）不进历史。
const RUN_HISTORY_ENTRY_MAX: usize = 1024;

/// 把一次成功的输入记入历史：去掉首尾空白，忽略空输入与超长输入，同一条（不区分大小写）移到最前，
/// 只保留最近 [`RUN_HISTORY_MAX`] 条。
pub fn push_run_history(history: &mut Vec<String>, input: &str) {
    let input = input.trim();
    if input.is_empty() || input.chars().count() > RUN_HISTORY_ENTRY_MAX {
        return;
    }
    let key = input.to_lowercase();
    history.retain(|h| h.to_lowercase() != key);
    history.insert(0, input.to_owned());
    history.truncate(RUN_HISTORY_MAX);
}

// 顶层字段名。新增字段时同步加入 KNOWN。
// `tree` 是旧版的布尔视图开关，读取时迁移为 `view`，保存时不再写出。
const KNOWN: &[&str] = &[
    "window",
    "details_window",
    "interval_index",
    "tree",
    "view",
    "sort",
    "page",
    "resource",
    "columns",
    "tables",
    "detail_columns",
    "always_on_top",
    "replace_taskmgr",
    "skip_taskmgr_prompt",
    "accurate_disk_io",
    "language",
    "highlight_changes",
    "highlight_ms",
    "row_marks",
    "background_sampling",
    "close_to_tray",
    "theme",
    "sidebar_collapsed",
    "mini",
    "run_history",
    "history_window",
    "perf_sidebar_width",
];

/// `theme` 字段的取值，下标即 [`Settings::theme`]。
const THEMES: [&str; 3] = ["system", "light", "dark"];

/// `language` 字段的取值，下标即 [`Settings::language`]。
const LANGUAGES: [&str; 3] = ["system", "zh", "en"];

fn int<T: TryFrom<i64>>(o: &Map<String, Value>, key: &str) -> Option<T> {
    T::try_from(o.get(key)?.as_i64()?).ok()
}

fn float(o: &Map<String, Value>, key: &str) -> Option<f32> {
    o.get(key)?.as_f64().filter(|v| v.is_finite()).map(|v| v as f32)
}

fn view_mode_name(m: ViewMode) -> &'static str {
    match m {
        ViewMode::Flat => "flat",
        ViewMode::Tree => "tree",
        ViewMode::Group => "group",
    }
}

fn view_mode_from_name(s: &str) -> Option<ViewMode> {
    Some(match s {
        "flat" => ViewMode::Flat,
        "tree" => ViewMode::Tree,
        "group" => ViewMode::Group,
        _ => return None,
    })
}

/// 排序列的名字；详细信息列写作 `detail:<列名>`。
fn sort_key_name(k: SortKey) -> String {
    match k {
        SortKey::Name => "name".into(),
        SortKey::Pid => "pid".into(),
        SortKey::Cpu => "cpu".into(),
        SortKey::Memory => "memory".into(),
        SortKey::Disk => "disk".into(),
        SortKey::Detail(c) => format!("detail:{}", c.id()),
    }
}

fn sort_key_from_name(s: &str) -> Option<SortKey> {
    Some(match s {
        "name" => SortKey::Name,
        "pid" => SortKey::Pid,
        "cpu" => SortKey::Cpu,
        "memory" => SortKey::Memory,
        "disk" => SortKey::Disk,
        _ => SortKey::Detail(DetailColumn::from_id(s.strip_prefix("detail:")?)?),
    })
}

/// 排序列的默认方向（设置里缺少方向时使用）。
pub fn default_descending(k: SortKey) -> bool {
    match k {
        SortKey::Name | SortKey::Pid => false,
        SortKey::Cpu | SortKey::Memory | SortKey::Disk => true,
        SortKey::Detail(c) => details::default_descending(c),
    }
}

/// 保留两位小数，避免把 f32 的二进制误差写进文件。
fn number(v: f32) -> Value {
    Number::from_f64((v as f64 * 100.0).round() / 100.0).map_or(Value::Null, Value::Number)
}

impl Settings {
    /// 只为启动时直接可见、正在刷新的性能页提前采集计数器。
    pub fn performance_start_interval(&self, autostart: bool) -> Option<Duration> {
        if self.page == Page::Performance && !self.mini.active && !autostart {
            sampling_interval(self.interval_index)
        } else {
            None
        }
    }

    /// 从 JSON 文本解析。文本损坏时返回默认值，`bool` 表示解析是否成功。
    pub fn parse(text: &str) -> (Self, bool) {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(o)) => (Self::from_object(&o), true),
            _ => (Self::default(), false),
        }
    }

    fn from_object(o: &Map<String, Value>) -> Self {
        let mut s = Self::default();
        if let Some(w) = o.get("window").and_then(Value::as_object)
            && let (Some(x), Some(y), Some(width), Some(height)) =
                (int(w, "x"), int(w, "y"), float(w, "width"), float(w, "height"))
            && width >= 1.0
            && height >= 1.0
        {
            s.window = Some(WindowRect { x, y, width, height });
            s.maximized = w.get("maximized").and_then(Value::as_bool).unwrap_or(false);
        }
        if let Some(d) = o.get("details_window").and_then(Value::as_object)
            && let (Some(width), Some(height)) = (float(d, "width"), float(d, "height"))
            && width >= 200.0
            && height >= 100.0
        {
            s.details_window = Some(DetailsWindow { width, height });
            // 旧版把模块表的五个可调列存在这里，迁移到 `tables`（下面读到新字段时以新字段为准）。
            if let Some(list) = d.get("columns").and_then(Value::as_array)
                && list.len() == tables::LEGACY_MODULE_COLUMNS.len()
                && let Some((id, mut table)) = tables::blank(tables::MODULES)
            {
                for (i, v) in tables::LEGACY_MODULE_COLUMNS.into_iter().zip(list) {
                    let (spec, width) = &mut table.columns[i];
                    if let Some(v) = v.as_f64().filter(|v| v.is_finite()) {
                        *width = spec.clamp(v as f32);
                    }
                }
                s.tables.push((id, table));
            }
        }
        if let Some(all) = o.get("tables").and_then(Value::as_object) {
            s.tables.retain(|(id, _)| !all.contains_key(*id));
            for (id, saved) in all.iter().filter_map(|(k, v)| Some((k, v.as_object()?))) {
                let Some((id, mut table)) = tables::blank(id) else { continue };
                table.auto = saved.get("auto").and_then(Value::as_bool).unwrap_or(true);
                let widths = saved.get("widths").and_then(Value::as_object);
                for (spec, width) in &mut table.columns {
                    if let Some(v) = widths.and_then(|w| w.get(spec.id)).and_then(Value::as_f64).filter(|v| v.is_finite()) {
                        *width = spec.clamp(v as f32);
                    }
                }
                if let Some(order) = names(saved.get("order")) {
                    table.set_order(&order);
                }
                s.tables.push((id, table));
            }
        }
        if let Some(i) = int::<i32>(o, "interval_index")
            && (0..=3).contains(&i)
        {
            s.interval_index = i;
        }
        // 旧版只有“树形”开关：`tree: true` 迁移为树形；新字段 `view` 优先。
        if o.get("tree").and_then(Value::as_bool) == Some(true) {
            s.view = ViewMode::Tree;
        }
        if let Some(m) = o.get("view").and_then(Value::as_str).and_then(view_mode_from_name) {
            s.view = m;
        }
        if let Some(sort) = o.get("sort").and_then(Value::as_object) {
            if let Some(k) = sort.get("key").and_then(Value::as_str).and_then(sort_key_from_name) {
                s.sort_key = k;
                // 方向缺失时用该列的默认方向（名称、PID 升序，其余降序）。
                s.descending = default_descending(k);
            }
            if let Some(d) = sort.get("descending").and_then(Value::as_bool) {
                s.descending = d;
            }
        }
        if let Some(p) = int::<i32>(o, "page").and_then(Page::from_saved_number) {
            s.page = p;
        }
        if let Some(r) = o.get("resource").and_then(Value::as_str)
            && !r.is_empty()
        {
            s.resource = r.to_owned();
        }
        if let Some(c) = o.get("columns").and_then(Value::as_object) {
            // 早期版本允许更窄的列，读取时提到现在的下限。
            let get = |spec: &tables::Spec| -> f32 {
                match c.get(spec.id).and_then(Value::as_f64) {
                    Some(v) if v.is_finite() => spec.clamp(v as f32),
                    _ => spec.default,
                }
            };
            let [name, pid, cpu, memory, disk] = &tables::PROCESS_COLUMNS;
            s.columns = ColumnWidths {
                pid: get(pid),
                cpu: get(cpu),
                memory: get(memory),
                disk: get(disk),
            };
            s.name_width = c
                .get("name")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| name.clamp(v as f32));
            if let Some(b) = c.get("pid_shown").and_then(Value::as_bool) {
                s.show_pid = b;
            }
            s.column_order = names(c.get("order"));
        }
        if let Some(b) = o.get("background_sampling").and_then(Value::as_bool) {
            s.background_sampling = b;
        }
        if let Some(b) = o.get("close_to_tray").and_then(Value::as_bool) {
            s.close_to_tray = b;
        }
        if let Some(b) = o.get("sidebar_collapsed").and_then(Value::as_bool) {
            s.sidebar_collapsed = b;
        }
        if let Some(t) = o.get("theme").and_then(Value::as_str).and_then(|t| THEMES.iter().position(|&n| n == t)) {
            s.theme = t as i32;
        }
        if let Some(t) = o.get("language").and_then(Value::as_str).and_then(|t| LANGUAGES.iter().position(|&n| n == t)) {
            s.language = t as i32;
        }
        if let Some(m) = o.get("mini").and_then(Value::as_object) {
            let flag = |key: &str, default: bool| m.get(key).and_then(Value::as_bool).unwrap_or(default);
            s.mini.active = flag("active", false);
            s.mini.on_top = flag("on_top", true);
            if let (Some(x), Some(y)) = (int(m, "x"), int(m, "y")) {
                s.mini.position = Some((x, y));
            }
            // 只接受菜单里的档位，其余值回退为不透明。
            if let Some(p) = int::<u8>(m, "opacity")
                && MiniSettings::OPACITIES.contains(&p)
            {
                s.mini.opacity = p;
            }
        }
        if let Some(b) = o.get("accurate_disk_io").and_then(Value::as_bool) {
            s.accurate_disk_io = b;
        }
        if let Some(b) = o.get("highlight_changes").and_then(Value::as_bool) {
            s.highlight_changes = b;
        }
        if let Some(n) = o.get("highlight_ms").and_then(Value::as_u64) {
            s.highlight_ms = n.clamp(500, 5000) as u32;
        }
        if let Some(b) = o.get("row_marks").and_then(Value::as_bool) {
            s.row_marks = b;
        }
        // 历史逐条容错：非字符串、空串与重复项被跳过，次序与文件一致（最新在前），最多保留若干条。
        if let Some(list) = o.get("run_history").and_then(Value::as_array) {
            for text in list.iter().filter_map(Value::as_str).rev() {
                push_run_history(&mut s.run_history, text);
            }
        }
        if let Some(w) = o.get("history_window").and_then(Value::as_str).and_then(Window::from_key) {
            s.history_window = w;
        }
        if let Some(n) = o.get("perf_sidebar_width").and_then(Value::as_f64).filter(|n| *n >= 0.0) {
            s.perf_sidebar_width = (n.round() as u32).clamp(PERF_SIDEBAR_MIN, PERF_SIDEBAR_MAX);
        }
        if let Some(b) = o.get("always_on_top").and_then(Value::as_bool) {
            s.always_on_top = b;
        }
        // 未知的列名、重复项与非法宽度被跳过；宽度缺失时用该列的默认宽度。
        if let Some(list) = o.get("detail_columns").and_then(Value::as_array) {
            // 字段存在（哪怕是空列表）就以它为准；缺失时保留默认显示的列。
            s.details.clear();
            for item in list.iter().filter_map(Value::as_object) {
                let Some(column) = item.get("id").and_then(Value::as_str).and_then(DetailColumn::from_id) else { continue };
                if s.details.iter().any(|d| d.column == column) {
                    continue;
                }
                // 系统不支持效率模式（低于 Windows 10 1709）时没有这一列，设置里残留的也忽略。
                if column == DetailColumn::EcoMode && !tml_core::eco_supported() {
                    continue;
                }
                let width = match item.get("width").and_then(Value::as_f64) {
                    Some(v) if v.is_finite() => details::spec(column).clamp(v as f32),
                    _ => details::default_width(column),
                };
                s.details.push(Shown { column, width });
            }
        }
        s.skip_taskmgr_prompt = o.get("skip_taskmgr_prompt").and_then(Value::as_bool).unwrap_or(false);
        if let Some(b) = o.get("replace_taskmgr").and_then(Value::as_bool) {
            s.replace_taskmgr = b;
        }
        s.extra = o.iter().filter(|(k, _)| !KNOWN.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
        s
    }

    pub fn to_json(&self) -> String {
        let mut o = self.extra.clone();
        if let Some(w) = self.window {
            let mut m = Map::new();
            m.insert("x".into(), w.x.into());
            m.insert("y".into(), w.y.into());
            m.insert("width".into(), number(w.width));
            m.insert("height".into(), number(w.height));
            m.insert("maximized".into(), self.maximized.into());
            o.insert("window".into(), Value::Object(m));
        }
        if let Some(d) = self.details_window {
            let mut m = Map::new();
            m.insert("width".into(), number(d.width));
            m.insert("height".into(), number(d.height));
            o.insert("details_window".into(), Value::Object(m));
        }
        if !self.tables.is_empty() {
            let all = self.tables.iter().map(|(id, t)| {
                let widths = t.columns.iter().map(|(spec, w)| (spec.id.to_owned(), number(*w))).collect();
                let mut m = Map::new();
                m.insert("auto".into(), t.auto.into());
                m.insert("widths".into(), Value::Object(widths));
                if let Some(order) = t.order_ids() {
                    m.insert("order".into(), order.into());
                }
                ((*id).to_owned(), Value::Object(m))
            });
            o.insert("tables".into(), Value::Object(all.collect()));
        }
        o.insert("interval_index".into(), self.interval_index.into());
        o.insert("view".into(), view_mode_name(self.view).into());
        let mut sort = Map::new();
        sort.insert("key".into(), sort_key_name(self.sort_key).into());
        sort.insert("descending".into(), self.descending.into());
        o.insert("sort".into(), Value::Object(sort));
        o.insert("page".into(), self.page.number().into());
        o.insert("resource".into(), self.resource.clone().into());
        let mut c = Map::new();
        c.insert("pid".into(), number(self.columns.pid));
        c.insert("cpu".into(), number(self.columns.cpu));
        c.insert("memory".into(), number(self.columns.memory));
        c.insert("disk".into(), number(self.columns.disk));
        if let Some(w) = self.name_width {
            c.insert("name".into(), number(w));
        }
        c.insert("pid_shown".into(), self.show_pid.into());
        if let Some(order) = &self.column_order {
            c.insert("order".into(), order.clone().into());
        }
        o.insert("columns".into(), Value::Object(c));
        let shown: Vec<Value> = self
            .details
            .iter()
            .map(|d| {
                let mut m = Map::new();
                m.insert("id".into(), d.column.id().into());
                m.insert("width".into(), number(d.width));
                Value::Object(m)
            })
            .collect();
        o.insert("detail_columns".into(), Value::Array(shown));
        o.insert("accurate_disk_io".into(), self.accurate_disk_io.into());
        o.insert("highlight_changes".into(), self.highlight_changes.into());
        o.insert("highlight_ms".into(), self.highlight_ms.into());
        o.insert("row_marks".into(), self.row_marks.into());
        o.insert("always_on_top".into(), self.always_on_top.into());
        o.insert("replace_taskmgr".into(), self.replace_taskmgr.into());
        o.insert("skip_taskmgr_prompt".into(), self.skip_taskmgr_prompt.into());
        o.insert("background_sampling".into(), self.background_sampling.into());
        o.insert("close_to_tray".into(), self.close_to_tray.into());
        o.insert("sidebar_collapsed".into(), self.sidebar_collapsed.into());
        o.insert("theme".into(), THEMES[self.theme.clamp(0, 2) as usize].into());
        o.insert("language".into(), LANGUAGES[self.language.clamp(0, 2) as usize].into());
        let mut m = Map::new();
        m.insert("active".into(), self.mini.active.into());
        if let Some((x, y)) = self.mini.position {
            m.insert("x".into(), x.into());
            m.insert("y".into(), y.into());
        }
        m.insert("on_top".into(), self.mini.on_top.into());
        m.insert("opacity".into(), self.mini.opacity.into());
        o.insert("mini".into(), Value::Object(m));
        o.insert("run_history".into(), Value::Array(self.run_history.iter().cloned().map(Value::String).collect()));
        o.insert("history_window".into(), self.history_window.key().into());
        o.insert("perf_sidebar_width".into(), self.perf_sidebar_width.into());
        let mut text = serde_json::to_string_pretty(&Value::Object(o)).unwrap_or_default();
        text.push('\n');
        text
    }
}

/// 字符串数组；类型不对时为 `None`，非字符串的元素跳过。
fn names(v: Option<&Value>) -> Option<Vec<String>> {
    Some(v?.as_array()?.iter().filter_map(Value::as_str).map(str::to_owned).collect())
}

/// 读取结果，用于写日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadOutcome {
    Loaded,
    Missing,
    /// 文件已读出，但内容损坏或超过大小限制。
    Corrupt,
}

/// 设置文件的位置。`None` 的场合（开发模式）既不读也不写。
#[derive(Clone)]
pub struct Store {
    path: PathBuf,
    portable: bool,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { path: dir.into().join(FILE_NAME), portable: false }
    }

    /// 显式指定的测试目录优先。便携包附带同名说明文件，移动后按当前 exe 重新定位。
    pub fn from_env() -> io::Result<Option<Self>> {
        if let Some(d) = std::env::var_os("TML_SETTINGS_DIR") {
            return Ok(Some(Self::new(d)));
        }
        let exe = std::env::current_exe()?;
        let dir = exe.parent().ok_or(io::ErrorKind::InvalidInput)?;
        if Self::has_portable_marker(dir)? {
            return Ok(Some(Self { path: dir.join("data").join(FILE_NAME), portable: true }));
        }
        Ok(std::env::var_os("APPDATA").map(|d| Self::new(PathBuf::from(d).join("TaskManagerLite"))))
    }

    // 无法确认标记时交给设置恢复窗口，不能误读或写回安装版配置。
    fn has_portable_marker(dir: &std::path::Path) -> io::Result<bool> {
        match fs::metadata(dir.join("TaskManagerLite.portable.txt")) {
            Ok(meta) => Ok(meta.is_file()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn is_portable(&self) -> bool {
        self.portable
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// 只有确认文件缺失或内容确实损坏时才允许用默认值重建。读取失败不能视为损坏。
    pub fn load(&self) -> io::Result<(Settings, LoadOutcome)> {
        let file = match fs::File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Settings::default(), LoadOutcome::Missing)),
            Err(e) => return Err(e),
        };
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Ok((Settings::default(), LoadOutcome::Corrupt));
        }
        let (s, ok) = Settings::parse(&String::from_utf8_lossy(&bytes));
        Ok((s, if ok { LoadOutcome::Loaded } else { LoadOutcome::Corrupt }))
    }

    /// 先写同目录的临时文件，落盘后改名覆盖正式文件。
    pub fn save(&self, settings: &Settings) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        tml_core::write_atomic(&self.path, settings.to_json().as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Settings {
        Settings::parse(text).0
    }

    #[test]
    fn performance_start_uses_the_saved_interval_only_for_a_visible_live_page() {
        let mut settings = Settings::default();
        assert_eq!(settings.performance_start_interval(false), None);
        settings.page = Page::Performance;
        for (index, millis) in [(0, 500), (1, 1000), (2, 2000)] {
            settings.interval_index = index;
            assert_eq!(settings.performance_start_interval(false), Some(Duration::from_millis(millis)));
            assert_eq!(settings.performance_start_interval(true), None);
            settings.mini.active = true;
            assert_eq!(settings.performance_start_interval(false), None);
            settings.mini.active = false;
        }
        settings.interval_index = 3;
        assert_eq!(settings.performance_start_interval(false), None);
    }

    fn sample() -> Settings {
        Settings {
            window: Some(WindowRect { x: -120, y: 80, width: 1200.0, height: 760.5 }),
            maximized: true,
            interval_index: 2,
            view: ViewMode::Group,
            sort_key: SortKey::Memory,
            descending: false,
            page: Page::Performance,
            resource: "network".into(),
            columns: ColumnWidths { pid: 90.0, cpu: 94.5, memory: 140.0, disk: 200.0 },
            name_width: Some(310.5),
            show_pid: true,
            column_order: Some(vec!["name".into(), "gpu".into(), "cpu".into()]),
            details: vec![
                Shown { column: DetailColumn::CommandLine, width: 420.5 },
                Shown { column: DetailColumn::Handles, width: 76.0 },
            ],
            accurate_disk_io: true,
            language: 2,
            highlight_changes: false,
            highlight_ms: 3000,
            row_marks: true,
            always_on_top: true,
            replace_taskmgr: true,
            skip_taskmgr_prompt: true,
            background_sampling: true,
            close_to_tray: true,
            theme: 2,
            sidebar_collapsed: true,
            mini: MiniSettings { active: true, position: Some((-1500, 40)), on_top: false, opacity: 80 },
            run_history: vec!["notepad".into(), r#""C:\Program Files\x\a.exe" --flag"#.into()],
            history_window: Window::Min10,
            perf_sidebar_width: 333,
            details_window: Some(DetailsWindow { width: 900.0, height: 500.0 }),
            tables: [tables::MODULES, "services"]
                .map(|id| {
                    let (id, mut t) = tables::blank(id).unwrap();
                    t.resize(1, 222.0, 900.0, None);
                    (id, t)
                })
                .into(),
            extra: Map::new(),
        }
    }

    #[test]
    fn 默认隐藏pid并显示gpu列() {
        let s = parse("{}");
        assert!(!s.show_pid);
        assert_eq!(s.details.iter().map(|d| d.column).collect::<Vec<_>>(), [DetailColumn::Gpu]);
        // 明确保存过的空列表与 PID 显示状态按原样恢复。
        let s = parse(r#"{"detail_columns": [], "columns": {"pid_shown": true}}"#);
        assert!(s.show_pid);
        assert!(s.details.is_empty());
        let back = parse(&s.to_json());
        assert!(back.show_pid && back.details.is_empty());
    }

    #[test]
    fn 迷你模式容错() {
        assert_eq!(parse("{}").mini, MiniSettings::default());
        let s = parse(r#"{"mini": {"active": "yes", "x": 10, "opacity": 55, "on_top": 0}}"#);
        assert_eq!(s.mini, MiniSettings::default(), "类型不对、缺 y、非档位的不透明度都回退默认");
        let s = parse(r#"{"mini": {"x": 10, "y": -20, "opacity": 70}}"#);
        assert_eq!(s.mini.position, Some((10, -20)));
        assert_eq!(s.mini.opacity, 70);
        assert!(s.mini.on_top);
        assert_eq!(parse(r#"{"mini": true}"#).mini, MiniSettings::default());
    }

    #[test]
    fn 运行历史缺字段或类型不对时按空处理() {
        assert!(Settings::default().run_history.is_empty());
        assert!(parse("{}").run_history.is_empty());
        for bad in ["null", "\"notepad\"", "5", "{\"a\": 1}", "[1, null, {}]"] {
            let s = parse(&format!("{{\"run_history\": {bad}, \"view\": \"tree\"}}"));
            assert!(s.run_history.is_empty(), "{bad}");
            assert_eq!(s.view, ViewMode::Tree, "{bad}：不影响其他设置");
        }
        // 旧版文件（没有这个字段）保存后带上空数组。
        let out: Value = serde_json::from_str(&parse(r#"{"view": "tree"}"#).to_json()).unwrap();
        assert_eq!(out["run_history"], serde_json::json!([]));
    }

    #[test]
    fn 运行历史读取时去重截断并保持顺序() {
        let s = parse(r#"{"run_history": ["b", 3, " ", "a", "B", "c", ""]}"#);
        assert_eq!(s.run_history, vec!["b", "a", "c"], "跳过非字符串与空白，重复项保留靠前的那条");
        let many: Vec<String> = (0..25).map(|i| format!("p{i}")).collect();
        let s = parse(&serde_json::json!({ "run_history": many }).to_string());
        assert_eq!(s.run_history.len(), RUN_HISTORY_MAX);
        assert_eq!(s.run_history[0], "p0");
        assert_eq!(s.run_history[RUN_HISTORY_MAX - 1], format!("p{}", RUN_HISTORY_MAX - 1));
    }

    #[test]
    fn 运行历史最新在前且去重并限长() {
        let mut h = Vec::new();
        for t in ["a", "b", "c"] {
            push_run_history(&mut h, t);
        }
        assert_eq!(h, vec!["c", "b", "a"]);
        push_run_history(&mut h, "  A  ");
        assert_eq!(h, vec!["A", "c", "b"], "重复项（不区分大小写、忽略首尾空白）移到最前");
        push_run_history(&mut h, "   ");
        push_run_history(&mut h, "");
        assert_eq!(h.len(), 3, "空输入不进历史");
        push_run_history(&mut h, &"x".repeat(2000));
        assert_eq!(h.len(), 3, "超长输入不进历史");
        for i in 0..20 {
            push_run_history(&mut h, &format!("cmd{i}"));
        }
        assert_eq!(h.len(), RUN_HISTORY_MAX);
        assert_eq!(h[0], "cmd19");
        assert_eq!(h[RUN_HISTORY_MAX - 1], "cmd10");
    }

    #[test]
    fn 往返一致() {
        let s = sample();
        assert_eq!(parse(&s.to_json()), s);
        let d = Settings::default();
        assert_eq!(parse(&d.to_json()), d);
    }

    #[test]
    fn 空对象与非对象回退默认() {
        assert_eq!(Settings::parse("{}"), (Settings::default(), true));
        for bad in ["", "   ", "[1,2]", "null", "42", "{\"view\": tru", "\u{0}\u{1}垃圾"] {
            assert_eq!(Settings::parse(bad), (Settings::default(), false), "{bad:?}");
        }
    }

    #[test]
    fn 后台采样默认关闭且只认布尔值() {
        assert!(!Settings::default().background_sampling);
        assert!(parse(r#"{"background_sampling": true}"#).background_sampling);
        assert!(!parse(r#"{"background_sampling": "yes"}"#).background_sampling);
        assert!(!parse("{}").background_sampling);
    }

    #[test]
    fn 关闭到托盘默认关闭且只认布尔值() {
        assert!(!Settings::default().close_to_tray);
        assert!(parse(r#"{"close_to_tray": true}"#).close_to_tray);
        assert!(!parse(r#"{"close_to_tray": 1}"#).close_to_tray);
    }

    #[test]
    fn 侧边栏默认展开且只认布尔值() {
        assert!(!Settings::default().sidebar_collapsed);
        assert!(parse(r#"{"sidebar_collapsed": true}"#).sidebar_collapsed);
        assert!(!parse(r#"{"sidebar_collapsed": "yes"}"#).sidebar_collapsed);
    }

    #[test]
    fn 主题默认跟随系统且只认已知名称() {
        assert_eq!(Settings::default().theme, 0);
        assert_eq!(parse(r#"{"theme": "light"}"#).theme, 1);
        assert_eq!(parse(r#"{"theme": "dark"}"#).theme, 2);
        assert_eq!(parse(r#"{"theme": "blue"}"#).theme, 0);
        assert_eq!(parse(r#"{"theme": 2}"#).theme, 0);
        assert!(Settings { theme: 1, ..Settings::default() }.to_json().contains(r#""theme": "light""#));
        // 语言：缺字段 / 未知值按跟随系统，写出为字符串键。
        assert_eq!(Settings::default().details_window, None);
        // 旧版把模块表的五列宽度存在 details_window.columns，迁移后过窄的提到下限；窗口尺寸不受列宽影响。
        let old = parse(r#"{"details_window": {"width": 900, "height": 500, "columns": [1, 170, 95, 200, 160]}}"#);
        assert_eq!(old.details_window, Some(DetailsWindow { width: 900.0, height: 500.0 }));
        let widths: Vec<f32> = old.tables[0].1.columns.iter().map(|c| c.1).collect();
        assert_eq!((old.tables[0].0, widths), (tables::MODULES, vec![100.0, 320.0, 170.0, 95.0, 200.0, 160.0]));
        let short = parse(r#"{"details_window": {"width": 900, "height": 500, "columns": [100, 110]}}"#);
        assert!(short.details_window.is_some() && short.tables.is_empty());
        let round = parse(&old.to_json());
        assert_eq!((round.details_window, round.tables), (old.details_window, old.tables));
        // 过窄、非法的列宽与未知的表、列。
        let s = parse(r#"{"tables": {"nope": {}, "startup": {"auto": false, "widths": {"name": 1, "state": "x", "zzz": 5, "source": 9999}}}}"#);
        assert_eq!(s.tables.len(), 1);
        assert!(!s.tables[0].1.auto);
        let widths: Vec<f32> = s.tables[0].1.columns.iter().map(|c| c.1).collect();
        assert_eq!(widths, [140.0, 180.0, 80.0, tables::MAX_WIDTH]);
        let s = parse(r#"{"tables": {"startup": {"order": ["state", 3, "name"]}}, "columns": {"order": "cpu"}}"#);
        assert_eq!(s.tables[0].1.order, [0, 2, 1, 3]);
        assert_eq!(s.column_order, None);
        assert_eq!(parse(&s.to_json()).tables, s.tables);
        assert_eq!(Settings::default().language, 0);
        assert_eq!(parse(r#"{"theme": "dark"}"#).language, 0);
        assert_eq!(parse(r#"{"language": "zh"}"#).language, 1);
        assert_eq!(parse(r#"{"language": "en"}"#).language, 2);
        assert_eq!(parse(r#"{"language": "fr"}"#).language, 0);
        assert!(Settings { language: 2, ..Settings::default() }.to_json().contains(r#""language": "en""#));
    }

    #[test]
    fn 曲线窗口缺字段或不认识时按_60_秒处理() {
        assert_eq!(Settings::default().history_window, Window::Sec60);
        // 旧版本的设置文件没有这个字段。
        assert_eq!(parse(r#"{"view": "tree"}"#).history_window, Window::Sec60);
        for (key, want) in [("60s", Window::Sec60), ("5m", Window::Min5), ("10m", Window::Min10), ("1h", Window::Hour1)] {
            assert_eq!(parse(&format!(r#"{{"history_window": "{key}"}}"#)).history_window, want, "{key}");
            assert!(Settings { history_window: want, ..Settings::default() }.to_json().contains(&format!(r#""history_window": "{key}""#)));
        }
        for bad in ["\"2h\"", "\"\"", "3", "null", "true", "[\"1h\"]"] {
            let s = parse(&format!(r#"{{"history_window": {bad}, "view": "tree"}}"#));
            assert_eq!(s.history_window, Window::Sec60, "{bad}");
            assert_eq!(s.view, ViewMode::Tree, "{bad}：不影响其他设置");
        }
        // 旧版文件保存后带上默认值。
        let out: Value = serde_json::from_str(&parse(r#"{"view": "tree"}"#).to_json()).unwrap();
        assert_eq!(out["history_window"], "60s");
    }

    #[test]
    fn 性能页左栏宽度缺失按默认且越界钳制() {
        assert_eq!(Settings::default().perf_sidebar_width, 240);
        assert_eq!(parse(r#"{"view": "tree"}"#).perf_sidebar_width, 240);
        for (raw, want) in [("300", 300), ("180", 180), ("480", 480), ("10", 180), ("9999", 480), ("0", 180), ("260.6", 261)] {
            assert_eq!(parse(&format!(r#"{{"perf_sidebar_width": {raw}}}"#)).perf_sidebar_width, want, "{raw}");
        }
        for bad in ["\"300\"", "null", "true", "-5", "[300]"] {
            let s = parse(&format!(r#"{{"perf_sidebar_width": {bad}, "view": "tree"}}"#));
            assert_eq!(s.perf_sidebar_width, 240, "{bad}");
            assert_eq!(s.view, ViewMode::Tree, "{bad}：不影响其他设置");
        }
        let out: Value = serde_json::from_str(&Settings { perf_sidebar_width: 320, ..Settings::default() }.to_json()).unwrap();
        assert_eq!(out["perf_sidebar_width"], 320);
    }

    #[test]
    fn 带_bom_也能读() {
        assert_eq!(parse("\u{feff}{\"view\": \"tree\"}").view, ViewMode::Tree);
    }

    #[test]
    fn 类型不对的字段逐项回退() {
        let s = parse(
            r#"{"tree": "yes", "view": 5, "interval_index": "2", "page": 6, "resource": 3,
                "sort": {"key": 7, "descending": "no"},
                "window": {"x": 1, "y": 2, "width": "wide", "height": 3},
                "columns": {"pid": "x", "cpu": 100, "memory": null}, "accurate_disk_io": "yes", "always_on_top": 1}"#,
        );
        let d = Settings::default();
        assert_eq!(s.view, d.view);
        assert_eq!(s.interval_index, d.interval_index);
        assert_eq!(s.page, d.page);
        assert_eq!(s.resource, d.resource);
        assert_eq!(s.sort_key, d.sort_key);
        assert_eq!(s.descending, d.descending);
        assert_eq!(s.window, None);
        assert!(!s.accurate_disk_io);
        assert_eq!(s.columns, ColumnWidths { cpu: 100.0, ..ColumnWidths::default() });
        assert!(!s.always_on_top);
    }

    #[test]
    fn 详细信息列保持顺序并跳过非法项() {
        let s = parse(
            r#"{"detail_columns": [{"id": "user", "width": 5000}, {"id": "nope"}, 3, {"id": "threads"},
                {"id": "user", "width": 90}, {"id": "path", "width": "wide"}],
                "sort": {"key": "detail:handles"}}"#,
        );
        assert_eq!(
            s.details,
            vec![
                Shown { column: DetailColumn::User, width: tables::MAX_WIDTH },
                Shown { column: DetailColumn::Threads, width: details::default_width(DetailColumn::Threads) },
                Shown { column: DetailColumn::Path, width: details::default_width(DetailColumn::Path) },
            ]
        );
        assert_eq!(s.sort_key, SortKey::Detail(DetailColumn::Handles));
        assert!(s.descending, "数值列默认降序");
        assert_eq!(parse(r#"{"sort": {"key": "detail:nope"}}"#).sort_key, SortKey::Cpu);
        assert_eq!(parse(r#"{"detail_columns": {"id": "user"}}"#).details, details::default_shown(), "类型不对按缺失处理");
        // 详细信息列排序也能往返。
        let t = Settings { sort_key: SortKey::Detail(DetailColumn::CommandLine), ..Settings::default() };
        assert_eq!(parse(&t.to_json()).sort_key, t.sort_key);
    }

    #[test]
    fn 精确磁盘开关默认关闭且可读写() {
        assert!(!Settings::default().accurate_disk_io);
        assert!(!parse("{}").accurate_disk_io);
        assert!(parse(r#"{"accurate_disk_io": true}"#).accurate_disk_io);
        // 非布尔值回退为关闭，而不是被当成“未知字段”原样保留。
        for bad in ["1", "\"true\"", "null"] {
            let s = parse(&format!("{{\"accurate_disk_io\": {bad}}}"));
            assert!(!s.accurate_disk_io, "{bad}");
            let out: Value = serde_json::from_str(&s.to_json()).unwrap();
            assert_eq!(out["accurate_disk_io"], false);
        }
    }

    #[test]
    fn 部分字段缺失时其余照常读取() {
        let s = parse(r#"{"view": "group", "sort": {"key": "name"}, "interval_index": 3}"#);
        assert_eq!(s.view, ViewMode::Group);
        assert_eq!(s.interval_index, 3);
        assert_eq!(s.sort_key, SortKey::Name);
        // 方向缺失：名称列默认升序。
        assert!(!s.descending);
        assert_eq!(s.page, Page::Processes);
        assert_eq!(s.window, None);
    }

    #[test]
    fn 页面仍按数字读写() {
        let saved = [
            (0, Page::Processes),
            (1, Page::Performance),
            (3, Page::Startup),
            (4, Page::Services),
            (5, Page::Connections),
        ];
        for (number, page) in saved {
            let s = parse(&format!(r#"{{"page": {number}}}"#));
            assert_eq!(s.page, page);
            let written: Value = serde_json::from_str(&s.to_json()).unwrap();
            assert_eq!(written["page"], number);
        }
        // 设置页、越界值与类型不对都回到默认页。
        for bad in ["2", "-1", "6", "1.5", r#""1""#] {
            assert_eq!(parse(&format!(r#"{{"page": {bad}}}"#)).page, Page::Processes, "{bad}");
        }
    }

    #[test]
    fn 超过_1_mb_的文件视为损坏() {
        let dir = temp_dir("big");
        fs::create_dir_all(&dir).unwrap();
        let store = Store::new(&dir);
        let mut text = String::from("{\"view\": \"tree\", \"pad\": \"");
        text.push_str(&"x".repeat(MAX_FILE_BYTES as usize));
        text.push_str("\"}");
        fs::write(store.path(), text).unwrap();
        assert_eq!(store.load().unwrap(), (Settings::default(), LoadOutcome::Corrupt));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 数值越界被忽略或夹紧() {
        let s = parse(
            r#"{"interval_index": 9, "page": -1,
                "window": {"x": 0, "y": 0, "width": 0, "height": 100},
                "columns": {"pid": 1, "cpu": 99999, "memory": -5}}"#,
        );
        assert_eq!(s.interval_index, 1);
        assert_eq!(s.page, Page::Processes);
        assert_eq!(s.window, None);
        assert_eq!(s.columns.pid, tables::PROCESS_COLUMNS[1].min);
        assert_eq!(s.columns.cpu, tables::MAX_WIDTH);
        assert_eq!(s.columns.memory, tables::PROCESS_COLUMNS[3].min);
        let big = parse(r#"{"window": {"x": 99999999999, "y": 0, "width": 10, "height": 10}}"#);
        assert_eq!(big.window, None);
    }

    #[test]
    fn 名称列宽度缺省自动且可往返() {
        assert_eq!(parse(r#"{"columns": {"pid": 80}}"#).name_width, None);
        assert!(!Settings::default().to_json().contains(r#""name""#));
        let s = Settings { name_width: Some(260.0), ..Settings::default() };
        assert_eq!(parse(&s.to_json()).name_width, Some(260.0));
        assert_eq!(parse(r#"{"columns": {"name": 5}}"#).name_width, Some(tables::PROCESS_COLUMNS[0].min));
        assert_eq!(parse(r#"{"columns": {"name": 99999}}"#).name_width, Some(tables::MAX_WIDTH));
        assert_eq!(parse(r#"{"columns": {"name": 0}}"#).name_width, None);
    }

    #[test]
    fn 未知字段被忽略且保存时保留() {
        let s = parse(r#"{"view": "tree", "future": {"a": [1, 2]}, "another": "x"}"#);
        assert_eq!(s.view, ViewMode::Tree);
        let out: Value = serde_json::from_str(&s.to_json()).unwrap();
        assert_eq!(out["future"]["a"][1], 2);
        assert_eq!(out["another"], "x");
        assert_eq!(out["view"], "tree");
    }

    #[test]
    fn 免提醒与接管意愿分别保存() {
        assert!(!parse(r#"{"replace_taskmgr":true}"#).skip_taskmgr_prompt);
        assert!(!parse(r#"{"skip_taskmgr_prompt":"yes"}"#).skip_taskmgr_prompt);
        let s = parse(&parse(r#"{"skip_taskmgr_prompt":true}"#).to_json());
        assert!(s.skip_taskmgr_prompt && !s.replace_taskmgr);
    }

    #[test]
    fn 接管任务管理器开关默认关闭且类型不对时回退() {
        assert!(!Settings::default().replace_taskmgr);
        assert!(!parse("{}").replace_taskmgr);
        assert!(parse(r#"{"replace_taskmgr": true}"#).replace_taskmgr);
        assert!(!parse(r#"{"replace_taskmgr": "yes"}"#).replace_taskmgr);
        let out: Value = serde_json::from_str(&parse(r#"{"replace_taskmgr": true}"#).to_json()).unwrap();
        assert_eq!(out["replace_taskmgr"], true);
    }

    #[test]
    fn 旧版树形开关迁移为视图模式() {
        assert_eq!(parse(r#"{"tree": true}"#).view, ViewMode::Tree);
        assert_eq!(parse(r#"{"tree": false}"#).view, ViewMode::Flat);
        // 新字段优先；未识别的取值回退到旧开关 / 默认。
        assert_eq!(parse(r#"{"tree": true, "view": "group"}"#).view, ViewMode::Group);
        assert_eq!(parse(r#"{"tree": true, "view": "bogus"}"#).view, ViewMode::Tree);
        assert_eq!(parse(r#"{"view": 3}"#).view, ViewMode::Flat);
        // 保存后不再写出旧字段。
        let out: Value = serde_json::from_str(&parse(r#"{"tree": true}"#).to_json()).unwrap();
        assert_eq!(out["view"], "tree");
        assert!(out.get("tree").is_none());
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tml-settings-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn 便携标记查询失败不能当成缺失() {
        let dir = temp_dir("marker");
        fs::create_dir(&dir).unwrap();
        assert!(!Store::has_portable_marker(&dir).unwrap());
        fs::write(dir.join("TaskManagerLite.portable.txt"), b"").unwrap();
        assert!(Store::has_portable_marker(&dir).unwrap());
        // Windows 文件名含非法字符，元数据查询返回无效名称。
        assert!(Store::has_portable_marker(&dir.join("invalid?")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn 读取缺失与损坏的文件() {
        let dir = temp_dir("load");
        let store = Store::new(&dir);
        assert_eq!(store.load().unwrap(), (Settings::default(), LoadOutcome::Missing));
        fs::create_dir_all(&dir).unwrap();
        fs::write(store.path(), b"{\"view\": \"tr").unwrap();
        assert_eq!(store.load().unwrap(), (Settings::default(), LoadOutcome::Corrupt));
        fs::write(store.path(), [0xff, 0xfe, 0x00, 0x80]).unwrap();
        assert_eq!(store.load().unwrap(), (Settings::default(), LoadOutcome::Corrupt));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 独占时不能判为损坏且解锁后可恢复原设置() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = temp_dir("locked");
        let store = Store::new(&dir);
        let expected = sample();
        store.save(&expected).unwrap();
        let lock = fs::OpenOptions::new().read(true).share_mode(0).open(store.path()).unwrap();
        assert_eq!(store.load().unwrap_err().raw_os_error(), Some(32));
        drop(lock);
        assert_eq!(store.load().unwrap(), (expected, LoadOutcome::Loaded));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn 保存覆盖旧文件且不留临时文件() {
        let dir = temp_dir("save");
        let store = Store::new(dir.join("nested"));
        let s = sample();
        store.save(&s).unwrap();
        assert_eq!(store.load().unwrap(), (s.clone(), LoadOutcome::Loaded));
        let s2 = Settings { view: ViewMode::Flat, page: Page::Processes, ..s };
        store.save(&s2).unwrap();
        assert_eq!(store.load().unwrap(), (s2, LoadOutcome::Loaded));
        let names: Vec<_> =
            fs::read_dir(dir.join("nested")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(names, vec![FILE_NAME.to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 保存失败时旧文件不受影响() {
        let dir = temp_dir("fail");
        let store = Store::new(&dir);
        let s = sample();
        store.save(&s).unwrap();
        // 把正式文件换成同名目录，改名必然失败；旧的临时文件也应被清理。
        let blocked = Store::new(dir.join("blocked"));
        fs::create_dir_all(blocked.path()).unwrap();
        assert!(blocked.save(&s).is_err());
        assert_eq!(fs::read_dir(dir.join("blocked")).unwrap().count(), 1);
        assert_eq!(store.load().unwrap(), (s, LoadOutcome::Loaded));
        let _ = fs::remove_dir_all(&dir);
    }
}
