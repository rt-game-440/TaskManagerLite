//! 工具栏在所有窗口宽度下都放得下：用最小软件窗口（不打开真实窗口）创建界面，逐个宽度检查布局。
//! 文字宽度来自系统字体，与 software 渲染的真实窗口一致。

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalSize, PlatformError};

use crate::{AppWindow, Page};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

pub(crate) fn init_headless() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window))).expect("每个测试线程只设置一次平台");
}

pub(crate) fn headless_window() -> AppWindow {
    init_headless();
    let ui = AppWindow::new().expect("创建界面");
    // 固定按中文源文案量宽度：Slint 默认可能按系统语言（如 CI 的 en-US）选内置译文，英文更长会让断言随机器而变。
    crate::i18n::apply_slint();
    ui
}

/// 六个页面、两种提权状态、两种侧边栏偏好下，从最小宽度 760 到 1600 逐像素检查：工具栏最小宽度不超过侧边栏右侧的宽度
/// （即没有控件被裁剪）。
/// 侧边栏：窗口宽度达 900 且没有折叠时展开（160），否则只有图标（48）。
#[test]
fn toolbar_fits_every_width() {
    let ui = headless_window();
    for page in [Page::Processes, Page::Performance, Page::Settings, Page::Startup, Page::Services, Page::Connections] {
        for (elevated, expanded) in [(false, true), (true, true), (false, false)] {
            ui.set_page(page);
            ui.set_elevated(elevated);
            ui.set_sidebar_expanded(expanded);
            settle(&ui);
            for w in 760..=1600u32 {
                ui.window().set_size(LogicalSize::new(w as f32, 600.0));
                settle(&ui);
                let side = ui.get_sidebar_width();
                assert_eq!(side, if expanded && w >= 900 { 160.0 } else { 48.0 }, "页面 {page:?} 宽 {w}：侧边栏宽度不对");
                let need = ui.get_toolbar_min_width();
                assert!(
                    need <= w as f32 - side + 0.01,
                    "页面 {page:?} 提权 {elevated} 展开 {expanded} 宽 {w}：工具栏最小宽度 {need} 超出侧边栏右侧的 {}",
                    w as f32 - side
                );
            }
            // 字体没加载时文字宽度为 0，上面的检查会形同虚设。只有进程页的工具栏含与文字宽度有关的搜索框。
            if page == Page::Processes {
                assert!(ui.get_toolbar_min_width() > 250.0, "文字宽度异常，字体可能没有加载");
            }
        }
    }
}

/// `if` 条件元素在渲染或处理输入时才增删实例，布局在那之前仍按旧实例计算。真实窗口每帧渲染前都会做这一步；
/// 这里不渲染，用一次无害的指针离开事件触发它。
fn settle(ui: &AppWindow) {
    ui.window().dispatch_event(WindowEvent::PointerExited);
}

#[test]
fn narrow_startup_search_accepts_ctrl_f_and_escape() {
    use slint::platform::Key;

    let ui = headless_window();
    let window = ui.window();
    window.set_size(LogicalSize::new(760.0, 480.0));
    ui.set_page(Page::Startup);
    settle(&ui);
    ui.invoke_show_selected();
    let press = |text: slint::SharedString| {
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    };
    window.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    press("f".into());
    window.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    press("a".into());
    assert_eq!(ui.global::<crate::StartupData>().get_filter(), "a");
    press(Key::Escape.into());
    assert!(ui.global::<crate::StartupData>().get_filter().is_empty());
    assert_eq!(ui.get_page(), Page::Startup);
}
