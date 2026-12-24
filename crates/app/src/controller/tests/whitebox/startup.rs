//! 启动项页：排序与选中只用缓存结果，重新扫描时列表原地更新。
use super::*;
use crate::StartupData;
use slint::platform::{PointerEventButton::Left, WindowEvent};
use tml_core::startup::{Entry, StartupSource};

/// 模拟一次扫描返回。
fn scanned(c: &Controller, names: &[&str]) {
    let entries = names
        .iter()
        .map(|&name| Entry {
            name: name.into(),
            publisher: String::new(),
            source: StartupSource::from_index(0),
            enabled: true,
            command: format!("{name}.exe"),
            target: Some(format!("{name}.exe").into()),
        })
        .collect();
    let bitmap = tml_core::IconBitmap { width: 1, height: 1, rgba: vec![255; 4] };
    c.startup_done(entries, vec![Some(bitmap); names.len()], 16, String::new());
}

#[test]
fn sort_and_selection_use_the_cached_scan_and_rows_update_in_place() {
    let (ui, c, _) = fixture();
    let data = ui.global::<StartupData>();
    let rows = data.get_rows();
    let names = || rows.iter().map(|r| r.name.to_string()).collect::<Vec<_>>();

    scanned(&c, &["b", "a", "c"]);
    assert_eq!(names(), ["a", "b", "c"], "界面持有的仍是同一个行模型");
    data.set_selected(0);
    data.invoke_sort(0);
    assert_eq!(names(), ["c", "b", "a"]);
    assert_eq!(data.get_selected(), 2);
    assert!(!data.get_busy(), "排序不重新扫描");

    let before = rows.row_data(2).unwrap();
    scanned(&c, &["b", "a", "c"]);
    assert!(rows.row_data(2).unwrap() == before, "同一图标跨扫描相等，行不算变化");

    // 外部新增与删除在下一次扫描后可见，选中项跟着同一条目。
    scanned(&c, &["a", "d"]);
    assert_eq!(names(), ["d", "a"]);
    assert_eq!(data.get_selected(), 1);
    scanned(&c, &["d"]);
    assert_eq!((names(), data.get_selected()), (vec!["d".to_string()], -1));
}

#[test]
fn clicking_a_row_selects_without_rescanning() {
    let (ui, c, _) = fixture();
    let data = ui.global::<StartupData>();
    ui.window().set_size(slint::LogicalSize::new(1080.0, 700.0));
    ui.set_page(Page::Startup);
    // 页面创建时会发起一次真实扫描（只读）；无事件循环，结果不会送回。
    ui.window().take_snapshot().unwrap();
    assert!(data.get_busy(), "进入页面即扫描");
    data.set_busy(false);
    scanned(&c, &["a", "b"]);
    ui.window().take_snapshot().unwrap();
    // 标题栏 56、表头 34，行高 30：第二行中线在 135。
    let position = slint::LogicalPosition::new(ui.get_sidebar_width() + 100.0, 135.0);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: Left });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: Left });
    assert_eq!(data.get_selected(), 1);
    assert!(!data.get_busy(), "点击行不重新扫描");
}
