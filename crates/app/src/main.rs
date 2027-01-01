#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod controller;
mod details;
mod file_dialog;
mod format;
mod header_totals;
mod heat;
mod history;
mod highlight;
mod i18n;
mod hover;
mod icons;
mod logging;
mod peak;
mod placement;
mod sampling;
mod screenshot;
mod settings;
mod column_motion;
mod tables;
mod texts;
mod tray;
#[cfg(all(test, feature = "renderer-software"))]
mod toolbar_fit;
#[cfg(all(test, feature = "renderer-software"))]
mod repaint;

use std::cell::{Cell, RefCell};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, RenderingState, Timer, TimerMode};

use controller::Controller;
use settings::{LoadOutcome, Settings, Store};

slint::include_modules!();

thread_local! {
    static CONTROLLER: RefCell<Option<Rc<Controller>>> = const { RefCell::new(None) };
}

const RENDERER: &str = if cfg!(feature = "renderer-software") { "software" } else { "femtovg" };

/// 开发用参数：测量、截图与 `--allow-multiple` 不受单实例限制，也不占用单实例锁。
const UNRESTRICTED_FLAGS: [&str; 12] = [
    "--measure-startup",
    "--screenshot",
    "--menu-shot",
    "--menu-action",
    "--service-action",
    "--connections-action",
    "--check-update",
    "--export-csv",
    "--history-prefill",
    "--hover",
    "--hover-shot",
    "--allow-multiple",
];

enum Recovery {
    Close,
    Temporary,
    Loaded(Store, Box<Settings>, LoadOutcome),
}

fn show_read_error(dialog: &SettingsRecovery, error: std::io::Error) {
    use windows::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, WIN32_ERROR};
    let code = error.raw_os_error().unwrap_or(0);
    dialog.set_error_code(code);
    dialog.set_issue(match WIN32_ERROR(code as u32) {
        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION => SettingsReadIssue::Busy,
        _ => SettingsReadIssue::Unreadable,
    });
}

// 标记查询失败时允许重新定位。已选定目录后只重试读取同一份设置。
fn load_settings(store: &mut Option<Store>) -> std::io::Result<Option<(Settings, LoadOutcome)>> {
    if store.is_none() {
        *store = Store::from_env()?;
    }
    store.as_ref().map(Store::load).transpose()
}

/// 尚未读到原设置时不启动控制器，避免退出、改偏好和保存运行历史等入口写回默认值。
fn recover_settings(mut store: Option<Store>, error: std::io::Error) -> Result<Recovery, slint::PlatformError> {
    let dialog = SettingsRecovery::new()?;
    i18n::apply_slint();
    show_read_error(&dialog, error);
    let choice = Rc::new(Cell::new(Recovery::Close));
    let temporary = choice.clone();
    let poll = Rc::new(Timer::default());
    let stop_retry = poll.clone();
    dialog.on_use_temporary(move || {
        stop_retry.stop();
        temporary.set(Recovery::Temporary);
        let _ = slint::quit_event_loop();
    });

    // 只在这个窗口存活期间重试。占用期间文件可能被移走或只写了一半，只接受完整的原设置。
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::Builder::new().name("settings-retry".into()).spawn(move || loop {
        std::thread::sleep(Duration::from_millis(500));
        let resolving = store.is_none();
        let result = load_settings(&mut store).and_then(|data| {
            let (settings, outcome) = data.ok_or(std::io::ErrorKind::NotFound)?;
            // 首次确认目录时允许正常初始化；原文件读取失败后必须等到完整内容。
            let ready = resolving || outcome == LoadOutcome::Loaded;
            Ok((settings, outcome, if ready { store.take() } else { None }))
        });
        let loaded = matches!(result, Ok((_, _, Some(_))));
        if tx.send(result).is_err() || loaded {
            break;
        }
    });
    if worker.is_ok() {
        let weak = dialog.as_weak();
        let recovered = choice.clone();
        poll.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            let Some(dialog) = weak.upgrade() else { return };
            match rx.try_recv() {
                Ok(Ok((s, outcome, Some(source)))) => {
                    recovered.set(Recovery::Loaded(source, Box::new(s), outcome));
                    let _ = slint::quit_event_loop();
                }
                Ok(Ok((_, outcome, None))) => {
                    dialog.set_error_code(0);
                    dialog.set_issue(if outcome == LoadOutcome::Corrupt {
                        SettingsReadIssue::Invalid
                    } else {
                        SettingsReadIssue::Missing
                    });
                }
                Ok(Err(e)) => show_read_error(&dialog, e),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => dialog.set_retrying(false),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        });
    } else {
        dialog.set_retrying(false);
    }
    dialog.run()?;
    Ok(choice.replace(Recovery::Close))
}

// 启动提醒只看登记值。解析其他程序的路径可能等待网络共享响应。
fn taskmgr_unregistered(value: Result<Option<tml_core::DebuggerValue>, tml_core::IfeoError>) -> bool {
    match value {
        Ok(None) => true,
        Ok(Some(tml_core::DebuggerValue::Text(text))) => text.trim().is_empty(),
        _ => false,
    }
}

#[test]
fn 启动提醒只接受明确为空的登记() {
    use tml_core::DebuggerValue::{NonString, Text};
    assert!(taskmgr_unregistered(Ok(None)));
    assert!(taskmgr_unregistered(Ok(Some(Text("  ".into())))));
    assert!(!taskmgr_unregistered(Ok(Some(Text(r"\\offline\share\other.exe".into())))));
    assert!(!taskmgr_unregistered(Ok(Some(NonString { value_type: 4 }))));
    assert!(!taskmgr_unregistered(Err(tml_core::IfeoError::AccessDenied)));
}

fn main() -> Result<ExitCode, slint::PlatformError> {
    // 应用内更新的提权子进程（#100）：核对更新文件、替换本程序后退出。
    if let Some(code) = tml_core::update::run_apply_cli(&std::env::args_os().collect::<Vec<_>>()) {
        std::process::exit(code);
    }
    if let Some(code) = tml_core::startup::run_cli(&std::env::args().collect::<Vec<_>>()) {
        std::process::exit(code);
    }
    // 服务页的提权子进程：启动、停止或重启一个服务后退出。
    if let Some(code) = tml_core::services::run_cli(&std::env::args().collect::<Vec<_>>()) {
        std::process::exit(code);
    }
    // 接管 Ctrl+Shift+Esc 的命令行开关（含提权子进程）：执行完直接退出，不创建窗口、不占单实例锁。
    if let Some(code) = tml_core::run_cli(&std::env::args().collect::<Vec<_>>()) {
        std::process::exit(code);
    }
    let lang_forced = i18n::init_from_env();
    // 函数以任何方式返回时停止本进程的 ETW 磁盘会话（崩溃与 panic 另有钩子兜底）。
    let _trace_guard = tml_core::TraceGuard;
    // 单实例：已有实例则通知它把窗口带到前台，本进程直接退出。须在打开日志等之前完成。
    let mut instance = if std::env::args().any(|a| UNRESTRICTED_FLAGS.contains(&a.as_str())) {
        None
    } else {
        match tml_core::acquire(tml_core::is_relaunch(std::env::args())) {
            tml_core::Acquired::Primary(i) => Some(i),
            tml_core::Acquired::Existing => return Ok(ExitCode::SUCCESS),
        }
    };
    // `--measure-startup`：首个带进程快照的帧渲染完成后记录耗时并退出，供测量脚本使用。
    let measure = std::env::args().any(|a| a == "--measure-startup");
    let entered = tml_core::ms_since_process_start();
    let mut log = logging::Log::open();
    log.line(format!("启动 渲染器={RENDERER} 提权={}", tml_core::is_elevated()));
    #[cfg(feature = "update-test")]
    log.line(format!("更新测试 程序版本={}", env!("CARGO_PKG_VERSION")));
    log.line(format!("进入 main {entered:.1} ms"));

    // 设置在创建窗口前读取（一个很小的文件）；开发模式不读写用户设置，保证截图与测量可复现。
    let dev_mode = measure || std::env::args().any(|a| a == "--screenshot" || a == "--menu-shot" || a == "--menu-action" || a == "--service-action" || a == "--connections-action" || a == "--check-update" || a == "--hover-shot");
    let export = std::env::args().skip_while(|a| a != "--export-csv").nth(1);
    let mut store = None;
    let initial = if dev_mode { Ok(None) } else { load_settings(&mut store) };
    let (loaded, outcome) = match initial {
        Ok(None) => (Settings::default(), None),
        Ok(Some((settings, outcome))) => (settings, Some(outcome)),
        Err(e) => {
            log.line(format!("设置读取失败 类别={:?} 错误码={:?}", e.kind(), e.raw_os_error()));
            // 无人值守的导出不能弹交互窗口，也不能拿默认列替代用户的选择。
            if export.is_some() {
                return Ok(ExitCode::FAILURE);
            }
            if !lang_forced {
                i18n::set_lang(i18n::system_lang());
            }
            match recover_settings(store.take(), e)? {
                Recovery::Loaded(source, settings, outcome) => {
                    store = Some(source);
                    log.line("设置重试读取成功");
                    (*settings, Some(outcome))
                }
                Recovery::Temporary => {
                    log.line("使用临时设置，本次不保存");
                    (Settings::default(), None)
                }
                Recovery::Close => return Ok(ExitCode::SUCCESS),
            }
        }
    };
    // 语言：命令行 / 环境变量优先；开发模式（截图、测量）不读设置，保持中文；否则按设置（默认跟随系统）。
    if !lang_forced && !dev_mode {
        i18n::set_lang(i18n::resolve(loaded.language));
    }
    log.line(format!("设置 {outcome:?} 窗口={:?}", loaded.window));
    // 被 IFEO 重定向启动时，第一个参数是 taskmgr.exe 的路径（其余页签参数同理），本程序不使用它们。
    if tml_core::launched_as_taskmgr_debugger(&std::env::args().collect::<Vec<_>>()) {
        log.line("由 IFEO 重定向启动");
    }
    // 自动启动、安装完成、重启、IFEO 重定向和工具命令都带参数。只在普通启动时询问。
    let may_prompt = std::env::args_os().len() == 1 && store.is_some()
        && !loaded.mini.active && !loaded.skip_taskmgr_prompt;
    let prompt = may_prompt && taskmgr_unregistered(tml_core::Ifeo::from_env().and_then(|ifeo| ifeo.debugger()));
    let check_registration = loaded.replace_taskmgr;

    let ui = AppWindow::new()?;
    i18n::apply_slint();
    if store.is_some() {
        placement::apply(&ui, &loaded);
    }
    log.line(format!("窗口组件创建 {:.1} ms", tml_core::ms_since_process_start()));
    let autostart = std::env::args().any(|a| a == tml_core::AUTOSTART_ARG);
    let sampler = sampling::spawn(&loaded, autostart, |sample| {
        let _ = slint::invoke_from_event_loop(move || {
            CONTROLLER.with(|c| {
                if let Some(c) = c.borrow().as_ref() {
                    c.on_sample(sample);
                }
            })
        });
    });
    let controller = Controller::new(&ui, sampler, log, loaded, store);
    CONTROLLER.with(|c| *c.borrow_mut() = Some(controller.clone()));
    let saver = controller.clone();
    ui.window().on_close_requested(move || saver.close_requested());

    // 首帧与首个快照帧的耗时（自进程创建起算，含加载器时间）。
    let first_frame_logged = Cell::new(false);
    let data_frame_logged = Cell::new(false);
    let notifier = ui.window().set_rendering_notifier(move |state, _| {
        if !matches!(state, RenderingState::AfterRendering) {
            return;
        }
        CONTROLLER.with(|c| {
            let Some(c) = c.borrow().clone() else { return };
            if !first_frame_logged.replace(true) {
                c.log.borrow_mut().line(format!("首帧 {:.1} ms", tml_core::ms_since_process_start()));
            }
            if c.has_first_data() && !data_frame_logged.replace(true) {
                c.log.borrow_mut().line(format!("首个快照帧 {:.1} ms", tml_core::ms_since_process_start()));
                if measure {
                    let _ = slint::quit_event_loop();
                }
            }
        });
    });
    let poll = Rc::new(Timer::default());
    if notifier.is_err() {
        // software 渲染器没有渲染通知：改为在事件循环空闲时打点，作为近似值。
        controller.log.borrow_mut().line("渲染器不支持渲染通知，首帧耗时为近似值");
        Timer::single_shot(Duration::ZERO, || {
            CONTROLLER.with(|c| {
                if let Some(c) = c.borrow().as_ref() {
                    c.log.borrow_mut().line(format!("首帧 {:.1} ms", tml_core::ms_since_process_start()));
                }
            })
        });
        let weak_poll = Rc::downgrade(&poll);
        poll.start(TimerMode::Repeated, Duration::from_millis(1), move || {
            CONTROLLER.with(|c| {
                if let Some(c) = c.borrow().as_ref()
                    && c.has_first_data()
                {
                    if let Some(t) = weak_poll.upgrade() {
                        t.stop();
                    }
                    c.log.borrow_mut().line(format!("首个快照帧 {:.1} ms", tml_core::ms_since_process_start()));
                    if measure {
                        let _ = slint::quit_event_loop();
                    }
                }
            })
        });
    }

    if let Some(dir) = std::env::args().skip_while(|a| a != "--screenshot").nth(1) {
        screenshot::run(&ui, dir.into(), Duration::from_secs(8));
    }

    if let Some(spec) = std::env::args().skip_while(|a| a != "--menu-shot").nth(1) {
        screenshot::run_menu(&ui, &spec, Duration::from_secs(5));
    }

    if let Some(spec) = std::env::args().skip_while(|a| a != "--menu-action").nth(1) {
        screenshot::run_menu_action(&ui, &spec, Duration::from_secs(4));
    }

    // `--service-action <start|stop|restart|goto>:<服务名>`：自动化验收服务页（不弹 UAC，结果写日志）。
    if let Some(spec) = std::env::args().skip_while(|a| a != "--service-action").nth(1) {
        controller.queue_service_action(&spec);
    }
    // `--connections-action <dump|goto:<pid>[:<本地端口>]>`：自动化验收连接页（#77，数据经 TML_CONNECTIONS_DUMP 写出，结果写日志）。
    if let Some(spec) = std::env::args().skip_while(|a| a != "--connections-action").nth(1) {
        controller.queue_connections_action(&spec);
    }
    // `--check-update`：自动化验收检查更新（#99）。查询一次，结果写日志后退出；配合 TML_UPDATE_URL 指向本地模拟服务。
    if std::env::args().any(|a| a == "--check-update") {
        controller.check_update(true);
    }

    // `--update-test <download|cancel|install>`：应用内更新的端到端测试（#100），只存在于测试构建。
    #[cfg(feature = "update-test")]
    if let Some(mode) = std::env::args().skip_while(|a| a != "--update-test").nth(1) {
        controller.queue_update_test(&mode);
    }
    if !dev_mode {
        controller::clean_leftovers_later();
    }

    // `--export-csv <process|performance>=<路径>`：自动化验收 CSV 导出（不弹对话框，写完即退出，读写设置与正常启动相同）。
    let exported = export.map(|spec| controller.queue_export(spec));

    // `--history-prefill <秒>`：测试钩子，给全部曲线灌入合成历史，用来测各窗口填满后的内存与开销（#86）。
    if let Some(secs) = std::env::args().skip_while(|a| a != "--history-prefill").nth(1).and_then(|v| v.parse().ok()) {
        controller.queue_history_prefill(secs);
    }

    // `--hover <曲线>:<比例|peak|pid=<N>>[,…][@秒]`：测试钩子，启动后若干秒（默认 12）把性能页切到该曲线、鼠标移到指定横向位置
    // （0 最左 1 最右；`peak` 为该曲线数值最高的位置），把悬停提示读到的数值 / 时间 / 进程 PID 写进日志（#81）。
    if let Some(spec) = std::env::args().skip_while(|a| a != "--hover").nth(1) {
        controller.queue_hover(&spec);
    }

    // `--hover-shot <曲线>:<比例>[:light][:<窗口键>]`：离屏截图，真实走一遍 Slint 的鼠标事件，把悬停状态下的整窗截图写到环境变量 TML_HOVER_SHOT 指定的 BMP（#81）。
    if let Some(spec) = std::env::args().skip_while(|a| a != "--hover-shot").nth(1) {
        screenshot::run_hover_shot(&ui, &spec, Duration::from_secs(8));
    }

    // 其他实例请求唤起时，在界面线程还原并前置窗口（窗口隐藏在托盘时先重新显示）。
    if let Some(i) = instance.as_mut() {
        i.listen(|| {
            let _ = slint::invoke_from_event_loop(|| {
                let controller = CONTROLLER.with(|c| c.borrow().clone());
                match controller {
                    Some(c) => c.show_window(),
                    None => tml_core::activate_own_window(),
                }
            });
        });
    }

    // 窗口最小化或隐藏时停止采样（开启“后台继续采样”则只采系统指标）。
    let visibility = Timer::default();
    let tracker = controller.clone();
    visibility.start(TimerMode::Repeated, Duration::from_millis(300), move || {
        tracker.poll_visible();
        tracker.track_window();
    });

    // 窗口隐藏到托盘后，“最后一个窗口关闭”不再结束事件循环，退出统一走 `quit_event_loop`。
    if prompt {
        ui.set_taskmgr_prompt(true);
    }
    controller.start(autostart)?;
    if check_registration {
        controller.log_taskmgr_registration();
    }
    slint::run_event_loop_until_quit()?;
    ui.hide()?;
    controller.remove_tray();
    drop(poll);
    CONTROLLER.with(|c| c.borrow_mut().take());
    Ok(if exported.is_some_and(|ok| !ok.get()) { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}
