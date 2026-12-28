//! 设置页的“更新”分组：检查更新（#99，ADR 0008），下载、校验并换成新版本（#100，ADR 0011）。
//!
//! 阶段依次为 空闲 → 检查 → 有新版本 → 下载 → 可安装 → 替换程序；失败或取消时退回上一个可操作的阶段。
//! 联网、写盘和等待授权都在后台线程，结果回到界面线程。

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::ComponentHandle;
use tml_core::update::{
    DownloadError, InstallError, InstallScope, LATEST_RELEASE_API, Package, RELEASES_PAGE, Release,
    UpdateError, UpdateStatus, apply, check_for_update, clean_leftovers, download, install_scope, update_url,
    updates_enabled,
};

use super::background::spawn_then;
use super::{ConfirmKind, Controller, Page};
use crate::texts::{UpdateFallback, UpdateNote};
use crate::{SettingsData, UpdatePhase};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
pub(super) struct UpdateState {
    phase: Cell<UpdatePhase>,
    note: RefCell<UpdateNote>,
    /// “发布页面”要打开的地址：发现新版本时为该版本发布页。
    page: RefCell<Option<String>>,
    /// 可以在应用内安装的新版本，以及本程序的安装范围。
    target: RefCell<Option<(Release, InstallScope)>>,
    cancel: RefCell<Arc<AtomicBool>>,
    package: RefCell<Option<Package>>,
    /// 退出前提示（#67）是为安装弹出的：选“仍然退出”后继续安装。
    install_after_prompt: Cell<bool>,
    #[cfg(feature = "update-test")]
    test: Cell<Option<test_hook::Mode>>,
}

impl Controller {
    pub(super) fn bind_update(self: &Rc<Self>, data: &SettingsData<'_>) {
        data.set_app_version(VERSION.into());
        let c = Rc::downgrade(self);
        data.on_check_update(move || {
            if let Some(c) = c.upgrade() {
                c.check_update(false);
            }
        });
        let c = Rc::downgrade(self);
        data.on_open_releases(move || {
            if let Some(c) = c.upgrade() {
                c.open_releases();
            }
        });
        let c = Rc::downgrade(self);
        data.on_download_update(move || {
            if let Some(c) = c.upgrade() {
                c.download_update();
            }
        });
        let c = Rc::downgrade(self);
        data.on_cancel_update(move || {
            if let Some(c) = c.upgrade() {
                c.cancel_download();
            }
        });
        let c = Rc::downgrade(self);
        data.on_install_update(move || {
            if let Some(c) = c.upgrade() {
                c.ask_install();
            }
        });
    }

    /// 切换阶段并显示说明；`error` 时说明为红色。
    fn set_update(&self, phase: UpdatePhase, note: UpdateNote, error: bool) {
        self.update.phase.set(phase);
        self.update.note.replace(note);
        self.refresh_update_note();
        self.settings_data(|d| {
            d.set_update_phase(phase);
            d.set_update_error(error);
        });
        #[cfg(feature = "update-test")]
        self.update_test_step(phase, error);
    }

    pub(super) fn refresh_update_note(&self) {
        self.settings_data(|d| d.set_update_note(self.update.note.borrow().render().into()));
    }

    /// 检查更新。`exit_after` 供 `--check-update` 钩子用。
    pub fn check_update(&self, exit_after: bool) {
        if self.update.phase.get() != UpdatePhase::Idle {
            return;
        }
        self.set_update(UpdatePhase::Checking, UpdateNote::Checking, false);
        let url = update_url();
        let custom = url != LATEST_RELEASE_API;
        self.log.borrow_mut().line(format!("检查更新 开始 自定义地址={custom}"));
        let started = std::time::Instant::now();
        let spawned = spawn_then(
            "check-update",
            move || {
                let result = check_for_update(VERSION, &url);
                let scope = if matches!(result, Ok(UpdateStatus::Available(_))) { install_scope() } else { Ok(None) };
                (result, scope, started.elapsed())
            },
            move |c, (result, scope, elapsed)| c.finish_check_update(result, scope, elapsed, exit_after),
        );
        if let Err(e) = spawned {
            self.finish_check_update(Err(UpdateError::Network(e.into())), Ok(None), started.elapsed(), exit_after);
        }
    }

    fn finish_check_update(&self, result: Result<UpdateStatus, UpdateError>, scope: Result<Option<InstallScope>, tml_core::SystemError>, elapsed: Duration, exit_after: bool) {
        self.log.borrow_mut().update(&result, elapsed);
        *self.update.page.borrow_mut() = match &result {
            Ok(UpdateStatus::Available(r)) => Some(r.url.clone()),
            _ => None,
        };
        match result {
            Ok(status @ UpdateStatus::Available(_)) => self.offer_update(status, scope),
            Ok(status) => self.set_update(UpdatePhase::Idle, UpdateNote::Checked(status, None), false),
            Err(e) => self.set_update(UpdatePhase::Idle, UpdateNote::CheckFailed(e), true),
        }
        if exit_after {
            let _ = slint::quit_event_loop();
        }
    }

    /// 发现新版本：能在应用内安装就提供下载，否则说明原因，只留发布页面。
    fn offer_update(&self, status: UpdateStatus, scope: Result<Option<InstallScope>, tml_core::SystemError>) {
        let UpdateStatus::Available(release) = &status else { return };
        let fallback = match scope {
            Ok(Some(scope)) if updates_enabled() => {
                *self.update.target.borrow_mut() = Some((release.clone(), scope));
                self.set_update(UpdatePhase::Available, UpdateNote::Checked(status, None), false);
                return;
            }
            Ok(None) => UpdateFallback::Portable,
            Ok(Some(_)) => UpdateFallback::NoKeys,
            Err(e) => {
                self.log.borrow_mut().line(format!("更新 安装方式识别失败 错误码={}", e.code()));
                UpdateFallback::ScopeError(e)
            }
        };
        self.update.target.take();
        let error = matches!(fallback, UpdateFallback::ScopeError(_));
        self.set_update(UpdatePhase::Idle, UpdateNote::Checked(status, Some(fallback)), error);
    }

    fn download_update(&self) {
        if self.update.phase.get() != UpdatePhase::Available {
            return;
        }
        let Some((release, _)) = self.update.target.borrow().clone() else { return };
        self.set_update(UpdatePhase::Downloading, UpdateNote::Preparing, false);
        self.settings_data(|d| d.set_update_progress(0.0));
        self.log.borrow_mut().line(format!("更新 下载开始 版本={}", release.version));
        let cancel = Arc::new(AtomicBool::new(false));
        *self.update.cancel.borrow_mut() = cancel.clone();
        let work = move || {
            let mut shown = None;
            download(&release, VERSION, &cancel, |received, total| {
                // 每 1% 刷新一次界面。
                let percent = received * 100 / total.max(1);
                if shown.replace(percent) != Some(percent) {
                    let _ = slint::invoke_from_event_loop(move || {
                        let controller = crate::CONTROLLER.with(|c| c.borrow().clone());
                        if let Some(c) = controller {
                            c.show_download_progress(received, total);
                        }
                    });
                }
            })
        };
        if let Err(e) = spawn_then("download-update", work, |c, result| c.finish_download(result)) {
            self.finish_download(Err(DownloadError::Disk(e.into())));
        }
    }

    fn show_download_progress(&self, received: u64, total: u64) {
        // 取消后仍可能收到已排队的进度。
        if self.update.phase.get() != UpdatePhase::Downloading || self.update.cancel.borrow().load(Ordering::Relaxed) {
            return;
        }
        self.settings_data(|d| d.set_update_progress(received as f32 / total.max(1) as f32));
        self.set_update(UpdatePhase::Downloading, UpdateNote::Progress(received, total), false);
    }

    fn cancel_download(&self) {
        if self.update.phase.get() == UpdatePhase::Downloading && !self.update.cancel.borrow().swap(true, Ordering::Relaxed) {
            self.update.note.replace(UpdateNote::Cancelling);
            self.refresh_update_note();
        }
    }

    fn finish_download(&self, result: Result<Package, DownloadError>) {
        // 后台完成到界面处理结果之间仍能点击取消。丢弃已排队的安装包，释放时清理文件。
        let result = if self.update.cancel.borrow().load(Ordering::Relaxed) {
            Err(DownloadError::Cancelled)
        } else {
            result
        };
        let summary = match &result {
            Ok(_) => "成功".to_owned(), // i18n: 忽略
            Err(e) => crate::logging::download_failure(e),
        };
        self.log.borrow_mut().line(format!("更新 下载结果={summary}"));
        match result {
            Ok(package) => {
                let note = UpdateNote::Ready(package.version().clone());
                *self.update.package.borrow_mut() = Some(package);
                self.set_update(UpdatePhase::Ready, note, false);
                self.ask_install_if_watching();
            }
            Err(DownloadError::Unavailable) => {
                self.update.target.take();
                self.set_update(UpdatePhase::Idle, UpdateNote::DownloadFailed(DownloadError::Unavailable), true);
            }
            Err(e) => {
                let error = e != DownloadError::Cancelled;
                self.set_update(UpdatePhase::Available, UpdateNote::DownloadFailed(e), error);
            }
        }
    }

    /// 下载完成时用户仍停在设置页、没有别的对话框，才直接弹出安装确认；否则等用户自己点。
    fn ask_install_if_watching(&self) {
        let watching = self.ui.upgrade().is_some_and(|ui| {
            ui.get_page() == Page::Settings && ui.get_confirm_kind() == ConfirmKind::None && ui.window().is_visible()
        });
        #[cfg(feature = "update-test")]
        let watching = watching && self.update.test.get().is_none();
        if watching {
            self.ask_install();
        }
    }

    fn ask_install(&self) {
        if self.update.phase.get() != UpdatePhase::Ready {
            return;
        }
        let Some((release, scope)) = self.update.target.borrow().clone() else { return };
        let needs_admin = scope == InstallScope::Machine && !tml_core::is_elevated();
        self.ask(ConfirmKind::InstallUpdate, Vec::new(), release.version.to_string(), i32::from(needs_admin), false);
    }

    /// 确认框点“退出并安装”：先走退出前提示（#67），需要时等用户在那里确认。
    pub(super) fn confirm_install(&self) {
        if self.update.phase.get() != UpdatePhase::Ready {
            return;
        }
        if self.try_exit() {
            self.start_install();
        } else {
            self.update.install_after_prompt.set(true);
        }
    }

    /// 普通的退出流程重新开始时清除，免得“仍然退出”变成安装。
    pub(super) fn forget_pending_install(&self) {
        self.update.install_after_prompt.set(false);
    }

    /// 退出前提示已确认：若它是为安装弹出的，开始安装并返回 `true`。
    pub(super) fn resume_pending_install(&self) -> bool {
        let pending = self.update.install_after_prompt.take();
        if pending {
            self.start_install();
        }
        pending
    }

    fn start_install(&self) {
        let Some((_, scope)) = self.update.target.borrow().clone() else { return };
        let Some(package) = self.update.package.take() else { return };
        let needs_admin = scope == InstallScope::Machine && !tml_core::is_elevated();
        self.set_update(UpdatePhase::Installing, UpdateNote::Starting { needs_admin }, false);
        self.log.borrow_mut().line("更新 开始替换");
        let spawned = spawn_then(
            "install-update",
            move || {
                let result = apply(&package, scope);
                (package, result)
            },
            |c, (package, result)| c.finish_install(package, result),
        );
        if let Err(e) = spawned {
            // 更新文件已随线程闭包释放，需要重新下载。
            let error = InstallError::Launch(e.into());
            self.log.borrow_mut().line(format!("更新 未开始安装 {}", crate::logging::install_failure(&error)));
            self.set_update(UpdatePhase::Available, UpdateNote::InstallFailed(error), true);
        }
    }

    /// 已换成新版则打开它并退出；否则继续运行，可以再次尝试。
    fn finish_install(&self, package: Package, result: Result<PathBuf, InstallError>) {
        match result {
            Ok(exe) => {
                // 删除下载的文件。
                drop(package);
                self.save_settings();
                match tml_core::relaunch(&exe) {
                    Ok(()) => {
                        self.log.borrow_mut().line("更新 已替换程序，重新打开");
                        self.quit_now();
                    }
                    Err(e) => {
                        let error = InstallError::Restart(e.into());
                        self.log.borrow_mut().line(format!("更新 重新打开失败 {}", crate::logging::install_failure(&error)));
                        self.update.target.take();
                        self.set_update(UpdatePhase::Idle, UpdateNote::InstallFailed(error), true);
                    }
                }
            }
            Err(e) => {
                self.log.borrow_mut().line(format!("更新 未开始安装 {}", crate::logging::install_failure(&e)));
                *self.update.package.borrow_mut() = Some(package);
                let error = e != InstallError::Cancelled;
                self.set_update(UpdatePhase::Ready, UpdateNote::InstallFailed(e), error);
            }
        }
    }

    /// 打开最近一次发现的新版本发布页，没有则打开 Releases 列表。
    fn open_releases(&self) {
        let page = self.update.page.borrow().clone().unwrap_or_else(|| RELEASES_PAGE.to_string());
        if let Err(e) = tml_core::open_url(&page) {
            self.log.borrow_mut().shell_error("打开发布页", &e);
            self.update.note.replace(UpdateNote::OpenFailed(e));
            self.refresh_update_note();
            self.settings_data(|d| d.set_update_error(true));
        }
    }
}

/// 启动一段时间后在后台清理上次更新留下的文件；刚更新完时旧进程可能还没退出，稍后重试。
pub fn clean_leftovers_later() {
    let _ = std::thread::Builder::new().name("clean-update".into()).stack_size(128 * 1024).spawn(|| {
        for _ in 0..6 {
            std::thread::sleep(Duration::from_secs(5));
            if clean_leftovers() == 0 {
                break;
            }
        }
    });
}

/// 端到端测试（scripts/test-update-install.ps1）用的钩子，只存在于启用 `update-test` 特性的构建。
#[cfg(feature = "update-test")]
mod test_hook {
    use super::*;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Mode {
        /// 下载并校验后退出。
        Download,
        /// 下载开始后立即取消，然后退出。
        Cancel,
        /// 下载后直接安装；未开始安装时保持运行，不再重试。
        Install,
        Done,
    }

    impl Controller {
        /// `--update-test <download|cancel|install>`：不经确认框走完对应流程，结果写日志。
        pub fn queue_update_test(&self, mode: &str) {
            let mode = match mode {
                "download" => Mode::Download,
                "cancel" => Mode::Cancel,
                "install" => Mode::Install,
                _ => return,
            };
            self.update.test.set(Some(mode));
            self.check_update(false);
        }

        pub(super) fn update_test_step(&self, phase: UpdatePhase, error: bool) {
            let Some(mode) = self.update.test.get() else { return };
            // 等当前调用结束、借用释放后再走下一步。
            slint::Timer::single_shot(Duration::ZERO, move || {
                let controller = crate::CONTROLLER.with(|c| c.borrow().clone());
                let Some(c) = controller else { return };
                let started = c.update.package.borrow().is_some();
                match (phase, mode) {
                    (_, Mode::Done) | (UpdatePhase::Checking | UpdatePhase::Installing, _) => {}
                    (UpdatePhase::Downloading, Mode::Cancel) => c.cancel_download(),
                    (UpdatePhase::Downloading, _) => {}
                    (UpdatePhase::Available, _) if !error && !c.update.cancel.borrow().load(Ordering::Relaxed) => {
                        c.download_update();
                    }
                    (UpdatePhase::Ready, Mode::Install) if started => {
                        c.update.test.set(Some(Mode::Done));
                        c.confirm_install();
                    }
                    _ => {
                        let _ = slint::quit_event_loop();
                    }
                }
            });
        }
    }
}

#[cfg(test)]
#[cfg(feature = "renderer-software")]
mod tests {
    use super::super::tests::whitebox::fixture;
    use super::*;
    use tml_core::update::Version;

    fn available() -> UpdateStatus {
        UpdateStatus::Available(Release {
            version: Version::parse("99.0.0").unwrap(),
            tag: "v99.0.0".into(),
            name: String::new(),
            notes: "notes".into(),
            url: RELEASES_PAGE.into(),
        })
    }

    #[test]
    fn 便携版只提供发布页面() {
        let (ui, c, _commands) = fixture();
        c.offer_update(available(), Ok(None));
        let d = ui.global::<SettingsData>();
        assert_eq!(d.get_update_phase(), UpdatePhase::Idle);
        assert!(d.get_update_note().contains("不是用安装包安装的"));
        assert!(!d.get_update_error());
        d.invoke_download_update();
        assert_eq!(d.get_update_phase(), UpdatePhase::Idle, "没有目标时不下载");
    }

    #[test]
    fn 下载失败与取消后可以重试() {
        let (ui, c, _commands) = fixture();
        let d = ui.global::<SettingsData>();
        for (error, red) in [(DownloadError::Cancelled, false), (DownloadError::BadSignature, true)] {
            c.set_update(UpdatePhase::Downloading, UpdateNote::Preparing, false);
            c.finish_download(Err(error));
            assert_eq!((d.get_update_phase(), d.get_update_error()), (UpdatePhase::Available, red));
        }
    }

    #[test]
    fn 缺少清单或签名时仅保留发布页和重新检查() {
        let (ui, c, _commands) = fixture();
        let UpdateStatus::Available(r) = available() else { unreachable!() };
        c.update.page.replace(Some(r.url.clone()));
        c.update.target.replace(Some((r, InstallScope::User)));
        c.finish_download(Err(DownloadError::Unavailable));
        let d = ui.global::<SettingsData>();
        assert_eq!(d.get_update_phase(), UpdatePhase::Idle);
        assert!(d.get_update_note().contains("发布页面"));
        assert!(c.update.target.borrow().is_none());
        assert_eq!(c.update.page.borrow().as_deref(), Some(RELEASES_PAGE));
        d.invoke_download_update();
        assert_eq!(d.get_update_phase(), UpdatePhase::Idle);
    }

    #[test]
    fn 登记读取失败不视作便携版() {
        let (ui, c, _commands) = fixture();
        c.offer_update(available(), Err(tml_core::SystemError::Win32(5)));
        let d = ui.global::<SettingsData>();
        assert!(d.get_update_note().contains("错误码 5"));
        assert!(d.get_update_error());
        assert_eq!(d.get_update_phase(), UpdatePhase::Idle);
    }

    #[test]
    fn 更新提示随语言切换刷新() {
        // 语言是全局状态，避免影响其他并行测试。
        if std::env::var_os("TML_UPDATE_LANGUAGE_CHILD").is_none() {
            let (_, module) = module_path!().split_once("::").unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &format!("{module}::更新提示随语言切换刷新")])
                .env("TML_UPDATE_LANGUAGE_CHILD", "1").output().unwrap();
            let log = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && log.contains("1 passed"), "{log}{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        let (ui, c, _commands) = fixture();
        let d = ui.global::<SettingsData>();
        c.finish_download(Err(DownloadError::Cancelled));
        d.invoke_language_selected(2);
        assert_eq!(d.get_update_note(), "Download cancelled.");
        d.invoke_language_selected(1);
        assert_eq!(d.get_update_note(), "已取消下载。");
        assert_eq!(d.get_update_phase(), UpdatePhase::Available);
    }

    #[test]
    fn 取消后忽略已排队的进度() {
        let (ui, c, _commands) = fixture();
        let d = ui.global::<SettingsData>();
        c.set_update(UpdatePhase::Downloading, UpdateNote::Preparing, false);
        c.show_download_progress(1 << 20, 4 << 20);
        assert_eq!(d.get_update_note(), "正在下载：1.0 / 4.0 MB");
        assert_eq!(d.get_update_progress(), 0.25);
        d.invoke_cancel_update();
        c.show_download_progress(2 << 20, 4 << 20);
        assert_eq!(d.get_update_note(), "正在取消…");
        c.finish_download(Err(DownloadError::Unavailable));
        assert_eq!(d.get_update_note(), "已取消下载。");
        assert_eq!(d.get_update_phase(), UpdatePhase::Available);
        assert_eq!(ui.get_confirm_kind(), ConfirmKind::None);
    }

    #[test]
    fn 普通退出会清除待安装标记() {
        let (_ui, c, _commands) = fixture();
        c.update.install_after_prompt.set(true);
        assert!(c.try_exit());
        assert!(!c.resume_pending_install());
    }
}
