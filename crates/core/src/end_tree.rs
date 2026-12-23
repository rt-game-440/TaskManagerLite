//! 结束进程树时独立于刷新周期重新取样。待确认的范围只保存身份，不保留进程句柄。

use std::collections::{HashMap, HashSet};

use windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS;

use crate::control::{EndError, end_process_if, is_critical, live_handle, running};
use crate::nt::{ProcessQuery, RawProcess};
use crate::view::{parent_indices, postorder};
use crate::{ProcessKey, SystemError};

#[derive(Debug)]
pub struct EndTreePlan {
    root: ProcessKey,
    parents: HashMap<ProcessKey, Option<ProcessKey>>,
    order: Vec<ProcessKey>,
    critical: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct TreeChange {
    pub added: usize,
    pub gone: usize,
    pub detached: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct EndTreeReport {
    pub ended: usize,
    pub gone: usize,
    /// 无法验证完整父链，或根进程退出，因此没有尝试结束的进程。
    pub skipped: usize,
    /// 导致跳过的父链查询错误。多个后代可能受同一个祖先影响，不重复计为结束失败。
    pub unverified: HashMap<ProcessKey, EndError>,
    pub failed: Vec<(ProcessKey, EndError)>,
    pub root_gone: bool,
}

#[derive(Debug)]
pub enum EndTreeOutcome {
    /// 这次没有执行任何结束操作，必须先确认新范围。
    Confirm(EndTreePlan, Option<TreeChange>),
    Finished(EndTreeReport),
}

fn key(p: &RawProcess) -> ProcessKey {
    ProcessKey { pid: p.pid, create_time: p.create_time }
}

fn read_processes() -> Result<Vec<RawProcess>, SystemError> {
    ProcessQuery::default().query().map_err(|e| SystemError::from_windows(&e))
}

impl EndTreePlan {
    /// 即使列表暂停也只对当前仍在运行的原实例发起确认。
    pub fn prepare(root: ProcessKey) -> Result<EndTreeOutcome, SystemError> {
        Ok(match Self::from_processes(root, &read_processes()?) {
            Some(plan) => EndTreeOutcome::Confirm(plan, None),
            None => EndTreeOutcome::Finished(EndTreeReport { gone: 1, root_gone: true, ..Default::default() }),
        })
    }

    pub fn root(&self) -> ProcessKey {
        self.root
    }

    pub fn descendants(&self) -> usize {
        self.order.len() - 1
    }

    pub fn includes_critical(&self) -> bool {
        self.critical
    }

    fn from_processes(root: ProcessKey, rows: &[RawProcess]) -> Option<Self> {
        let root_i = rows.iter().position(|p| key(p) == root)?;
        let index = parent_indices(rows.iter().map(|p| Some((key(p), p.parent_pid))));
        let ids = postorder(&index, root_i);
        let critical = ids.iter().any(|&i| is_critical(&rows[i]));
        let mut parents = HashMap::with_capacity(ids.len());
        let mut order = Vec::with_capacity(ids.len());
        for i in ids {
            let member = key(&rows[i]);
            let parent = if i == root_i { None } else { index[i].map(|j| key(&rows[j])) };
            parents.insert(member, parent);
            order.push(member);
        }
        Some(Self { root, parents, order, critical })
    }

    /// 消耗一次确认。只比较身份、父链和关键进程提示，兄弟进程枚举顺序变化无需再次确认。
    pub fn confirm(self) -> Result<EndTreeOutcome, SystemError> {
        let rows = read_processes()?;
        Ok(self.recheck(&rows, Self::execute))
    }

    fn recheck(self, rows: &[RawProcess], execute: impl FnOnce(&Self) -> EndTreeReport) -> EndTreeOutcome {
        let current = Self::from_processes(self.root, rows);
        if let Some(plan) = &current
            && self.parents == plan.parents && self.critical == plan.critical {
            return EndTreeOutcome::Finished(execute(plan));
        }
        let live: HashSet<_> = rows.iter().map(key).collect();
        let gone = self.order.iter().filter(|k| !live.contains(k)).count();
        let Some(plan) = current else {
            return EndTreeOutcome::Finished(EndTreeReport {
                root_gone: true, gone, skipped: self.order.len() - gone, ..Default::default()
            });
        };
        let added = plan.order.iter().filter(|k| !self.parents.contains_key(k)).count();
        let detached = self.order.iter().filter(|k| live.contains(k) && !plan.parents.contains_key(k)).count();
        EndTreeOutcome::Confirm(plan, Some(TreeChange { added, gone, detached }))
    }

    fn attached(
        &self,
        mut child: ProcessKey,
        report: &mut EndTreeReport,
        mut alive: impl FnMut(ProcessKey) -> Result<bool, EndError>,
    ) -> bool {
        while let Some(parent) = self.parents[&child] {
            match alive(parent) {
                Ok(true) => child = parent,
                Ok(false) | Err(EndError::Gone) => return false,
                Err(e) => {
                    report.unverified.insert(parent, e);
                    return false;
                }
            }
        }
        true
    }

    fn execute(&self) -> EndTreeReport {
        // 父 PID 是创建时的记录。固定每个祖先的原实例，逐个结束前再检查整条父链是否仍存活。
        let mut handles = HashMap::new();
        let mut report = EndTreeReport::default();
        for &target in &self.order {
            let result = end_process_if(target, || {
                self.attached(target, &mut report, |parent| {
                    let handle = handles.entry(parent).or_insert_with(|| live_handle(parent, PROCESS_ACCESS_RIGHTS(0)));
                    handle.as_ref().map_err(Clone::clone).and_then(running)
                })
            });
            match result {
                Ok(true) => report.ended += 1,
                Ok(false) => report.skipped += 1,
                Err(EndError::Gone) => {
                    report.gone += 1;
                    report.root_gone |= target == self.root;
                }
                Err(e) => report.failed.push((target, e)),
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, parent_pid: u32, create_time: u64) -> RawProcess {
        RawProcess {
            pid, parent_pid, create_time, name: "same.exe".into(), session_id: 1,
            cpu_time: 0, private_working_set: 0, io_bytes: 0, base_priority: 8,
            handles: 0, threads: 1, working_set: 0, peak_working_set: 0, commit: 0, suspended: false,
        }
    }

    fn tree() -> [RawProcess; 4] {
        [row(11, 0, 1), row(13, 11, 2), row(15, 13, 3), row(17, 0, 4)]
    }

    fn plan() -> EndTreePlan {
        let rows = tree();
        EndTreePlan::from_processes(key(&rows[0]), &rows).unwrap()
    }

    fn never_execute(_: &EndTreePlan) -> EndTreeReport {
        panic!("范围已变化，不能执行")
    }

    #[test]
    fn failed_ancestor_check_skips_descendants_and_preserves_the_cause() {
        let plan = plan();
        let mut report = EndTreeReport::default();
        let cause = EndError::Other(SystemError::Win32(6));
        for &child in &plan.order[..2] {
            assert!(!plan.attached(child, &mut report, |p| {
                if p == plan.root { Err(cause.clone()) } else { Ok(true) }
            }));
        }
        assert_eq!(report.unverified, HashMap::from([(plan.root, cause)]));
        assert!(report.failed.is_empty());
    }

    #[test]
    fn missing_or_reused_root_stops_the_entire_operation() {
        let mut rows = tree();
        rows[0].create_time = 5;
        for current in [&rows[1..], &rows[..]] {
            let EndTreeOutcome::Finished(report) = plan().recheck(current, never_execute) else { panic!() };
            assert_eq!(report, EndTreeReport { root_gone: true, gone: 1, skipped: 2, ..Default::default() });
        }
    }

    #[test]
    fn orphan_is_excluded_even_after_reconfirmation() {
        let [a, _, c, d] = tree();
        let current = [a, c, d];
        let EndTreeOutcome::Confirm(new, Some(change)) = plan().recheck(&current, never_execute) else { panic!() };
        assert_eq!(change, TreeChange { added: 0, gone: 1, detached: 1 });
        assert_eq!(new.descendants(), 0);
        let result = new.recheck(&current, |p| {
            assert_eq!(p.order, [key(&current[0])]);
            EndTreeReport { ended: 1, ..Default::default() }
        });
        assert!(matches!(result, EndTreeOutcome::Finished(EndTreeReport { ended: 1, .. })));
    }

    #[test]
    fn replaced_child_or_new_critical_flag_requires_another_confirmation() {
        let mut rows = tree();
        rows[2].create_time = 9;
        let EndTreeOutcome::Confirm(new, Some(change)) = plan().recheck(&rows, never_execute) else { panic!() };
        assert_eq!(change, TreeChange { added: 1, gone: 1, detached: 0 });
        assert_eq!(new.descendants(), 2);
        rows[2].name = "explorer.exe".into();
        let EndTreeOutcome::Confirm(critical, Some(_)) = new.recheck(&rows, never_execute) else { panic!() };
        assert!(critical.includes_critical());
    }

    #[test]
    fn new_child_requires_confirmation_but_a_different_enumeration_order_does_not() {
        let mut rows = tree();
        rows[3].parent_pid = rows[0].pid;
        let EndTreeOutcome::Confirm(new, Some(change)) = plan().recheck(&rows, never_execute) else { panic!() };
        assert_eq!(change, TreeChange { added: 1, gone: 0, detached: 0 });
        rows.reverse();
        let result = new.recheck(&rows, |p| {
            assert_eq!(p.order.last(), Some(&p.root));
            assert_eq!(p.order.len(), 4);
            EndTreeReport { ended: 4, ..Default::default() }
        });
        assert!(matches!(result, EndTreeOutcome::Finished(EndTreeReport { ended: 4, .. })));
    }
}
