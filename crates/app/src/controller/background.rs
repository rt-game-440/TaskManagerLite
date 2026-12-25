//! 后台任务：开线程执行，完成后回到界面线程交给控制器。

use std::rc::Rc;

use super::Controller;

/// 在名为 `name` 的线程里执行 `work`，结果交回界面线程的 `done`；控制器已销毁时丢弃结果。
/// 线程创建失败时返回错误，`work` 与 `done` 都不会执行。
pub(super) fn spawn_then<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&Rc<Controller>, T) + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new().name(name.into()).spawn(move || {
        let result = work();
        let _ = slint::invoke_from_event_loop(move || {
            let controller = crate::CONTROLLER.with(|c| c.borrow().clone());
            if let Some(c) = controller {
                done(&c, result);
            }
        });
    })?;
    Ok(())
}
