//! 局部重绘的回归测试：software 渲染器只重画脏区域，结果必须与整窗重画逐像素一致。
//! Slint 1.18 的 `Path` 不受脏区域限制：半透明的曲线填充越叠越深，还会盖到上层弹窗。

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};

use crate::{AppWindow, GpuMemoryData, GraphHover, Page, Resource, ResourceKind};

const WIDTH: usize = 1080;
const HEIGHT: usize = 700;

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn draw(window: &MinimalSoftwareWindow, buffer: &mut [Rgb8Pixel]) {
    slint::platform::update_timers_and_animations();
    window.draw_if_needed(|renderer| {
        renderer.render(buffer, WIDTH);
    });
}

fn assert_same_as_full_redraw(window: &MinimalSoftwareWindow, partial: &[Rgb8Pixel], step: &str) {
    let mut full = vec![Rgb8Pixel::default(); WIDTH * HEIGHT];
    window.request_redraw();
    window.draw_if_needed(|renderer| {
        // NewBuffer 模式整窗重画；画完换回局部重画。
        renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
        renderer.render(&mut full, WIDTH);
        renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
    });
    let wrong = partial.iter().zip(&full).filter(|(a, b)| a != b).count();
    assert_eq!(wrong, 0, "{step}：局部重绘后有 {wrong} 个像素与整窗重画不一致");
}

fn show_curve(ui: &AppWindow, line: String, area: String) {
    let cpu = Resource {
        id: "cpu".into(),
        kind: ResourceKind::Cpu,
        title: "CPU".into(),
        line: line.into(),
        area: area.into(),
        ..Default::default()
    };
    ui.set_resources(ModelRc::new(VecModel::from(vec![cpu])));
}

#[test]
fn partial_repaint_keeps_curves_under_their_overlays() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).expect("每个测试线程只设置一次平台");
    let ui = AppWindow::new().expect("创建界面");
    ui.window().set_size(PhysicalSize::new(WIDTH as u32, HEIGHT as u32));
    ui.set_page(Page::Performance);
    ui.set_selected_resource("cpu".into());
    ui.set_resource_index(0);
    ui.show().expect("显示界面");

    let mut screen = vec![Rgb8Pixel::default(); WIDTH * HEIGHT];
    show_curve(&ui, String::new(), String::new());
    draw(&window, &mut screen);
    // 第二帧才是切到性能页后稳定下来的布局。
    draw(&window, &mut screen);
    let (w, h) = (ui.get_graph_width(), ui.get_graph_height());
    let (x, y) = (ui.get_graph_x(), ui.get_graph_y());
    let top = h * 0.4;
    show_curve(&ui, format!("M 0 {top} L {w} {top}"), format!("M 0 {h} L 0 {top} L {w} {top} L {w} {h} Z"));
    draw(&window, &mut screen);

    for step in 0..5u8 {
        let mouse = x + w * (0.2 + 0.1 * f32::from(step));
        ui.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(mouse, y + h * 0.5) });
        ui.set_graph_hover(GraphHover {
            active: true,
            guide_x: mouse - x,
            card_x: mouse - x + 10.0,
            card_y: 10.0,
            card_width: 120.0,
            card_height: 50.0,
            ..Default::default()
        });
        draw(&window, &mut screen);
    }
    assert_same_as_full_redraw(&window, &screen, "鼠标在曲线上移动"); // i18n: 忽略（测试断言）

    ui.window().dispatch_event(WindowEvent::PointerExited);
    let dialog = ui.global::<GpuMemoryData>();
    dialog.set_open(true);
    window.request_redraw();
    draw(&window, &mut screen);
    // 弹窗中央的提示文字变化：脏区域落在曲线上方。
    dialog.set_loading(true);
    draw(&window, &mut screen);
    assert_same_as_full_redraw(&window, &screen, "显存明细弹窗刷新"); // i18n: 忽略（测试断言）
}
