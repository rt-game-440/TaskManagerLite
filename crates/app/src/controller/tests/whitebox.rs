//! 跨模块白盒用例：使用真实的 Slint 绑定、合成快照和内存通道，不操作桌面上的进程。
//! 单独运行本组：cargo test -p tml-app whitebox

use super::*;
use crate::highlight::{CHANGE_EXITED, ChangeTracker};
use crate::history::History;
use std::sync::mpsc::Receiver;

mod gpu_memory;
mod startup;

pub(in crate::controller) fn fixture() -> (AppWindow, Rc<Controller>, Receiver<Command>) {
    let ui = crate::toolbar_fit::headless_window();
    let (sampler, commands) = SamplerHandle::test_channel();
    let mut settings = Settings::default();
    settings.view = ViewMode::Flat;
    settings.details.clear();
    settings.close_to_tray = false;
    let c = Controller::new(&ui, sampler, Log::default(), settings, None);
    (ui, c, commands)
}

#[test]
fn 关闭到托盘时结束未作答的提醒并保留确认结果() {
    let (ui, c, _commands) = fixture();
    for skip in [false, true] {
        ui.set_taskmgr_prompt(true);
        ui.set_taskmgr_skip(skip);
        c.dismiss_taskmgr_on_close();
        assert!(!ui.get_taskmgr_prompt());
        assert_eq!(c.settings.borrow().skip_taskmgr_prompt, skip);
    }

    // 确认替换后已记住免提醒，恢复窗口时仍需看到授权进度或失败说明。
    ui.set_taskmgr_prompt(true);
    ui.set_taskmgr_skip(false);
    c.dismiss_taskmgr_on_close();
    assert!(ui.get_taskmgr_prompt());
    assert!(c.settings.borrow().skip_taskmgr_prompt);
}

fn sample(usage: f32, processes: Option<Vec<Process>>) -> Sample {
    let fresh = processes.is_some();
    let snapshot = ProcessSnapshot { processes: processes.unwrap_or_default() };
    Sample {
        peaks: snapshot.peaks(),
        snapshot,
        processes_fresh: fresh,
        readings: vec![(resources::CPU.into(), Some(f64::from(usage)))],
        system: SystemMetrics { cpu_usage: usage, ..Default::default() },
        cpu: tml_core::CpuSample { per_core: vec![usage], ..Default::default() },
        memory: Default::default(),
        memory_hardware: None,
        networks: vec![],
        disks: vec![],
        gpus: vec![],
        gpu_memory: None,
        app_pids: None,
        app_windows: None,
        disk_source: Default::default(),
    }
}

#[test]
fn selection_follows_identity_across_sort_tree_filter_and_group() {
    let (ui, c, commands) = fixture();
    let (snapshot, _) = group();
    c.state.borrow_mut().snapshot = snapshot;
    ui.invoke_sort_by(sort_index(SortKey::Pid));
    ui.invoke_select(1);
    ui.invoke_sort_by(sort_index(SortKey::Pid));
    assert_eq!(ui.get_selected(), 2);
    assert_eq!(c.selected_process().unwrap().0.pid, 11);

    ui.invoke_view_changed(view_mode_index(ViewMode::Tree));
    let parent = c.rows.iter().position(|row| row.pid == 10).unwrap();
    ui.invoke_toggle(parent as i32);
    assert_eq!(ui.get_selected(), -1);
    ui.invoke_filter_edited("svc".into());
    assert_eq!(c.rows.row_count(), 1);
    assert!(c.reveal_pid(11));
    assert!(c.state.borrow().opts.filter.is_empty());
    assert_eq!(c.rows.row_data(ui.get_selected() as usize).unwrap().depth, 1);

    ui.invoke_view_changed(view_mode_index(ViewMode::Group));
    assert!(matches!(commands.try_recv(), Ok(Command::Apps(true))));
    assert_eq!(c.rows.row_count(), 4, "窗口信息未到时保留旧列表");
    c.on_sample(sample(0.0, Some(vec![p(99, 0, "other")])));
    let old_row = c.rows.iter().position(|row| row.pid == 11).unwrap();
    ui.invoke_select(old_row as i32);
    assert_eq!(c.selected_process().unwrap().0.pid, 11, "旧行仍对应原进程");
    let mut grouped = sample(0.0, Some(group().0.processes));
    grouped.app_pids = Some([10, 20].into());
    c.on_sample(grouped);
    assert!(c.rows.row_data(0).unwrap().header);
    assert!(c.reveal_pid(11));
    assert_eq!(c.rows.row_data(ui.get_selected() as usize).unwrap().pid, 11);
    ui.invoke_view_changed(view_mode_index(ViewMode::Flat));
    assert!(matches!(commands.try_recv(), Ok(Command::Apps(false))));
    assert!(c.state.borrow().app_pids.is_none());
}

#[test]
fn metrics_keep_rows_and_resume_skips_the_first_delta() {
    let (ui, c, commands) = fixture();
    let full = |cpu| sample(cpu, Some(vec![p(11, 0, "app")]));
    c.on_sample(full(0.0));
    ui.invoke_select(0);
    c.on_sample(sample(20.0, None));
    assert_eq!(ui.get_process_count(), 1);
    assert_eq!(c.selected_process().unwrap().0.pid, 11);
    assert_eq!(c.state.borrow().changes.ghost_count(), 0);
    ui.invoke_interval_changed(3);
    assert!(matches!(commands.try_recv(), Ok(Command::Interval(None))));
    ui.invoke_interval_changed(1);
    assert!(matches!(commands.try_recv(), Ok(Command::Interval(Some(d))) if d == Duration::from_secs(1)));
    c.on_sample(full(99.0)); // 覆盖暂停期间的差值，不属于有效曲线。
    c.on_sample(full(30.0));
    ui.invoke_history_window_changed(Window::Min10.index());
    let s = c.state.borrow();
    assert_eq!(s.graph_window(), Window::Min10);
    assert_eq!(ui.get_history_window_index(), Window::Min10.index());
    let h = s.resources.history(resources::CPU);
    assert_eq!(h.window_stats(Instant::now()), Some((20.0, 30.0, 25.0)));
    assert_eq!(h.layer_summary(Instant::now(), Window::Min10), Some((30.0, 25.0)));
    assert!(h.stats().1 > 0);
}

#[test]
fn column_and_view_indices_round_trip_through_settings() {
    use tml_core::DetailColumn;
    for key in [SortKey::Name, SortKey::Pid, SortKey::Cpu, SortKey::Memory, SortKey::Disk]
        .into_iter()
        .chain(DetailColumn::ALL.map(SortKey::Detail))
    {
        for view in [ViewMode::Flat, ViewMode::Tree, ViewMode::Group] {
            let mut s = Settings::default();
            s.view = view;
            s.sort_key = key;
            let (loaded, ok) = Settings::parse(&s.to_json());
            assert!(ok);
            assert_eq!(sort_key(sort_index(loaded.sort_key)), key);
            assert_eq!(view_mode(view_mode_index(loaded.view)), view);
        }
    }
    for invalid in [i32::MIN, -1, 99, i32::MAX] {
        assert_eq!(sort_key(invalid), SortKey::Cpu);
        assert_eq!(view_mode(invalid), ViewMode::Flat);
    }
}

#[test]
fn active_gpus_column_is_independent_and_restores_width_and_sort() {
    use tml_core::DetailColumn::{ActiveGpus, Gpu};
    let (ui, c, commands) = fixture();
    let cols = ui.global::<Columns>();
    let choices = cols.get_choices();
    let i = choices.iter().position(|item| item.title == "正使用的 GPU").unwrap();
    assert_eq!(choices.row_data(i - 1).unwrap().title, "GPU");
    assert!(!choices.row_data(i).unwrap().shown);
    cols.invoke_toggle_detail(i as i32);
    assert!(matches!(commands.try_recv(), Ok(Command::ActiveGpus(true))));
    let layout = || crate::screenshot::table_layout(&ui, "process");
    assert_eq!(layout().widths.row_data(5), Some(300.0));
    ui.global::<crate::Tables>().invoke_resize(layout(), 5, 382.0);
    ui.invoke_sort_by(sort_index(SortKey::Detail(ActiveGpus)));
    assert!(ui.get_sort_descending(), "首次点击优先显示有负载的进程");
    let state = c.state.borrow();
    let mut saved = Settings::default();
    saved.details = state.details.clone();
    saved.sort_key = state.opts.sort_key;
    drop(state);
    let (loaded, ok) = Settings::parse(&saved.to_json());
    assert!(ok && crate::details::needs_active_gpus(&loaded.details));
    assert!(!crate::details::needs_gpu(&loaded.details));
    assert_eq!(loaded.details[0].width, 382.0);
    assert_eq!(loaded.sort_key, SortKey::Detail(ActiveGpus));
    cols.invoke_toggle_detail(i as i32 - 1);
    assert!(matches!(commands.try_recv(), Ok(Command::Gpu(true))));
    cols.invoke_toggle_detail(i as i32 - 1);
    assert!(matches!(commands.try_recv(), Ok(Command::Gpu(false))));
    cols.invoke_toggle_detail(i as i32);
    assert!(matches!(commands.try_recv(), Ok(Command::ActiveGpus(false))));
    assert_eq!(sort_key(ui.get_sort_key()), SortKey::Cpu);
    assert!(commands.try_recv().is_err());
    cols.invoke_toggle_detail(i as i32);
    cols.invoke_reset_details();
    assert_eq!(c.state.borrow().details, crate::details::default_shown());
    assert_eq!(c.state.borrow().details[0].column, Gpu);
}

/// 语言是进程全局状态。请求截图时仅在独立进程中运行指定用例，避免干扰并行的中文断言。
fn screenshot_fixture(test: &str, output_var: &str) -> Option<(AppWindow, Rc<Controller>, Option<std::path::PathBuf>)> {
    let output = std::env::var_os(output_var).map(std::path::PathBuf::from);
    if output.is_some() && std::env::var_os("TML_HOVER_CHILD").is_none() {
        let (_, module) = module_path!().split_once("::").unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::{test}")])
            .env("TML_HOVER_CHILD", "1")
            .output().expect("启动独立截图测试");
        let log = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success() && log.contains("1 passed"),
            "截图测试 {test} 未通过：{log}{}", String::from_utf8_lossy(&result.stderr));
        return None;
    }
    let (ui, c, _) = fixture();
    let english = output.is_some() && std::env::var("TML_LANG").as_deref() == Ok("en");
    if english { crate::i18n::set_lang(crate::i18n::Lang::En); }
    ui.invoke_set_dark(!english);
    Some((ui, c, output))
}

#[test]
fn peak_hover_uses_historical_processes_and_device_ids() {
    use slint::platform::{WindowEvent, update_timers_and_animations};
    let Some((ui, c, shots)) = screenshot_fixture("peak_hover_uses_historical_processes_and_device_ids", "TML_PEAK_SHOTS") else { return };
    ui.set_page(Page::Performance);
    let window = ui.window();
    window.set_size(slint::LogicalSize::new(1024.0, 680.0));
    c.on_sample(sample(0.0, Some(vec![])));
    let mut editor = p(10, 0, "Editor.exe");
    editor.private_working_set = 2 << 30;
    let mut transfer = p(11, 0, "VeryLongDownloadClientForTestingTextOverflow.exe");
    transfer.net_rate = Some(65536.0);
    let mut data = sample(0.0, Some(vec![editor, transfer, p(12, 0, "Game.exe")]));
    data.system.memory_total = 16 << 30;
    data.system.memory_used = 8 << 30;
    data.readings.push((resources::MEMORY.into(), Some(data.system.memory_used as f64)));
    for id in ["network:1", "network:2"] {
        data.networks.push(tml_core::NetworkAdapter {
            id: id.into(), name: "Ethernet".into(), recv: Some(65536.0), send: Some(0.0), ..Default::default()
        });
        data.readings.push((id.into(), Some(65536.0)));
    }
    for (id, index) in [("gpu:b:0", 2), ("gpu:a:0", 0)] {
        data.gpus.push(tml_core::Gpu {
            id: id.into(), name: "Graphics".into(), usage: Some(45.0), peak_process: Some(index), ..Default::default()
        });
    }
    data.readings.extend([("gpu:a:0".into(), Some(45.0)), ("gpu:b:0".into(), Some(45.0))]);
    c.on_sample(data);
    // 固定绘制时间，避免多次截图耗时超过最后一个点的悬停范围。
    let now = Instant::now();
    // 历史快照里的进程已退出，PID 被复用。悬停不能按当前列表重新查名字。
    let mut reused = p(10, 0, "Other.exe");
    reused.key.create_time += 1;
    c.state.borrow_mut().snapshot.processes = vec![reused];
    for (id, name) in [
        ("memory", "Editor.exe"), ("gpu:b:0", "Game.exe"), ("gpu:a:0", "Editor.exe"),
        ("network:1", "VeryLongDownloadClient"), ("network:2", "VeryLongDownloadClient"),
    ] {
        assert!(c.select_resource(id));
        window.take_snapshot().unwrap();
        c.update_resources(&c.state.borrow(), now);
        let w = ui.get_graph_width();
        let position = slint::LogicalPosition::new(ui.get_graph_x() + w - 2.0, ui.get_graph_y() + 40.0);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        update_timers_and_animations();
        let hover = ui.get_graph_hover();
        assert!(hover.active && hover.dot_visible, "{id}");
        assert!(hover.card_x >= 0.0 && hover.card_x + hover.card_width < w);
        let line = hover.lines.row_data(2).unwrap();
        assert!(line.contains(name), "{id} {line}");
        if let Some(dir) = &shots {
            let path = dir.join(format!("{}.bmp", id.replace(':', "-")));
            crate::screenshot::write_bmp(&path, &window.take_snapshot().unwrap()).unwrap();
        }
    }
}

#[test]
fn active_gpus_long_cell_hover() {
    use slint::platform::{WindowEvent, update_timers_and_animations};
    let Some((ui, c, shot)) = screenshot_fixture("active_gpus_long_cell_hover", "TML_GPU_TIP_SHOT") else { return };
    let window = ui.window();
    window.set_size(slint::LogicalSize::new(1080.0, 520.0));
    let cols = ui.global::<Columns>();
    let index = tml_core::DetailColumn::ALL.iter().position(|&col| col == tml_core::DetailColumn::ActiveGpus).unwrap();
    cols.invoke_toggle_detail(index as i32 - 1);
    cols.invoke_toggle_detail(index as i32);
    let mut app = p(10, 0, "Studio.exe");
    app.gpu_usage = Some(21.0);
    app.active_gpus = Some(vec![
        tml_core::ActiveGpu { index: 0, name: "Intel(R) Iris(R) Xe Graphics".into() },
        tml_core::ActiveGpu { index: 1, name: "NVIDIA GeForce RTX 4070".into() },
        tml_core::ActiveGpu { index: 2, name: "NVIDIA GeForce RTX 4070".into() },
    ]);
    let mut render = p(11, 0, "Render.exe");
    render.gpu_usage = Some(8.5);
    render.active_gpus = Some(vec![app.active_gpus.as_ref().unwrap()[1].clone()]);
    let mut idle = p(12, 0, "Editor.exe");
    idle.gpu_usage = Some(0.0);
    idle.active_gpus = Some(vec![]);
    c.on_sample(sample(0.0, Some(vec![app, render, idle])));
    ui.invoke_sort_by(sort_index(SortKey::Pid));
    assert!(c.rows.row_data(0).unwrap().extra.row_data(1).unwrap().contains("GPU 1 · NVIDIA"));
    assert_eq!(c.rows.row_data(0).unwrap().active_gpus_tip.lines().count(), 3);
    window.take_snapshot().unwrap();
    window.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(840.0, 124.0) });
    update_timers_and_animations();
    let before = window.take_snapshot().unwrap();
    std::thread::sleep(Duration::from_millis(700));
    update_timers_and_animations();
    let frame = window.take_snapshot().unwrap();
    if let Some(path) = shot {
        crate::screenshot::write_bmp(&path, &frame).unwrap();
    }
    let changed = before.as_bytes().iter().zip(frame.as_bytes()).filter(|(a, b)| a != b).count();
    assert!(changed > 1000, "悬停应显示完整显卡信息");
}

#[test]
fn optional_columns_only_request_sampling_while_needed() {
    use tml_core::DetailColumn;
    let (ui, _controller, commands) = fixture();
    let cols = ui.global::<Columns>();
    let toggle = |column| {
        let i = DetailColumn::ALL.iter().position(|&c| c == column).unwrap();
        cols.invoke_toggle_detail(i as i32);
    };
    toggle(DetailColumn::Gpu);
    assert!(matches!(commands.try_recv(), Ok(Command::Gpu(true))));
    ui.invoke_sort_by(sort_index(SortKey::Detail(DetailColumn::Gpu)));
    assert_eq!(sort_key(ui.get_sort_key()), SortKey::Detail(DetailColumn::Gpu));
    toggle(DetailColumn::Gpu);
    assert!(matches!(commands.try_recv(), Ok(Command::Gpu(false))));
    assert_eq!(sort_key(ui.get_sort_key()), SortKey::Cpu);
    assert!(ui.get_sort_descending());

    // “服务”列和进程类型色条共用一份宿主信息，关闭其一不能提前停采。
    let settings = ui.global::<crate::SettingsData>();
    settings.invoke_row_marks_toggled(true);
    assert!(matches!(commands.try_recv(), Ok(Command::Services(true))));
    toggle(DetailColumn::Services);
    toggle(DetailColumn::Services);
    assert!(commands.try_recv().is_err());
    settings.invoke_row_marks_toggled(false);
    assert!(matches!(commands.try_recv(), Ok(Command::Services(false))));
}

#[test]
fn reused_pid_keeps_live_children_on_the_new_parent() {
    let (ui, c, _) = fixture();
    let old = p(10, 0, "old");
    let mut current = p(10, 0, "new");
    current.key.create_time = 20;
    let child = p(30, 10, "child");
    c.on_sample(sample(0.0, Some(vec![old])));
    c.on_sample(sample(0.0, Some(vec![current.clone(), child.clone()])));
    // 合成的 PID 只用于验证列表父链和选择。实际结束操作会另行查询系统进程。
    let row_tree = |name: &str| {
        let Some(row) = c.rows.iter().position(|r| r.name.as_str() == name) else { return Vec::new() };
        ui.invoke_select(row as i32);
        c.selected_process().map_or_else(Vec::new, |(key, ..)| tml_core::tree_from(&c.state.borrow().snapshot, key))
    };
    let live = row_tree("new");
    let stale = row_tree("old");
    assert_eq!(live, vec![child.key, current.key]);
    assert!(stale.is_empty(), "旧行名单：{stale:?}");
    let s = c.state.borrow();
    let old = s.snapshot.processes.iter().find(|p| p.exited).unwrap();
    assert!(tml_core::tree_from(&s.snapshot, old.key).is_empty());
    assert!(process_control::app_row_keys(&s.snapshot, old.key, true).is_empty());
    assert_eq!(process_control::app_row_keys(&s.snapshot, current.key, true), live);
    let view = build_group_view(&s.snapshot, &HashSet::from([10]), &s.opts);
    assert!(view.iter().find(|r| r.process() == Some(2)).unwrap().totals.is_none());
}

#[test]
fn paused_tree_cannot_target_a_reused_pid() {
    let (ui, c, _) = fixture();
    // 只读探测本测试进程的 PID，故意给它不可能匹配的旧创建时间。
    let mut stale = p(std::process::id(), 0, "old");
    stale.key.create_time = 1;
    c.on_sample(sample(0.0, Some(vec![stale])));
    ui.invoke_select(0);
    ui.invoke_interval_changed(3);
    c.update_control_menu(&ui);
    assert!(!ui.global::<crate::ProcessMenu>().get_can_end_tree());
    ui.invoke_end_tree();
    assert_eq!(ui.get_confirm_kind(), ConfirmKind::None, "暂停后不能沿用旧行发起确认");
    assert!(!c.end_tree.busy.get());
}

#[test]
fn ghost_selection_is_read_only_even_when_paused() {
    let (ui, c, _) = fixture();
    let mut proc = p(71, 0, "sleep");
    proc.counters.suspended = true;
    c.on_sample(sample(0.0, Some(vec![proc.clone()])));
    ui.invoke_select(0);
    c.on_sample(sample(0.0, Some(vec![])));
    ui.invoke_interval_changed(3);
    assert_eq!(ui.get_selected(), 0);
    assert_eq!(ui.get_process_count(), 0);
    assert!(!ui.get_can_end_selection());
    assert!(c.selected_process().is_none());
    assert!(!c.reveal_pid(71));
    ui.invoke_select(0);
    ui.invoke_end_tree();
    assert_eq!(ui.get_confirm_kind(), ConfirmKind::None);
    let s = c.state.borrow();
    assert_eq!(s.selected, Some(proc.key), "保留复制所需的选择");
    let ghost = &s.snapshot.processes[0];
    assert_eq!(crate::details::cell(ghost, tml_core::DetailColumn::Status, None), "已退出");
    assert_eq!(c.rows.row_data(0).unwrap().change, CHANGE_EXITED);
}

#[test]
fn duplicate_names_and_numeric_search_identify_each_instance() {
    let (ui, c, _) = fixture();
    c.on_sample(sample(0.0, Some(vec![p(11, 0, "app"), p(12, 0, "App"), p(43, 0, "app42")])));
    assert!(c.rows.iter().all(|r| r.hint_pid == (r.pid != 43)));
    ui.invoke_filter_edited("4".into());
    assert_eq!(c.rows.row_count(), 1);
    assert!(c.rows.row_data(0).unwrap().hint_pid);
    ui.invoke_filter_edited("app42".into());
    assert!(!c.rows.row_data(0).unwrap().hint_pid);
}

#[test]
fn first_offscreen_action_only_reveals_and_clearing_filter_preserves_identity() {
    use slint::platform::{Key, WindowEvent};

    let (ui, c, _) = fixture();
    ui.window().set_size(slint::LogicalSize::new(760.0, 480.0));
    let draw = || { ui.window().take_snapshot().unwrap(); };
    // 用替代回调记录意图，测试不可能执行实际的进程操作。
    let requests = Rc::new(Cell::new(0));
    let count = requests.clone();
    ui.on_end_process(move || count.set(count.get() + 1));
    c.on_sample(sample(0.0, Some((1..=90).map(|id| p(id, 0, "node")).collect())));
    ui.invoke_sort_by(sort_index(SortKey::Pid));
    draw();
    ui.invoke_select(89);
    c.refresh_rows();
    draw();
    assert!(ui.get_locate_selection());
    ui.invoke_act_on_selection();
    draw();
    assert_eq!(requests.get(), 0);
    assert!(!ui.get_locate_selection());
    ui.invoke_act_on_selection();
    assert_eq!(requests.get(), 1);
    ui.invoke_filter_edited("90".into());
    draw();
    assert_eq!(ui.get_selected(), 0);
    ui.invoke_filter_edited("".into());
    draw();
    assert_eq!(ui.get_selected(), 89);
    assert!(!ui.get_locate_selection());
    assert_eq!(c.selected_process().unwrap().0.pid, 90);

    // 横向滚走名称后，Delete 也必须先定位，长按触发的重复事件不能继续执行。
    for (i, width) in [(0, 240.0), (2, 800.0)] {
        ui.global::<crate::Tables>().invoke_resize(crate::screenshot::table_layout(&ui, "process"), i, width);
    }
    draw();
    let position = slint::LogicalPosition::new(500.0, 320.0);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: -1500.0, delta_y: 0.0 });
    draw();
    assert!(ui.get_locate_selection());
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Delete.into() });
    draw();
    assert!(!ui.get_locate_selection());
    ui.window().dispatch_event(WindowEvent::KeyPressRepeated { text: Key::Delete.into() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Delete.into() });
    assert_eq!(requests.get(), 1);
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Delete.into() });
    assert_eq!(requests.get(), 2);
}

// 窗口加宽后侧边栏从图标宽度过渡到展开，按真实时间推进；走完再拖，否则分隔线还没到计算出的位置。
fn wait_for_sidebar(ui: &AppWindow) {
    ui.window().take_snapshot().unwrap();
    std::thread::sleep(Duration::from_millis(250));
    slint::platform::update_timers_and_animations();
}

/// 四个主页面共用一套表头：真实拖动每条分隔线都停在下限，双击伸缩列恢复铺满，重启后保留。
#[test]
fn every_page_table_stops_at_minimum_and_survives_restart() {
    use crate::screenshot::{drag_all_narrow, table_layout};
    use slint::platform::WindowEvent;
    let (ui, c, _commands) = fixture();
    ui.window().set_size(slint::LogicalSize::new(1080.0, 700.0));
    let cols = ui.global::<Columns>();
    cols.set_show_pid(true);
    for i in [2, 5, 13] {
        cols.invoke_toggle_detail(i);
    }
    wait_for_sidebar(&ui);
    for (page, name) in [(Page::Processes, "process"), (Page::Startup, "startup"), (Page::Services, "services"), (Page::Connections, "connections")] {
        ui.set_page(page);
        ui.window().dispatch_event(WindowEvent::PointerExited);
        ui.window().take_snapshot().unwrap();
        let full = table_layout(&ui, name);
        assert!((full.row_width - full.page_width).abs() < 0.01, "{name} 初始应铺满且不横向滚动");
        assert_eq!(drag_all_narrow(&ui, name), c.column_mins(name), "{name}");
        ui.window().take_snapshot().unwrap();
    }
    // 保存后由新的设置恢复。
    let mut saved = Settings::default();
    saved.tables = c.tables.borrow().changed();
    assert_eq!(saved.tables.len(), 3);
    let mut again = Tables::default();
    again.restore(&Settings::parse(&saved.to_json()).0.tables);
    for name in ["startup", "services", "connections"] {
        assert_eq!(again.get(name), c.tables.borrow().get(name));
    }
    ui.global::<crate::Tables>().invoke_reset(table_layout(&ui, "connections"), 0);
    let full = table_layout(&ui, "connections");
    assert!((full.row_width - full.page_width).abs() < 0.01);
    assert!(full.widths.row_data(0).unwrap() > 130.0);
}

/// 详情窗口是独立窗口，它的三张表也由控制器的同一份列宽驱动。
#[test]
fn details_window_tables_share_column_widths() {
    use slint::platform::{PointerEventButton::Left, WindowEvent};
    let (_ui, c, _commands) = fixture();
    c.open_details(p(std::process::id(), 0, "self").key, "self".into());
    let guard = c.details.window.borrow();
    let w = guard.as_ref().unwrap();
    w.window().set_size(slint::LogicalSize::new(1300.0, 560.0));
    for (tab, name, y) in [(0, "modules", 90.0), (1, "threads", 90.0), (2, "handles", 130.0)] {
        w.set_tab(tab);
        w.set_error("".into());
        w.window().dispatch_event(WindowEvent::PointerExited);
        w.window().take_snapshot().unwrap();
        let widths = || c.tables.borrow().get(name).unwrap().widths(1300.0, None);
        for i in 0..widths().len() {
            let x = widths()[..=i].iter().sum::<f32>() - 2.0;
            let at = |x: f32| slint::LogicalPosition::new(x, y);
            w.window().dispatch_event(WindowEvent::PointerMoved { position: at(x) });
            w.window().dispatch_event(WindowEvent::PointerPressed { position: at(x), button: Left });
            w.window().dispatch_event(WindowEvent::PointerMoved { position: at(x - 3000.0) });
            w.window().dispatch_event(WindowEvent::PointerReleased { position: at(x - 3000.0), button: Left });
        }
        assert_eq!(widths(), c.column_mins(name), "{name}");
        w.window().take_snapshot().unwrap();
    }
}

#[test]
fn empty_results_require_a_loaded_nonempty_source_and_a_filter() {
    let (ui, _c, _) = fixture();
    macro_rules! check {
        ($data:ty) => {{
            let data = ui.global::<$data>();
            data.set_filter("missing".into());
            assert!(!data.get_no_match());
            data.set_has_source(true);
            assert!(data.get_no_match());
            data.set_filter("".into());
            assert!(!data.get_no_match());
        }};
    }
    check!(crate::StartupData);
    check!(crate::ServiceData);
    check!(crate::ConnectionData);
}

#[test]
fn returning_process_is_not_counted_as_a_ghost() {
    let mut changes = ChangeTracker::default();
    let t = Instant::now();
    let duration = Duration::from_millis(1500);
    let live = vec![p(11, 0, "app"), p(13, 0, "service")];
    let mut missing = vec![];
    changes.apply(&live, &mut missing, t, duration, true);
    assert_eq!(changes.change_of(live[0].key), CHANGE_EXITED);
    let mut restored = live.clone();
    let changes_seen = changes.apply(&missing, &mut restored, t + Duration::from_secs(1), duration, true);
    assert_eq!(changes_seen, (0, 0));
    let exited = changes.change_of(live[0].key) == CHANGE_EXITED;
    assert_eq!((restored.len() - changes.ghost_count(), exited), (live.len(), false));
}

#[test]
fn connections_page_survives_settings_round_trip() {
    for page in [Page::Processes, Page::Performance, Page::Startup, Page::Services, Page::Connections] {
        let mut s = Settings::default();
        s.page = page;
        let saved = s.to_json();
        let (loaded, ok) = Settings::parse(&saved);
        assert!(ok);
        assert_eq!(loaded.page, page);
    }
}

#[test]
fn expired_point_before_gap_does_not_scale_the_visible_graph() {
    let t = Instant::now();
    let mut wrong = vec![];
    for window in Window::ALL {
        let mut h = History::default();
        let now = t + window.duration() + Duration::from_secs(2);
        h.push(t, Some(100_000_000.0));
        h.push(now - Duration::from_secs(1), None);
        h.push(now, Some(1_000_000.0));
        if h.max_in(now, window) != 1_000_000.0 {
            wrong.push((window, h.max_in(now, window)));
        }
    }
    assert!(wrong.is_empty(), "错误量程来源（窗口、最大值）：{wrong:?}");
}

#[test]
fn reveal_opens_all_collapsed_ancestors() {
    let (ui, c, _) = fixture();
    // 64 条父子边为对照，再多一层仍应能展开根节点。
    for depth in [64, 65, 256] {
        let mut s = c.state.borrow_mut();
        s.opts.mode = ViewMode::Tree;
        s.snapshot.processes = (1..=depth + 1).map(|id| p(id, id - 1, "node")).collect();
        let root = s.snapshot.processes[0].key;
        s.opts.collapsed.insert(root);
        drop(s);
        c.refresh_rows();
        assert_eq!(c.rows.row_count(), 1);
        assert!(c.reveal_pid(depth + 1), "无法跳转到深度 {depth}");
        assert_eq!(ui.get_selected(), depth as i32);
    }
}

#[test]
fn module_paths_render_across_column_widths() {
    use crate::{ModuleRow, ProcessDetailsWindow};
    use slint::platform::{WindowEvent, update_timers_and_animations};
    crate::toolbar_fit::init_headless();
    let w = ProcessDetailsWindow::new().unwrap();
    let g = w.global::<crate::Tables>();
    g.on_layout(|name, page, hidden, _| columns::layout_of(&Tables::default(), &Default::default(), name, page, hidden));
    g.set_revision(1);
    let rows = [("plugins", "a.dll"), ("another", "a.dll"), ("plugins", "module-with-a-very-long-name.dll")].map(|(folder, name)| ModuleRow {
        name: name.into(),
        path: format!(r"C:\Program Files\Example Application\{folder}\{name}").into(),
        folder: folder.into(),
        ..Default::default()
    });
    w.set_modules(ModelRc::new(VecModel::from(Vec::from(rows))));
    for width in [960.0, 1300.0, 960.0] {
        w.window().set_size(slint::LogicalSize::new(width, 560.0));
        let frame = w.window().take_snapshot().unwrap();
        assert_eq!(frame.width(), width as u32);
    }
    let path = w.get_modules().row_data(0).unwrap().path;
    w.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(240.0, 120.0) });
    update_timers_and_animations();
    assert!(w.get_module_tip().is_empty());
    std::thread::sleep(Duration::from_millis(550));
    update_timers_and_animations();
    assert_eq!(w.get_module_tip(), path);
    let frame = w.window().take_snapshot().unwrap();
    if let Some(file) = std::env::var_os("TML_MODULE_TIP_SHOT") {
        crate::screenshot::write_bmp(std::path::Path::new(&file), &frame).unwrap();
    }
    w.window().dispatch_event(WindowEvent::PointerExited);
    update_timers_and_animations();
    assert!(w.get_module_tip().is_empty());
    // 同名文件分处两个目录，不能沿用上一行的提示。
    w.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(240.0, 150.0) });
    update_timers_and_animations();
    std::thread::sleep(Duration::from_millis(550));
    update_timers_and_animations();
    assert_eq!(w.get_module_tip(), w.get_modules().row_data(1).unwrap().path);
    assert_ne!(w.get_module_tip(), path);
}

/// 用真实指针事件拖动表头换列：换位、松手落定、Esc 取消、首列固定、单击仍排序、调列宽不受影响、重启后保留。
#[test]
fn dragging_a_header_reorders_columns() {
    use crate::screenshot::table_layout;
    use slint::platform::{Key, PointerEventButton::Left, WindowEvent};
    let (ui, c, _commands) = fixture();
    ui.window().set_size(slint::LogicalSize::new(1080.0, 700.0));
    wait_for_sidebar(&ui);
    let send = |e| ui.window().dispatch_event(e);
    let at = |x: f32| slint::LogicalPosition::new(ui.get_sidebar_width() + x, 82.0);
    let press = |x: f32| {
        send(WindowEvent::PointerMoved { position: at(x) });
        send(WindowEvent::PointerPressed { position: at(x), button: Left });
    };
    let mv = |x: f32| send(WindowEvent::PointerMoved { position: at(x) });
    let up = |x: f32| send(WindowEvent::PointerReleased { position: at(x), button: Left });
    let order = |name: &str| c.tables.borrow().get(name).unwrap().order.clone();
    let settle = || (0..200).for_each(|_| c.step_motion(0.008, true));
    let motion = |name: &str| table_layout(&ui, name).motion;
    for (page, name) in [(Page::Processes, "process"), (Page::Startup, "startup"), (Page::Services, "services"), (Page::Connections, "connections")] {
        ui.set_page(page);
        send(WindowEvent::PointerExited);
        ui.window().take_snapshot().unwrap();
        let first = order(name);
        let l = table_layout(&ui, name);
        let (left, width) = |i| -> (f32, f32) { (l.lefts.row_data(i).unwrap(), l.widths.row_data(i).unwrap()) }(3);
        let end = l.page_width - 30.0;
        // 移动不到 6 像素仍是单击。
        let sort = ui.get_sort_key();
        press(left + 20.0);
        mv(left + 24.0);
        assert!(motion(name).row_data(3).unwrap().level == 0);
        up(left + 24.0);
        if page == Page::Processes {
            assert_ne!(ui.get_sort_key(), sort, "单击表头仍然排序");
        }
        let sort = ui.get_sort_key();
        // 拖到最左：停在首列右边。
        press(left + 20.0);
        mv(left - 40.0);
        assert_eq!(motion(name).row_data(3).unwrap().level, 2, "{name}");
        mv(30.0);
        ui.window().take_snapshot().unwrap();
        assert_eq!(order(name)[..2], [0, 3], "{name}");
        // Esc 取消；松手前继续移动不会重新抓起。
        send(WindowEvent::KeyPressed { text: Key::Escape.into() });
        assert_eq!(order(name), first, "{name}");
        mv(60.0);
        assert_eq!(order(name), first, "{name}");
        up(60.0);
        settle();
        assert!(motion(name).iter().all(|m| m == Default::default()));
        // 拖到最右后松手。
        press(left + 20.0);
        mv(left + 40.0);
        mv(end);
        up(end);
        settle();
        assert_eq!(*order(name).last().unwrap(), 3, "{name}");
        assert_eq!(ui.get_sort_key(), sort, "拖动不触发排序");
        let now = table_layout(&ui, name);
        let moved = now.lefts.row_data(3).unwrap();
        assert!((moved + width + 10.0 - l.page_width).abs() < 1.0, "{name} 应落在最右：{moved}");
        assert!(now.motion.iter().all(|m| m == Default::default()));
        // 首列拖不动。
        let kept = order(name);
        press(40.0);
        mv(end);
        up(end);
        assert_eq!(order(name), kept, "{name}");
        // 换位后分隔线仍然只调它左边那一列。
        let edge = moved - 2.0;
        let neighbor = kept[kept.len() - 2];
        let before = table_layout(&ui, name).widths;
        press(edge);
        mv(edge + 15.0);
        up(edge + 15.0);
        let after = table_layout(&ui, name).widths;
        for i in 0..kept.len() {
            let want = before.row_data(i).unwrap() + if i == neighbor { 15.0 } else { 0.0 };
            assert!((after.row_data(i).unwrap() - want).abs() < 0.1, "{name} 第 {i} 列");
        }
        ui.window().take_snapshot().unwrap();
    }
    ui.global::<Columns>().invoke_reset_details();
    assert!(order("process").is_sorted(), "恢复默认列同时恢复顺序");
}

/// 浮起的列完全盖住经过的列：往左、往右拖都一样，下面那列的文字怎么变，它的像素都不变。
#[test]
fn lifted_column_hides_the_columns_beneath() {
    use crate::screenshot::table_layout;
    use slint::platform::{PointerEventButton::Left, WindowEvent};
    let (ui, c, _commands) = fixture();
    ui.window().set_size(slint::LogicalSize::new(1080.0, 400.0));
    ui.global::<Columns>().invoke_toggle_detail(5);
    c.state.borrow_mut().snapshot = group().0;
    ui.invoke_sort_by(sort_index(SortKey::Pid));
    // 等侧边栏的展开动画结束，表格才停在最终位置。
    ui.window().take_snapshot().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    slint::platform::update_timers_and_animations();
    let side = ui.get_sidebar_width();
    let send = |e| ui.window().dispatch_event(e);
    let at = |x: f32| slint::LogicalPosition::new(side + x, 82.0);
    let texts = |memory: &str| {
        ui.global::<Columns>().set_total_memory(memory.into());
        for i in 0..c.rows.row_count() {
            let mut row = c.rows.row_data(i).unwrap();
            row.memory = memory.into();
            c.rows.set_row_data(i, row);
        }
    };
    // CPU（2）往右、磁盘（4）与可选列（5）往左，都停在内存列（3）上方，还没有越过中线。
    for i in [2usize, 4, 5] {
        let l = table_layout(&ui, "process");
        let (left, width) = |k: usize| -> (f32, f32) { (l.lefts.row_data(k).unwrap(), l.widths.row_data(k).unwrap()) }(3);
        let mine = l.lefts.row_data(i).unwrap();
        let target = left + if i < 3 { -0.55 } else { 0.55 } * width;
        send(WindowEvent::PointerMoved { position: at(mine + 20.0) });
        send(WindowEvent::PointerPressed { position: at(mine + 20.0), button: Left });
        send(WindowEvent::PointerMoved { position: at(mine + 30.0) });
        send(WindowEvent::PointerMoved { position: at(target + 30.0) });
        c.step_motion(1.0, true);
        let shot = |text: &str| {
            texts(text);
            let b = ui.window().take_snapshot().unwrap();
            let x0 = (side + target).ceil() as usize + 1;
            let x1 = x0 + l.widths.row_data(i).unwrap() as usize - 3;
            let w = b.width() as usize;
            (57..300).flat_map(|y| b.as_slice()[y * w + x0..y * w + x1].to_vec()).collect::<Vec<_>>()
        };
        assert!(shot("") == shot("8888888888"), "第 {i} 列下面的文字透了上来");
        send(WindowEvent::PointerMoved { position: at(mine + 30.0) });
        send(WindowEvent::PointerReleased { position: at(mine + 30.0), button: Left });
        c.step_motion(1.0, true);
        c.step_motion(1.0, true);
    }
}

#[test]
fn drag_ends_when_its_table_disappears() {
    use crate::ProcessDetailsWindow;
    let (ui, c, _commands) = fixture();
    let w = ProcessDetailsWindow::new().unwrap();
    c.bind_tables(&w.global::<crate::Tables>());
    *c.details.window.borrow_mut() = Some(w);
    c.details.open_for_test();
    let window = || c.details.window.borrow();
    let dragging = || window().as_ref().unwrap().global::<crate::Tables>().get_dragging();
    let order = || c.tables.borrow().get("modules").unwrap().order.clone();
    let first = order();
    {
        let w = window();
        let tables = w.as_ref().unwrap().global::<crate::Tables>();
        let layout = tables.invoke_layout("modules".into(), 900.0, -1, 0);
        let lefts = |i| layout.lefts.row_data(i).unwrap();
        tables.invoke_drag(layout.clone(), 2, lefts(2) + 10.0);
        tables.invoke_drag(layout.clone(), 2, lefts(1) + 10.0);
    }
    assert_ne!(order(), first);
    c.step_motion(0.008, true);
    assert_eq!(dragging(), "modules", "表格还在时拖动保持");
    // 目标进程退出：详情窗口改为显示错误，表格被移除。
    window().as_ref().unwrap().set_error("进程已退出".into());
    c.step_motion(0.008, true);
    assert_eq!(dragging(), "");
    assert_eq!(order(), first);
    assert_eq!(ui.global::<crate::Tables>().get_dragging(), "");
}

/// 换列动画的逐帧图，供目视检查：`TML_FRAMES=<目录> cargo test -p tml-app column_drag_frames -- --ignored`。
/// 每帧推进 16 毫秒：抓起内存列左拖换位、松手，落定途中抓起磁盘列右拖，再按 Esc 滑回。
#[test]
#[ignore = "输出逐帧图，单独运行"]
fn column_drag_frames() {
    use crate::screenshot::{table_layout, write_bmp};
    use slint::platform::{Key, PointerEventButton::Left, WindowEvent};
    let Some(dir) = std::env::var_os("TML_FRAMES").map(std::path::PathBuf::from) else { return };
    let (ui, c, _commands) = fixture();
    for dark in [false, true] {
        ui.invoke_set_dark(dark);
        ui.window().set_size(slint::LogicalSize::new(900.0, 360.0));
        let cols = ui.global::<Columns>();
        cols.set_total_cpu("12%".into());
        cols.set_total_memory("48%".into());
        c.state.borrow_mut().snapshot = group().0;
        ui.invoke_sort_by(sort_index(SortKey::Pid));
        ui.invoke_select(1);
        let send = |e| ui.window().dispatch_event(e);
        let at = |x: f32| slint::LogicalPosition::new(ui.get_sidebar_width() + x, 82.0);
        let n = Cell::new(0);
        let shot = || {
            n.set(n.get() + 1);
            write_bmp(&dir.join(format!("{}-{:02}.bmp", if dark { "dark" } else { "light" }, n.get())), &ui.window().take_snapshot().unwrap()).unwrap();
            c.step_motion(0.016, true);
        };
        let l = table_layout(&ui, "process");
        let left = |i| l.lefts.row_data(i).unwrap() + 40.0;
        send(WindowEvent::PointerMoved { position: at(left(3)) });
        send(WindowEvent::PointerPressed { position: at(left(3)), button: Left });
        for k in 1..=10 {
            send(WindowEvent::PointerMoved { position: at(left(3) - 11.0 * k as f32) });
            shot();
        }
        send(WindowEvent::PointerReleased { position: at(left(3) - 110.0), button: Left });
        (0..4).for_each(|_| shot());
        send(WindowEvent::PointerMoved { position: at(left(4)) });
        send(WindowEvent::PointerPressed { position: at(left(4)), button: Left });
        for k in 1..=6 {
            send(WindowEvent::PointerMoved { position: at(left(4) - 25.0 * k as f32) });
            shot();
        }
        send(WindowEvent::KeyPressed { text: Key::Escape.into() });
        (0..16).for_each(|_| shot());
        send(WindowEvent::PointerReleased { position: at(0.0), button: Left });
        cols.invoke_reset_details();
    }
}

/// `退出前提示 confirm_kind=7` 这类钩子输出按声明顺序取编号，scripts/ 依赖它。
#[test]
fn confirm_kind_numbers_stay_stable() {
    assert_eq!(ConfirmKind::None as i32, 0);
    assert_eq!(ConfirmKind::ExitSuspended as i32, 7);
    assert_eq!(ConfirmKind::DumpDone as i32, 9);
}
