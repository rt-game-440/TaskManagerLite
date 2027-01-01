//! 设置页（#16）：`SettingsData` 的初始值、回调，以及开机启动与接管任务管理器的状态读取。
//!
//! 开机启动与接管任务管理器的开关状态以注册表为准，每次进入设置页时重新读取；其余开关以设置文件为准，改动后立即保存。

use crate::i18n::{tr, trf};
use std::path::Path;
use std::rc::Rc;

use slint::ComponentHandle;
use tml_core::{Autostart, AutostartError, AutostartKey, IfeoError, Registration};

use super::Controller;
use super::background::spawn_then;
use crate::sampling::Command;
use crate::texts;
use crate::{AppWindow, SettingsData};

/// 开机启动的状态说明。
fn autostart_note(status: &Result<Autostart, AutostartError>) -> String {
    match status {
        Ok(Autostart::Off | Autostart::On) => String::new(),
        Ok(Autostart::OtherPath(value)) => {
            trf("已登记的是另一个位置的程序（{0}），开启后改为当前程序", &[&value])
        }
        Ok(Autostart::DisabledBySystem) => tr("已在 Windows 设置的“启动应用”中被禁用，重新开启即可恢复").into(),
        Err(e) => trf("无法读取开机启动状态：{0}", &[&(texts::autostart_error(e))]),
    }
}

/// 便携目录可跨机器移动，不能用上次保存的意愿推断本机登记。
fn taskmgr_checked(status: &Result<Registration, IfeoError>, wanted: bool, portable: bool) -> bool {
    match status {
        Ok(r) => matches!(r, Registration::ThisExe),
        Err(_) => wanted && !portable,
    }
}

/// 接管任务管理器的状态说明与是否为错误。`wanted` 是设置里记录的意愿。
fn taskmgr_note(status: &Result<Registration, IfeoError>, wanted: bool) -> (String, bool) {
    match status {
        Ok(Registration::ThisExe) => (String::new(), false),
        Ok(Registration::NotRegistered) if wanted => (tr("登记已被移除，重新开启即可恢复").into(), false),
        Ok(Registration::NotRegistered) => (String::new(), false),
        Ok(Registration::OtherExe { debugger, exists: true }) => {
            (trf("已被其他程序接管：{0}", &[&(texts::debugger_value(debugger))]), false)
        }
        Ok(Registration::OtherExe { debugger, exists: false }) => {
            (trf("登记的程序已不存在（{0}），开启后改为本程序", &[&(texts::debugger_value(debugger))]), false)
        }
        Err(e) => (trf("无法读取登记状态：{0}", &[&(texts::ifeo_error(e))]), true),
    }
}

fn exe() -> std::io::Result<std::path::PathBuf> {
    std::env::current_exe()
}

fn taskmgr_status() -> Result<Registration, IfeoError> {
    let exe = exe().map_err(|e| IfeoError::System(e.into()))?;
    tml_core::Ifeo::from_env()?.status(&exe)
}

impl Controller {
    pub(super) fn bind_settings(self: &Rc<Self>, ui: &AppWindow) {
        let data = ui.global::<SettingsData>();
        {
            let s = self.settings.borrow();
            data.set_close_to_tray(s.close_to_tray);
            data.set_theme(s.theme);
            data.set_language(s.language);
            data.set_background_sampling(s.background_sampling);
            data.set_highlight_changes(s.highlight_changes);
            data.set_row_marks(s.row_marks);
            data.set_accurate_disk(s.accurate_disk_io);
            if !self.portable() {
                data.set_replace_taskmgr(s.replace_taskmgr);
            }
            // 0（跟随系统）是界面的默认状态，无需设置。
            if s.theme != 0 {
                ui.invoke_set_theme(s.theme);
            }
        }
        data.set_settings_path(self.store.as_ref().map(|s| s.path().display().to_string()).unwrap_or_default().into());

        let c = Rc::downgrade(self);
        data.on_refresh(move || {
            if let Some(c) = c.upgrade() {
                c.refresh_settings_page();
            }
        });
        let c = Rc::downgrade(self);
        data.on_autostart_toggled(move |on| {
            if let Some(c) = c.upgrade() {
                c.set_autostart(on);
            }
        });
        let c = Rc::downgrade(self);
        data.on_close_to_tray_toggled(move |on| {
            if let Some(c) = c.upgrade() {
                c.set_close_to_tray(on);
                c.save_settings();
            }
        });
        let c = Rc::downgrade(self);
        data.on_highlight_changes_toggled(move |on| {
            if let Some(c) = c.upgrade() {
                c.settings.borrow_mut().highlight_changes = on;
                c.refresh_rows();
                c.save_settings();
            }
        });
        let c = Rc::downgrade(self);
        data.on_row_marks_toggled(move |on| {
            if let Some(c) = c.upgrade() {
                c.settings.borrow_mut().row_marks = on;
                let services = on || c.state.borrow().details.iter().any(|d| d.column == tml_core::DetailColumn::Services);
                c.sampler.send(Command::Services(services));
                c.refresh_rows();
                c.save_settings();
            }
        });
        let c = Rc::downgrade(self);
        data.on_language_selected(move |option| {
            if let Some(c) = c.upgrade() {
                c.set_language(option);
            }
        });
        let c = Rc::downgrade(self);
        data.on_theme_selected(move |mode| {
            if let Some(c) = c.upgrade() {
                c.set_theme(mode);
            }
        });
        let c = Rc::downgrade(self);
        data.on_background_sampling_toggled(move |on| {
            if let Some(c) = c.upgrade() {
                c.set_background_sampling(on);
                c.save_settings();
            }
        });
        let c = Rc::downgrade(self);
        data.on_accurate_disk_toggled(move |on| {
            if let Some(c) = c.upgrade() {
                c.settings.borrow_mut().accurate_disk_io = on;
                c.sampler.send(Command::AccurateDisk(on));
                c.log.borrow_mut().line(format!("精确磁盘统计 意愿={on}"));
                c.save_settings();
            }
        });
        let c = Rc::downgrade(self);
        data.on_replace_taskmgr_toggled(move |on| {
            if let Some(c) = c.upgrade() {
                c.set_replace_taskmgr(on);
            }
        });
        let c = Rc::downgrade(self);
        data.on_open_settings_folder(move || {
            if let Some(c) = c.upgrade() {
                c.open_settings_folder();
            }
        });
        ui.set_taskmgr_portable(self.portable());
        let c = Rc::downgrade(self);
        ui.on_taskmgr_respond(move |accept| {
            if let Some(c) = c.upgrade() {
                c.respond_taskmgr_prompt(accept);
            }
        });
        self.bind_update(&data);
    }

    /// 进入设置页时重新读取以注册表为准的两项（用户可能在系统设置或别的工具里改过）。
    pub fn refresh_settings_page(&self) {
        self.refresh_autostart(None);
        if !self.taskmgr_busy() {
            self.refresh_taskmgr(None);
        }
    }

    pub(super) fn settings_data(&self, f: impl FnOnce(SettingsData<'_>)) {
        if let Some(ui) = self.ui.upgrade() {
            f(ui.global::<SettingsData>());
        }
    }

    /// 读取开机启动状态写回界面；`error` 是刚才修改失败的原因，优先显示。
    fn refresh_autostart(&self, error: Option<String>) {
        let status = AutostartKey::from_env().and_then(|key| key.status(&exe()?));
        let note = error.unwrap_or_else(|| autostart_note(&status));
        let on = status.as_ref().is_ok_and(Autostart::is_on);
        self.settings_data(|d| {
            d.set_autostart(on);
            d.set_autostart_note(note.into());
        });
    }

    fn set_autostart(&self, on: bool) {
        let result = AutostartKey::from_env().and_then(|key| key.set(&exe()?, on));
        self.log.borrow_mut().line(format!("开机启动 设为={on} 结果={result:?}"));
        self.refresh_autostart(result.err().map(|e| trf("无法修改开机启动：{0}", &[&(texts::autostart_error(&e))])));
    }

    /// 切换界面语言：Slint 文案由内置翻译立即刷新，Rust 文案（状态栏、托盘等）下一次刷新时按新语言重算。
    fn set_language(&self, option: i32) {
        let option = option.clamp(0, 2);
        self.settings.borrow_mut().language = option;
        crate::i18n::set_lang(crate::i18n::resolve(option));
        self.save_settings();
        self.refresh_after_language();
    }

    fn set_theme(&self, mode: i32) {
        let mode = mode.clamp(0, 2);
        self.settings.borrow_mut().theme = mode;
        if let Some(ui) = self.ui.upgrade() {
            ui.invoke_set_theme(mode);
        }
        if let Some(mini) = self.mini.get() {
            mini.invoke_set_theme(mode);
        }
        self.save_settings();
    }

    fn portable(&self) -> bool {
        self.store.as_ref().is_some_and(crate::settings::Store::is_portable)
    }

    fn respond_taskmgr_prompt(&self, accept: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        if !ui.get_taskmgr_prompt() || self.taskmgr_busy() {
            return;
        }
        // 确认即记住，管理员授权取消或登记失败也不再打扰。
        if accept || ui.get_taskmgr_skip() {
            self.settings.borrow_mut().skip_taskmgr_prompt = true;
            self.save_settings();
        }
        if accept {
            self.set_replace_taskmgr(true);
        } else {
            ui.set_taskmgr_prompt(false);
        }
    }

    /// 只关闭还未作答的提醒。确认后需保留授权进度或失败说明。
    pub(super) fn dismiss_taskmgr_on_close(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if ui.get_taskmgr_prompt() && !self.settings.borrow().skip_taskmgr_prompt {
            self.settings.borrow_mut().skip_taskmgr_prompt = ui.get_taskmgr_skip();
            ui.set_taskmgr_prompt(false);
        }
    }

    pub fn log_taskmgr_registration(&self) {
        let result = spawn_then(
            "taskmgr-status",
            || match taskmgr_status() {
                Ok(registration) => registration.exit_code(),
                Err(e) => e.exit_code(),
            },
            |c, code| c.log.borrow_mut().line(format!("接管任务管理器 意愿=开 登记结果码={code}")),
        );
        if result.is_err() {
            self.log.borrow_mut().line("接管任务管理器 状态查询线程创建失败");
        }
    }

    fn taskmgr_busy(&self) -> bool {
        self.ui.upgrade().is_some_and(|ui| ui.global::<SettingsData>().get_taskmgr_busy())
    }

    /// 读取 IFEO 登记状态写回界面；`error` 是刚才修改失败的原因，优先显示。
    fn refresh_taskmgr(&self, error: Option<IfeoError>) {
        let status = taskmgr_status();
        let wanted = self.settings.borrow().replace_taskmgr;
        let portable = self.portable();
        let (note, is_error) = match error {
            // 核心库的说明提到命令行的 --force，界面上换成不含它的说法。
            Some(IfeoError::UnsafeLocation(why)) => (texts::unsafe_location_note(&why), true),
            Some(e) => (texts::ifeo_error(&e), !matches!(e, IfeoError::Cancelled)),
            None if portable && matches!(status, Ok(Registration::ThisExe | Registration::NotRegistered)) => {
                let note = if wanted && matches!(status, Ok(Registration::NotRegistered)) {
                    tr("本机未登记。如需替换，请重新开启。")
                } else {
                    tr("此设置仅对本机和当前路径有效。移动或删除便携版前请先关闭。")
                };
                (note.into(), false)
            }
            None => taskmgr_note(&status, wanted),
        };
        let on = taskmgr_checked(&status, wanted, portable);
        self.settings_data(|d| {
            d.set_replace_taskmgr(on);
            d.set_taskmgr_note(note.into());
            d.set_taskmgr_error(is_error);
        });
    }

    /// 登记或撤销可能要弹出 UAC 并等待提权子进程，放到后台线程；结束后以注册表的实际状态为准。
    fn set_replace_taskmgr(&self, on: bool) {
        if self.taskmgr_busy() {
            return;
        }
        self.settings_data(|d| d.set_taskmgr_busy(true));
        self.log.borrow_mut().line(format!("接管任务管理器 设为={on}"));
        let spawned = spawn_then(
            "taskmgr-ifeo",
            move || tml_core::set_replace_taskmgr(on, false),
            move |c, result| c.finish_replace_taskmgr(on, result),
        );
        if let Err(e) = spawned {
            self.finish_replace_taskmgr(on, Err(IfeoError::ThreadSpawnFailed(e.into())));
        }
    }

    fn finish_replace_taskmgr(&self, on: bool, result: Result<(), IfeoError>) {
        let code = result.as_ref().err().map_or(0, IfeoError::exit_code);
        self.log.borrow_mut().line(format!("接管任务管理器 设为={on} 结果码={code}"));
        self.settings_data(|d| d.set_taskmgr_busy(false));
        // 成功时记下新的意愿；失败（含取消）时保持原意愿，界面开关回到注册表的实际状态。
        if result.is_ok() {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_taskmgr_prompt(false);
            }
            self.settings.borrow_mut().replace_taskmgr = on;
            self.save_settings();
        }
        self.refresh_taskmgr(result.err());
    }

    fn open_settings_folder(&self) {
        let Some(store) = &self.store else { return };
        // 先保存一次，确保文件存在、资源管理器能选中它。
        self.save_settings();
        let path: &Path = store.path();
        let result =
            tml_core::reveal_in_explorer(path).or_else(|_| path.parent().map_or(Ok(()), tml_core::reveal_in_explorer));
        if let Err(e) = result {
            self.log.borrow_mut().shell_error("打开设置文件夹", &e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 开机启动说明() {
        assert_eq!(autostart_note(&Ok(Autostart::On)), "");
        assert_eq!(autostart_note(&Ok(Autostart::Off)), "");
        assert_eq!(
            autostart_note(&Ok(Autostart::DisabledBySystem)),
            "已在 Windows 设置的“启动应用”中被禁用，重新开启即可恢复"
        );
        assert_eq!(
            autostart_note(&Ok(Autostart::OtherPath(r"D:\old.exe".into()))),
            r"已登记的是另一个位置的程序（D:\old.exe），开启后改为当前程序"
        );
        let err = AutostartError::System(tml_core::SystemError::Win32(5));
        assert_eq!(
            autostart_note(&Err(err)),
            format!("无法读取开机启动状态：{}", std::io::Error::from_raw_os_error(5))
        );
        assert_eq!(
            autostart_note(&Err(AutostartError::InvalidTestKey)),
            r"无法读取开机启动状态：TML_AUTOSTART_TEST_KEY 必须以 Software\TaskManagerLite-test\ 开头且其后不为空"
        );
    }

    #[test]
    fn 便携版只有本机登记指向当前程序才显示接管() {
        assert!(taskmgr_checked(&Ok(Registration::ThisExe), false, true));
        assert!(!taskmgr_checked(&Ok(Registration::NotRegistered), true, true));
        for exists in [true, false] {
            let old = Registration::OtherExe { debugger: "old.exe".into(), exists };
            assert!(!taskmgr_checked(&Ok(old), true, true));
        }
        let denied = Err(IfeoError::AccessDenied);
        assert!(!taskmgr_checked(&denied, true, true));
        assert!(taskmgr_checked(&denied, true, false));
    }

    #[test]
    fn 接管说明() {
        assert_eq!(taskmgr_note(&Ok(Registration::ThisExe), true), (String::new(), false));
        assert_eq!(taskmgr_note(&Ok(Registration::NotRegistered), false), (String::new(), false));
        assert_eq!(
            taskmgr_note(&Ok(Registration::NotRegistered), true),
            ("登记已被移除，重新开启即可恢复".to_owned(), false)
        );
        let other = Registration::OtherExe { debugger: "x.exe".into(), exists: true };
        assert_eq!(taskmgr_note(&Ok(other), false), ("已被其他程序接管：x.exe".to_owned(), false));
        let gone = Registration::OtherExe { debugger: "x.exe".into(), exists: false };
        assert_eq!(taskmgr_note(&Ok(gone), true), ("登记的程序已不存在（x.exe），开启后改为本程序".to_owned(), false));
        // 非字符串值：描述与改动前相同。
        let dword = Registration::OtherExe { debugger: tml_core::DebuggerValue::NonString { value_type: 4 }, exists: true };
        assert_eq!(taskmgr_note(&Ok(dword), false), ("已被其他程序接管：<非字符串值，类型 4>".to_owned(), false));
        assert_eq!(
            taskmgr_note(&Err(IfeoError::AccessDenied), false),
            ("无法读取登记状态：没有写入系统注册表的权限（需要管理员）".to_owned(), true)
        );
    }
}
