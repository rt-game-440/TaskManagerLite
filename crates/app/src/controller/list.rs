//! 列表页（启动项、服务、连接）与显存明细共用的小零件。

use std::cell::Cell;

use slint::{Model, VecModel};

/// 按行原地更新模型，不替换模型本身，列表因此不回到顶部：
/// 已有的行仅在变化时改写，多出的追加，少掉的从尾部删除。
pub(super) fn sync_rows<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: impl IntoIterator<Item = T>) {
    let mut count = 0;
    for row in rows {
        match model.row_data(count) {
            Some(old) if old == row => {}
            Some(_) => model.set_row_data(count, row),
            None => model.push(row),
        }
        count += 1;
    }
    while model.row_count() > count {
        model.remove(model.row_count() - 1);
    }
}

/// 点击表头后是否降序：再次点击当前排序列时反向，换列时从升序开始。
pub(super) fn next_descending(current: i32, descending: bool, clicked: i32) -> bool {
    current == clicked && !descending
}

/// 后台任务的序号：丢弃比已应用结果更早发出的那次，避免慢的旧结果覆盖新状态。
#[derive(Default)]
pub(super) struct Sequence {
    issued: Cell<u64>,
    applied: Cell<u64>,
}

impl Sequence {
    /// 发出一次新任务，返回它的序号。
    pub(super) fn issue(&self) -> u64 {
        let seq = self.issued.get() + 1;
        self.issued.set(seq);
        seq
    }

    /// `seq` 是否是最后发出的那次（它返回后就没有任务在进行了）。
    pub(super) fn is_latest(&self, seq: u64) -> bool {
        seq == self.issued.get()
    }

    /// 结果返回时调用：过期返回 `false`，否则记为已应用。
    pub(super) fn accept(&self, seq: u64) -> bool {
        if seq < self.applied.get() {
            return false;
        }
        self.applied.set(seq);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只按 `.0` 判等：`.1` 留着旧值即说明该行没有被改写。
    #[derive(Clone, Debug)]
    struct Row(u32, &'static str);

    impl PartialEq for Row {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }

    #[test]
    fn rows_are_updated_in_place() {
        let model = VecModel::default();
        let shown = |m: &VecModel<Row>| m.iter().map(|r| (r.0, r.1)).collect::<Vec<_>>();
        sync_rows(&model, [Row(1, "a"), Row(2, "a")]);
        assert_eq!(shown(&model), [(1, "a"), (2, "a")]);
        sync_rows(&model, [Row(1, "b"), Row(3, "b"), Row(4, "b")]);
        assert_eq!(shown(&model), [(1, "a"), (3, "b"), (4, "b")], "未变化的行不改写");
        sync_rows(&model, [Row(5, "c")]);
        assert_eq!(shown(&model), [(5, "c")]);
        sync_rows(&model, []);
        assert_eq!(model.row_count(), 0);
    }

    #[test]
    fn sort_toggles_only_on_the_same_column() {
        assert!(next_descending(1, false, 1));
        assert!(!next_descending(1, true, 1));
        assert!(!next_descending(1, false, 2));
        assert!(!next_descending(1, true, 2));
    }

    #[test]
    fn older_results_are_dropped() {
        let seq = Sequence::default();
        let (first, second) = (seq.issue(), seq.issue());
        assert!(!seq.is_latest(first) && seq.is_latest(second));
        assert!(seq.accept(first), "新结果返回前，旧结果仍可应用");
        assert!(seq.accept(second));
        assert!(!seq.accept(first), "晚到的旧结果丢弃");
        assert!(seq.accept(second));
    }
}
