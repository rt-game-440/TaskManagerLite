use super::*;
use crate::GpuMemoryData;
use crate::screenshot::{click, press, write_bmp};
use slint::platform::{Key, WindowEvent, update_timers_and_animations};
use tml_core::{Gpu, GpuMemoryEntry, GpuMemoryRequest, GpuMemorySample};

fn frame(request: Option<GpuMemoryRequest>, n: u32) -> Sample {
    let mut processes = Vec::new();
    let mut entries = Vec::new();
    for i in 0..n {
        let name = match i {
            0 => "VeryLongGraphicsApplicationForTestingTheMemoryDetailsPopup.exe".into(),
            1 => "Blender.exe".into(),
            2 => "Desktop.exe".into(),
            3 => "AudioPlayer.exe".into(),
            _ => format!("Renderer-{i}.exe"),
        };
        let process = p(201 - i, 0, &name);
        let (dedicated, shared) = match i {
            0 => (Some(13000), Some(120)),
            1 => (Some(3072), Some(340)),
            2 => (Some(0), Some(640)),
            3 => (None, Some(300)),
            _ => (Some(256 / i), Some(8)),
        };
        entries.push(GpuMemoryEntry {
            key: process.key,
            dedicated: dedicated.map(|v| u64::from(v) << 20),
            shared: shared.map(|v| (v as u64) << 20),
        });
        processes.push(process);
    }
    let mut s = sample(0.0, Some(processes));
    for id in ["gpu:a:0", "gpu:b:0"] {
        s.gpus.push(Gpu {
            id: id.into(), name: "NVIDIA GeForce RTX 5070 Ti".into(),
            dedicated: Some(4096.0 * 1048576.0), dedicated_total: 16 << 30,
            shared: Some(1536.0 * 1048576.0), shared_total: 32 << 30,
            usage: Some(5.0), ..Default::default()
        });
        s.readings.push((id.into(), Some(5.0)));
    }
    s.gpu_memory = request.map(|request| GpuMemorySample { request, entries, error: None });
    s
}

fn prepare(ui: &AppWindow, c: &Controller) {
    ui.set_page(settings::PERFORMANCE_PAGE);
    ui.window().set_size(slint::LogicalSize::new(1080.0, 700.0));
    c.on_sample(frame(None, 4));
    assert!(c.select_resource("gpu:b:0"));
    ui.window().take_snapshot().unwrap();
}

// 离屏平台没有原生事件循环，手动投递与图标线程相同的结果，覆盖行已显示后才到达的图标。
fn deliver_icons(c: &Controller, entries: &[GpuMemoryEntry], live: bool) {
    let paths: Vec<_> = entries.iter().map(|e| {
        let path = if live { tml_core::image_path_of(e.key) } else { None };
        (e.key, path)
    }).collect();
    let mut icons_to_load: HashSet<_> = paths.iter().map(|(_, p)| p.clone()).collect();
    icons_to_load.insert(None);
    c.on_icon_event(icons::Event::Paths(paths));
    for path in icons_to_load {
        c.on_icon_event(icons::extract_icon(path, c.icon_px.get()));
    }
}

#[test]
fn sorts_live_rows_and_rejects_stale_samples() {
    let (ui, c, commands) = fixture();
    prepare(&ui, &c);
    let data = ui.global::<GpuMemoryData>();
    data.invoke_show();
    assert!(data.get_open() && data.get_loading());
    let Ok(Command::GpuMemory(Some(request))) = commands.try_recv() else { panic!("未开启显存明细") };
    assert_eq!(request.id, "gpu:b:0");
    c.on_sample(frame(Some(request.clone()), 4));
    assert!(data.get_title().starts_with("GPU 1"));
    assert_eq!(data.get_dedicated_ratio(), 0.25);
    let rows = data.get_rows();
    let order = || rows.iter().map(|e| e.pid.parse::<u32>().unwrap()).collect::<Vec<_>>();
    assert_eq!(order(), [201, 200, 199, 198]);
    assert!(rows.row_data(0).unwrap().dedicated_high);
    assert_eq!(rows.row_data(3).unwrap().total, "—");
    assert_eq!(rows.row_data(2).unwrap().dedicated, "0.0 MB");
    data.invoke_sort(4);
    assert_eq!(order(), [199, 200, 201, 198]);
    data.invoke_sort(0);
    assert_eq!(order(), [198, 200, 199, 201]);
    data.invoke_sort(1);
    assert_eq!(order(), [198, 199, 200, 201]);
    data.invoke_sort(2);
    assert_eq!(order(), [201, 200, 199, 198]);
    data.invoke_sort(3);
    assert_eq!(order(), [199, 200, 198, 201]);
    let mut next = frame(Some(request.clone()), 2);
    next.snapshot.processes[0].key.create_time += 1;
    next.snapshot.processes[0].name = "Reused.exe".into();
    c.on_sample(next);
    assert_eq!(order(), [200], "旧进程明细不能交给同 PID 的新进程");
    assert_eq!(data.get_sort_key(), 3);
    c.on_sample(frame(Some(request.clone()), 0));
    assert!(!data.get_loading() && !data.get_unavailable() && rows.row_count() == 0);
    let mut missing = frame(Some(request.clone()), 0);
    missing.gpu_memory.as_mut().unwrap().error = Some(tml_core::GpuMemoryError::Query(5));
    c.on_sample(missing);
    assert!(data.get_unavailable());
    ui.invoke_close_gpu_memory();
    assert!(matches!(commands.try_recv(), Ok(Command::GpuMemory(None))));
    data.invoke_show();
    c.on_sample(frame(Some(request), 3));
    assert!(data.get_loading() && rows.row_count() == 0);
    c.on_sample(sample(0.0, Some(vec![])));
    assert!(!data.get_open());
    assert!(matches!(commands.try_recv(), Ok(Command::GpuMemory(Some(_)))));
    assert!(matches!(commands.try_recv(), Ok(Command::GpuMemory(None))));
}

#[test]
fn switch_cards_and_enter_mini_releases_details() {
    let (ui, c, commands) = fixture();
    prepare(&ui, &c);
    let data = ui.global::<GpuMemoryData>();
    data.invoke_show();
    let Ok(Command::GpuMemory(Some(first))) = commands.try_recv() else { panic!("未请求第二张显卡") };
    ui.invoke_close_gpu_memory();
    assert!(matches!(commands.try_recv(), Ok(Command::GpuMemory(None))));
    assert!(c.select_resource("gpu:a:0"));
    data.invoke_show();
    let Ok(Command::GpuMemory(Some(second))) = commands.try_recv() else { panic!("未请求第一张显卡") };
    assert_eq!(second.id, "gpu:a:0");
    assert!(data.get_title().starts_with("GPU 0"));
    c.on_sample(frame(Some(first), 4));
    assert!(data.get_loading() && data.get_rows().row_count() == 0);
    c.on_sample(frame(Some(second), 2));
    assert_eq!(data.get_rows().row_count(), 2);
    c.enter_mini();
    assert!(c.is_mini() && !data.get_open());
    assert!(matches!(commands.try_recv(), Ok(Command::GpuMemory(None))));
    assert!(matches!(commands.try_recv(), Ok(Command::Mini(true))));
}

#[test]
fn pause_freezes_in_flight_samples_until_f5() {
    let (ui, c, commands) = fixture();
    prepare(&ui, &c);
    let data = ui.global::<GpuMemoryData>();
    data.invoke_show();
    let Ok(Command::GpuMemory(Some(first))) = commands.try_recv() else { panic!("未开启显存明细") };
    c.on_sample(frame(Some(first.clone()), 4));
    ui.window().take_snapshot().unwrap();
    click(&ui, 850.0, 84.0);
    assert!(matches!(commands.try_recv(), Ok(Command::Interval(None))));
    let Ok(Command::GpuMemory(Some(paused))) = commands.try_recv() else { panic!("未切换为暂停请求") };
    let mut delayed = frame(Some(first), 1);
    delayed.gpus[1].dedicated = Some(0.0);
    c.on_sample(delayed);
    assert_eq!(data.get_rows().row_count(), 4);
    assert_eq!(data.get_dedicated_ratio(), 0.25);
    press(&ui, Key::F5);
    assert!(matches!(commands.try_recv(), Ok(Command::Wake)));
    c.on_sample(frame(Some(paused), 2));
    assert_eq!(data.get_rows().row_count(), 2);
    assert_eq!(ui.get_interval_index(), 3);
    assert!(commands.try_recv().is_err());
}

#[test]
fn pause_refresh_and_close() {
    let (ui, c, commands) = fixture();
    prepare(&ui, &c);
    let data = ui.global::<GpuMemoryData>();
    ui.set_interval_index(3);
    ui.invoke_interval_changed(3);
    assert!(matches!(commands.try_recv(), Ok(Command::Interval(None))));
    data.invoke_show();
    assert!(matches!(commands.try_recv(), Ok(Command::GpuMemory(Some(_)))));
    assert!(commands.try_recv().is_err());
    press(&ui, Key::F5);
    assert!(matches!(commands.try_recv(), Ok(Command::Wake)));
    assert_eq!(ui.get_interval_index(), 3);
    press(&ui, Key::Escape);
    assert!(!data.get_open());
    assert!(matches!(commands.try_recv(), Ok(Command::GpuMemory(None))));
    data.invoke_show();
    ui.window().take_snapshot().unwrap();
    click(&ui, 22.0, 120.0);
    assert!(!data.get_open());
    assert_eq!(ui.get_page(), settings::PERFORMANCE_PAGE);
    data.invoke_show();
    ui.set_page(0);
    update_timers_and_animations();
    assert!(!data.get_open());
}

#[test]
#[ignore = "需要真实 Windows GPU 计数器，单独运行"]
fn live_gpu_memory() {
    let ui = crate::toolbar_fit::headless_window();
    let mut settings = Settings::default();
    settings.page = settings::PERFORMANCE_PAGE;
    settings.interval_index = 0;
    settings.details.clear();
    let (tx, rx) = std::sync::mpsc::channel();
    let sampler = crate::sampling::spawn(&settings, false, move |s| { let _ = tx.send(s); });
    let c = Controller::new(&ui, sampler, Log::default(), settings, None);
    // 界面操作前可能已有一帧在途，按目标请求等待，不依赖机器的 PDH 初始化速度。
    let next = |accept: &dyn Fn(&Sample) -> bool| {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            let s = rx.recv_timeout(until.saturating_duration_since(Instant::now())).expect("未收到采样");
            if accept(&s) { break s; }
            c.on_sample(s);
        }
    };
    ui.invoke_set_dark(true);
    let window = ui.window();
    window.set_size(slint::LogicalSize::new(1080.0, 700.0));
    let first = next(&|s| !s.gpus.is_empty());
    assert!(first.gpu_memory.is_none());
    c.on_sample(first);
    let ids: Vec<_> = c.state.borrow().gpus.iter().map(|g| g.id.clone()).collect();
    for (index, id) in ids.iter().enumerate() {
        assert!(c.select_resource(id));
        window.take_snapshot().unwrap();
        click(&ui, 1000.0, 103.0);
        let data = ui.global::<GpuMemoryData>();
        let selected = |s: &Sample| s.gpu_memory.as_ref().is_some_and(|m| &m.request.id == id);
        let mut generation = 0;
        for _ in 0..2 {
            let s = next(&selected);
            let details = s.gpu_memory.as_ref().unwrap();
            generation = details.request.generation;
            let expected = details.entries.len();
            let unavailable = details.error.is_some();
            c.on_sample(s);
            assert!(data.get_open() && !data.get_loading());
            assert_eq!(data.get_unavailable(), unavailable);
            assert_eq!(data.get_rows().row_count(), expected);
            window.take_snapshot().unwrap();
        }
        let rows = data.get_rows();
        println!("GPU {index} 明细行={} 不可用={}", rows.row_count(), data.get_unavailable());
        click(&ui, 770.0, 201.0);
        assert_eq!(data.get_sort_key(), 3);
        click(&ui, 850.0, 84.0);
        assert_eq!(ui.get_interval_index(), 3);
        press(&ui, Key::F5);
        let refreshed = next(&|s| selected(s) && s.gpu_memory.as_ref().unwrap().request.generation != generation);
        let entries = refreshed.gpu_memory.as_ref().unwrap().entries.clone();
        c.on_sample(refreshed);
        deliver_icons(&c, &entries, true);
        assert!(rows.iter().all(|row| row.icon != c.blank_icon));
        assert_eq!(ui.get_interval_index(), 3);
        assert!(matches!(rx.recv_timeout(Duration::from_millis(700)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
            "暂停期间 F5 只能补采一次");
        if let Some(dir) = std::env::var_os("TML_GPU_MEMORY_LIVE_SHOTS") {
            let path = std::path::PathBuf::from(dir).join(format!("gpu-{index}.bmp"));
            write_bmp(&path, &window.take_snapshot().unwrap()).unwrap();
        }
        click(&ui, 850.0, 84.0);
        assert_eq!(ui.get_interval_index(), 0);
        c.on_sample(next(&selected));
        assert_eq!(data.get_sort_key(), 3);
        press(&ui, Key::Escape);
        assert!(!data.get_open());
        c.on_sample(next(&|s| s.processes_fresh && s.gpu_memory.is_none()));
        assert_eq!(rows.row_count(), 0);
    }
}

#[test]
fn dialog_layout() {
    let Some((ui, c, shots)) = screenshot_fixture("gpu_memory::dialog_layout", "TML_GPU_MEMORY_SHOTS") else { return };
    prepare(&ui, &c);
    let window = ui.window();
    let data = ui.global::<GpuMemoryData>();
    let save = |name: &str| {
        update_timers_and_animations();
        let frame = window.take_snapshot().unwrap();
        if let Some(dir) = &shots { write_bmp(&dir.join(format!("{name}.bmp")), &frame).unwrap(); }
    };
    save("page");
    click(&ui, 1000.0, 103.0);
    assert!(data.get_open(), "点击显存明细按钮");
    save("loading");
    let request = GpuMemoryRequest { id: "gpu:b:0".into(), generation: 1 };
    let initial = frame(Some(request.clone()), 30);
    let entries = initial.gpu_memory.as_ref().unwrap().entries.clone();
    c.on_sample(initial);
    deliver_icons(&c, &entries, false);
    assert!(data.get_rows().iter().all(|row| row.icon != c.blank_icon));
    save("dialog");
    window.set_size(slint::LogicalSize::new(760.0, 480.0));
    save("small");
    let before = window.take_snapshot().unwrap();
    window.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(94.0, 205.0) });
    update_timers_and_animations();
    std::thread::sleep(Duration::from_millis(650));
    save("name");
    let changed = |a: &slint::SharedPixelBuffer<slint::Rgba8Pixel>, b: &slint::SharedPixelBuffer<slint::Rgba8Pixel>| {
        a.as_bytes().iter().zip(b.as_bytes()).filter(|(a, b)| a != b).count()
    };
    assert!(changed(&before, &window.take_snapshot().unwrap()) > 1000, "悬停显示完整名称");
    window.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(405.0, 205.0) });
    update_timers_and_animations();
    std::thread::sleep(Duration::from_millis(650));
    save("warning");
    assert!(changed(&before, &window.take_snapshot().unwrap()) > 1000, "悬停显示异常说明");
    click(&ui, 560.0, 174.0);
    assert_eq!(data.get_sort_key(), 3, "点击共享显存表头");
    // 弹层的列宽与其他列表同一套规则：把“专用显存”列往左拖过头，停在下限；双击进程名列恢复铺满。
    let layout = || ui.global::<crate::Tables>().invoke_layout("gpu_memory".into(), 712.0, -1, 0);
    let grip = |i: usize| slint::LogicalPosition::new(22.0 + layout().widths.iter().take(i + 1).sum::<f32>(), 174.0);
    let button = slint::platform::PointerEventButton::Left;
    let (from, to) = (grip(2), slint::LogicalPosition::new(30.0, 174.0));
    window.dispatch_event(WindowEvent::PointerMoved { position: from });
    window.dispatch_event(WindowEvent::PointerPressed { position: from, button });
    window.dispatch_event(WindowEvent::PointerMoved { position: to });
    window.dispatch_event(WindowEvent::PointerReleased { position: to, button });
    assert_eq!(layout().widths.row_data(2), Some(c.column_mins("gpu_memory")[2]));
    assert_eq!(data.get_sort_key(), 3, "拖动不触发排序");
    save("narrow");
    let name = grip(0);
    window.dispatch_event(WindowEvent::PointerMoved { position: name });
    for _ in 0..2 {
        window.dispatch_event(WindowEvent::PointerPressed { position: name, button });
        window.dispatch_event(WindowEvent::PointerReleased { position: name, button });
    }
    assert!((layout().row_width - 712.0).abs() < 0.01);
    assert!(layout().widths.row_data(2).unwrap() > 116.0, "双击恢复自动铺满");
    let position = slint::LogicalPosition::new(125.0, 310.0);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    let first = window.take_snapshot().unwrap();
    window.dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -180.0 });
    update_timers_and_animations();
    let scrolled = window.take_snapshot().unwrap();
    assert!(changed(&first, &scrolled) > 1000, "列表可滚动");
    // 在末尾追加一行，避免并列时新 PID 插到当前视口之前造成内容正常下移。
    let mut more = frame(Some(request.clone()), 31);
    more.gpu_memory.as_mut().unwrap().entries.last_mut().unwrap().shared = Some(1);
    c.on_sample(more);
    let refreshed = window.take_snapshot().unwrap();
    let region = |frame: &slint::SharedPixelBuffer<slint::Rgba8Pixel>| {
        frame.as_bytes().chunks_exact(760 * 4).skip(200).take(200)
            .flat_map(|line| line[48 * 4..260 * 4].to_vec()).collect::<Vec<_>>()
    };
    assert!(region(&scrolled) == region(&refreshed), "刷新增加一行后，进程名列保持滚动位置");
    assert_eq!(data.get_sort_key(), 3);
    window.dispatch_event(WindowEvent::PointerExited);
    c.on_sample(frame(Some(request.clone()), 0));
    save("empty");
    let mut failed = frame(Some(request), 0);
    failed.gpu_memory.as_mut().unwrap().error = Some(tml_core::GpuMemoryError::NoReadings);
    c.on_sample(failed);
    save("unavailable");
    click(&ui, 680.0, 55.0);
    assert!(!data.get_open());
    save("small-page");
    ui.set_interval_index(3);
    ui.invoke_interval_changed(3);
    data.invoke_show();
    save("paused");
    assert!(data.get_loading() && data.get_rows().row_count() == 0);
}
