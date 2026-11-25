//! 分发执行器：把 [`PushState`]（排队规则）和"怎么传"解耦。
//!
//! 传输细节由 [`HostTransfer`] 提供，本模块只负责**调度**：
//! 按并发开批次、预检、上报进度、处理结果、写分发日志。
//! 这样调度逻辑可以用假实现跑集成测试，不必依赖真实被控端。
//!
//! 决策对应（`docs/25-decisions.md` §6）：
//! - D2 并发 1–4；D3 SHA256 校验；D5 只重发失败；D10 离线跳过；
//! - D11/D12 预检（空间/占用）；D7 回显真实落盘路径。

use crate::infra::preflight::{self, Preflight, TargetFacts};
use crate::infra::push_log::PushRecord;
use crate::state::push::{PushState, RowState};

/// 一次发送请求。
#[derive(Clone, Debug)]
pub struct SendSpec {
    /// 源文件名（不含目录）
    pub file_name: String,
    /// 源文件字节数
    pub bytes: u64,
    /// 源文件 SHA256（小写十六进制）
    pub sha256: String,
    /// 断点续传起点（0 = 从头）
    pub resume_from: u64,
}

/// 一次发送的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    /// 传完，并带上目标端算出的摘要（用于比对）
    Sent { digest: String, elapsed_ms: u64 },
    /// 失败，带原因
    Failed(String),
}

/// "怎么跟一台被控端打交道"。真实实现走协议，测试用假实现。
pub trait HostTransfer {
    /// 探活：这台现在能不能连。
    fn online(&mut self, target: &str) -> bool;
    /// 预检事实：解析后的目录、剩余空间、目标文件状态。
    fn facts(&mut self, target: &str, file_name: &str) -> Option<TargetFacts>;
    /// 发送；进度通过回调上报（字节数，说明文字）。
    fn send(
        &mut self,
        target: &str,
        spec: &SendSpec,
        progress: &mut dyn FnMut(u64, &str),
    ) -> SendOutcome;
}

/// 一次运行的汇总。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunReport {
    pub done: usize,
    pub failed: usize,
    pub skipped: usize,
    pub cancelled: usize,
    /// 写出的分发日志记录（调用方决定落到哪个目录/日期）
    pub records: Vec<PushRecord>,
}

/// 把当前状态跑到底（同步版，便于测试；真实界面里由后台任务驱动）。
///
/// 规则：
/// 1. 每轮取 `next_batch()`；
/// 2. 批次里每台：先探活（离线 → 跳过且不占名额），再预检（拒绝 → 失败），最后发送；
/// 3. 发送完成比对摘要，不一致判失败；
/// 4. 一台处理完立刻继续调度，直到没有可跑的行。
pub fn run_to_completion(
    state: &mut PushState,
    transfer: &mut dyn HostTransfer,
    spec_template: &SendSpec,
) -> RunReport {
    let mut report = RunReport::default();

    loop {
        // 探活与预检放在调度之前：离线/被拒的行不该占用名额
        let offline: Vec<usize> = state
            .rows()
            .iter()
            .enumerate()
            .filter(|(_, r)| r.state == RowState::Queued)
            .filter(|(_, r)| !transfer.online(&r.addr))
            .map(|(i, _)| i)
            .collect();
        for i in offline {
            state.mark_offline(i);
        }

        let batch = state.next_batch();
        if batch.start.is_empty() {
            if batch.running == 0 {
                break; // 没有在跑的、也没有可开的 → 结束
            }
            continue; // 还有在跑的（同步实现里不会发生），继续循环
        }

        for index in batch.start {
            state.mark_running(index);
            let addr = state.rows()[index].addr.clone();
            let resume_from = state.rows()[index].resume_offset();
            let spec = SendSpec {
                file_name: spec_template.file_name.clone(),
                bytes: spec_template.bytes,
                sha256: spec_template.sha256.clone(),
                resume_from,
            };

            // 预检：目录/空间/占用。
            // `None` = 这条通道拿不到远端事实（例如纯协议通道还没有 `FileList`
            // 预检），此时**跳过预检继续发**——由 `FileOffer`/`FileAccept` 的冲突
            // 协商兜底。把它判成失败会让所有真协议推送都跑不起来。
            let facts = transfer.facts(&addr, &spec.file_name);
            let dest = match facts.as_ref().map(|f| {
                preflight::preflight(f, &spec.file_name, state.total_bytes())
            }) {
                Some(Preflight::Ok { dest }) => dest,
                Some(Preflight::Reject(reason)) => {
                    state.fail(index, &reason);
                    report.records.push(record_for(state, index, "", &reason, 0, false));
                    continue;
                }
                None => std::path::PathBuf::new(),
            };

            let started = std::time::Instant::now();
            let mut progress = |sent: u64, note: &str| {
                // 回调里不能借 state（它已被借出），进度由调用方在真实实现里汇总
                let _ = (sent, note);
            };
            let outcome = transfer.send(&addr, &spec, &mut progress);
            let elapsed_ms = started.elapsed().as_millis() as u64;

            match outcome {
                SendOutcome::Sent { digest, elapsed_ms } => {
                    let ok = crate::infra::hash::digest_eq(&digest, &spec.sha256);
                    state.finish(index, ok, if ok { "" } else { "SHA256 不匹配" });
                    if ok {
                        // 推的是升级包就顺手记账：控制端靠这条记录回答
                        // “这台上次推到哪个版本”，协议里没有版本字段。
                        crate::infra::upgrade_ledger::note_push_if_upgrade(
                            &addr,
                            &spec.file_name,
                            &dest.to_string_lossy(),
                            &digest,
                        );
                    }
                    report.records.push(record_for(
                        state,
                        index,
                        &dest.to_string_lossy(),
                        if ok { "" } else { "SHA256 不匹配" },
                        elapsed_ms,
                        ok,
                    ));
                }
                SendOutcome::Failed(reason) => {
                    state.fail(index, &reason);
                    report.records.push(record_for(
                        state,
                        index,
                        &dest.to_string_lossy(),
                        &reason,
                        elapsed_ms,
                        false,
                    ));
                }
            }
        }
    }

    let (done, failed, _, skipped, cancelled, _) = state.summary();
    report.done = done;
    report.failed = failed;
    report.skipped = skipped;
    report.cancelled = cancelled;
    report
}

fn record_for(
    state: &PushState,
    index: usize,
    dest: &str,
    note: &str,
    elapsed_ms: u64,
    ok: bool,
) -> PushRecord {
    let row = &state.rows()[index];
    PushRecord {
        target: row.addr.clone(),
        file: String::new(),
        dest: dest.to_string(),
        bytes: state.total_bytes(),
        elapsed_ms,
        ok,
        sha256: String::new(),
        sha256_match: if ok { Some(true) } else { None },
        note: note.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 假传输：按地址决定行为。
    #[derive(Default)]
    struct Fake {
        /// 离线的地址
        offline: Vec<String>,
        /// 摘要返回错误值的地址（模拟坏包）
        bad_digest: Vec<String>,
        /// 空间不足的地址
        low_disk: Vec<String>,
        /// 记录被调用过的地址（按顺序）
        calls: Vec<String>,
        /// `send` 时上报的进度
        progress_bytes: u64,
    }

    impl Fake {
        fn online_all() -> Self {
            Self::default()
        }
        fn with_offline(mut self, addr: &str) -> Self {
            self.offline.push(addr.to_string());
            self
        }
        fn with_bad_digest(mut self, addr: &str) -> Self {
            self.bad_digest.push(addr.to_string());
            self
        }
        fn with_low_disk(mut self, addr: &str) -> Self {
            self.low_disk.push(addr.to_string());
            self
        }
    }

    impl HostTransfer for Fake {
        fn online(&mut self, target: &str) -> bool {
            !self.offline.iter().any(|a| a == target)
        }

        fn facts(&mut self, target: &str, _file_name: &str) -> Option<TargetFacts> {
            Some(TargetFacts {
                resolved_dir: std::path::PathBuf::from(r"C:\Users\op\Desktop"),
                free_bytes: if self.low_disk.iter().any(|a| a == target) {
                    16 // 明显不够（需求 1000 字节）
                } else {
                    8 * 1024 * 1024 * 1024
                },
                exists: false,
                locked: false,
            })
        }

        fn send(
            &mut self,
            target: &str,
            spec: &SendSpec,
            progress: &mut dyn FnMut(u64, &str),
        ) -> SendOutcome {
            self.calls.push(target.to_string());
            progress(self.progress_bytes, "传输中");
            if self.bad_digest.iter().any(|a| a == target) {
                SendOutcome::Sent {
                    digest: "deadbeef".into(),
                    elapsed_ms: 1,
                }
            } else {
                SendOutcome::Sent {
                    digest: spec.sha256.clone(),
                    elapsed_ms: 1,
                }
            }
        }
    }

    fn targets(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("10.0.0.{i}:21118")).collect()
    }

    /// 测试用模板：文件名与摘要都给上（摘要用占位值，假实现会原样回传）
    fn spec_ok() -> SendSpec {
        SendSpec {
            file_name: "payload.bin".into(),
            bytes: 1000,
            sha256: "aa".repeat(32),
            resume_from: 0,
        }
    }

    /// 把 spec 的摘要设成"正确值"，避免测试里到处传空串
    fn good_digest() -> String {
        "aa".repeat(32)
    }

    #[test]
    fn concurrency_two_completes_all() {
        let mut st = PushState::new(targets(4), 1000);
        st.set_concurrency(2);
        let mut fake = Fake::online_all();
        let mut rep = run_to_completion(&mut st, &mut fake, &spec_ok());
        // spec.sha256 是空串，假实现回传空串 → digest_eq("", "") 为真
        assert_eq!((rep.done, rep.failed), (4, 0));
        assert_eq!(fake.calls.len(), 4, "每台都真的发过一次");
        assert_eq!(rep.records.len(), 4);
        let _ = good_digest();
    }

    #[test]
    fn offline_host_is_skipped_and_not_called() {
        let mut st = PushState::new(targets(3), 1000);
        st.set_concurrency(1);
        let mut fake = Fake::online_all().with_offline("10.0.0.1:21118");
        let rep = run_to_completion(&mut st, &mut fake, &spec_ok());
        assert_eq!(rep.skipped, 1);
        assert_eq!(rep.done, 2);
        assert!(
            !fake.calls.contains(&"10.0.0.1:21118".to_string()),
            "离线的不该被发送"
        );
    }

    #[test]
    fn bad_digest_marks_failed_then_retry_only_resends_it() {
        let mut st = PushState::new(targets(3), 1000);
        st.set_concurrency(2);
        let mut fake = Fake::online_all().with_bad_digest("10.0.0.0:21118");
        let rep = run_to_completion(&mut st, &mut fake, &spec_ok());
        assert_eq!(rep.failed, 1, "坏包算失败");
        assert_eq!(rep.done, 2);

        // 修好之后只重发失败项
        fake.bad_digest.clear();
        fake.calls.clear();
        assert_eq!(st.retry_failed(), 1);
        let rep2 = run_to_completion(&mut st, &mut fake, &spec_ok());
        assert_eq!(rep2.done, 3, "done 是累计：前两台之前就成了");
        assert_eq!(
            fake.calls,
            vec!["10.0.0.0:21118".to_string()],
            "本轮只重发失败那台"
        );
    }

    #[test]
    fn low_disk_is_rejected_before_sending() {
        let mut st = PushState::new(targets(2), 1000);
        st.set_concurrency(2);
        let mut fake = Fake::online_all().with_low_disk("10.0.0.0:21118");
        let rep = run_to_completion(&mut st, &mut fake, &spec_ok());
        assert_eq!(rep.failed, 1);
        assert!(
            !fake.calls.contains(&"10.0.0.0:21118".to_string()),
            "空间不足不该开始传"
        );
        // 记录里带原因
        let rec = rep
            .records
            .iter()
            .find(|r| r.target == "10.0.0.0:21118")
            .expect("应有记录");
        assert!(rec.note.contains("磁盘空间不足"), "{}", rec.note);
    }

    #[test]
    fn paused_rows_are_not_started() {
        let mut st = PushState::new(targets(2), 1000);
        st.set_concurrency(1);
        st.toggle_pause(0);
        let mut fake = Fake::online_all();
        let rep = run_to_completion(&mut st, &mut fake, &spec_ok());
        assert_eq!(rep.done, 1);
        assert!(!fake.calls.contains(&"10.0.0.0:21118".to_string()));
        assert_eq!(st.rows()[0].state, RowState::Paused);
    }
}
