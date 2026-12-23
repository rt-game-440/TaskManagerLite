//! 结束进程树。初次打开和每次确认都在后台查询现存的父子关系，不依赖列表刷新。

use super::*;
use crate::{ProcessMenu, texts};
use tml_core::{EndTreeOutcome, EndTreePlan, SystemError};

const STATUS_TREE: i32 = 16;
const STATUS_TREE_INCOMPLETE: i32 = 17;

#[derive(Default)]
pub(super) struct TreeState {
    pub(super) busy: Cell<bool>,
    pending: RefCell<Option<EndTreePlan>>,
}

impl Controller {
    pub(super) fn request_end_tree(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if !ui.global::<ProcessMenu>().get_can_end_tree() {
            return;
        }
        let Some((root, name, _)) = self.selected_process() else { return };
        self.run_tree(trf("{0}（PID {1}）", &[&name, &root.pid]), move || EndTreePlan::prepare(root));
    }

    pub(super) fn confirm_tree(&self, name: String) {
        let Some(plan) = self.end_tree.pending.take() else { return };
        self.run_tree(name, move || plan.confirm());
    }

    fn run_tree(
        &self,
        name: String,
        action: impl FnOnce() -> Result<EndTreeOutcome, SystemError> + Send + 'static,
    ) {
        if self.end_tree.busy.replace(true) {
            return;
        }
        let spawned = std::thread::Builder::new().name("end-tree".into()).spawn(move || {
            let result = action();
            let _ = slint::invoke_from_event_loop(move || {
                crate::CONTROLLER.with(|c| {
                    if let Some(c) = c.borrow().as_ref() {
                        c.finish_tree(name, result);
                    }
                });
            });
        });
        if let Err(e) = spawned {
            self.finish_tree(String::new(), Err(e.into()));
        }
    }

    fn finish_tree(&self, name: String, result: Result<EndTreeOutcome, SystemError>) {
        self.end_tree.busy.set(false);
        let Some(ui) = self.ui.upgrade() else { return };
        match result {
            Ok(EndTreeOutcome::Confirm(plan, change)) => {
                // 查询期间可能已弹出其它操作的确认框，不能覆盖其目标或把确认移作他用。
                if ui.get_confirm_kind() != 0 {
                    return;
                }
                let count = plan.descendants();
                let critical = plan.includes_critical();
                let pid = plan.root().pid;
                if let Some(c) = &change {
                    self.log.borrow_mut().line(format!(
                        "结束进程树 范围变化 新增={} 已退出={} 已脱离={}", c.added, c.gone, c.detached
                    ));
                }
                self.log.borrow_mut().line(format!("结束进程树 等待确认 pid={pid} 后代={count}"));
                ui.set_confirm_tree_change(change.as_ref().map(texts::tree_change).unwrap_or_default().into());
                self.end_tree.pending.replace(Some(plan));
                self.ask(CONFIRM_TREE, Vec::new(), name, count as i32, critical);
            }
            Ok(EndTreeOutcome::Finished(report)) => {
                for (key, error) in &report.unverified {
                    self.log.borrow_mut().end_error("核对父进程", key.pid, error);
                }
                for (key, error) in &report.failed {
                    self.log.borrow_mut().end_error("结束进程", key.pid, error);
                }
                self.log.borrow_mut().line(format!(
                    "结束进程树 已结束={} 已退出={} 未执行={} 失败={}",
                    report.ended, report.gone, report.skipped, report.failed.len()
                ));
                let complete = report.gone == 0 && report.skipped == 0 && report.failed.is_empty();
                self.report(if complete { STATUS_TREE } else { STATUS_TREE_INCOMPLETE }, texts::tree_report(&report));
                self.sampler.send(Command::Wake);
            }
            Err(e) => {
                self.log.borrow_mut().line("结束进程树 无法核对范围，未执行");
                self.report(STATUS_ERROR, trf("无法核对进程树，未执行。{0}", &[&e]));
            }
        }
    }
}
