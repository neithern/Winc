//! 终端最近输出的保存与异常退出/重启恢复（复用 Winc `winc-pty`、`winc-config` 与 `winc-i18n` 机制）：
//! 每个内置 PTY 窗格对应 `state.json` 旁 `terminals/` 目录中的一个文件；辅助进程 `winc-pty` 在正常退出、
//! 关闭窗口或主进程异常崩溃（管道断开）时自动原子写入最近输出（上限 1 MiB），下次重启时先回放上次输出。

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::*;

/// 上次的输出最多读入的字节数（1 MiB），与 `winc-pty` 辅助进程保存的上限一致。
const REPLAY_BYTES: u64 = 1 << 20;

/// 新建或恢复终端窗格时的输出记录参数。
pub(super) struct OutputStart {
    /// 保存的文件名，记在 `TermTab.output` 与 `state.json` 中。
    pub name: String,
    /// 先写回终端的上次输出；新建窗格或文件不存在时为空。
    pub replay: Vec<u8>,
    /// 交给 `winc-pty` 辅助进程的记录文件路径字节。
    pub record: Vec<u8>,
}

impl TincApp {
    /// 保存终端最近输出的目录；下拉终端、关闭了恢复输出，或无状态路径时返回 `None`。
    pub(super) fn terminal_outputs_dir(&self) -> Option<PathBuf> {
        if self.is_quick_terminal || self.config.terminal_restore_output == Some(false) {
            return None;
        }
        winc_config::terminal_outputs_dir(state::state_path().as_deref()?)
    }

    /// 为新建或恢复的内置 PTY 窗格准备输出记录与回放数据。
    pub(super) fn start_pane_output(&self, saved: Option<&str>) -> Option<OutputStart> {
        let dir = self.terminal_outputs_dir()?;
        Some(start_output(&dir, saved))
    }

    /// 通知 `winc-pty` 立即将所有正在记录的窗格输出落盘（正常关窗或退出前调用）。
    pub(crate) fn record_terminal_outputs(&self) {
        let Some(client) = &self.client else {
            return;
        };
        for tab in &self.tabs {
            for pane in tab.panes() {
                if pane.output.is_some() {
                    client.send(&ToHelper::Record {
                        tab: pane.id,
                        save: true,
                    });
                }
            }
        }
    }

    /// 设置中关闭「恢复终端输出」后：停止所有窗格记录，并在后台清理已保存的输出文件。
    pub(crate) fn stop_terminal_outputs(&mut self) {
        let client = self.client.as_ref();
        let mut forget = |tab: &mut TermTab| {
            if tab.output.take().is_some()
                && let Some(client) = client
            {
                client.send(&ToHelper::Record {
                    tab: tab.id,
                    save: false,
                });
            }
        };
        for tab in &mut self.tabs {
            forget(tab);
            if let Some(split) = &mut tab.split {
                split.others.iter_mut().for_each(&mut forget);
            }
        }
        if let Some(dir) = state::state_path()
            .as_deref()
            .and_then(winc_config::terminal_outputs_dir)
        {
            prune_in_background(dir, HashSet::new());
        }
    }
}

/// 准备终端输出记录与回放（与 `winc-app/src/app/terminal/output.rs::start_output` 保持一致）：
/// 恢复会话时沿用上次的文件名 `saved`，读出其中最多 1 MiB 的输出并在末尾附加一行淡色说明；
/// 新建窗格或无旧文件名时生成新的唯一文件名。
pub(super) fn start_output(dir: &Path, saved: Option<&str>) -> OutputStart {
    let name = saved.map_or_else(new_name, str::to_owned);
    let path = dir.join(&name);
    let mut bytes = Vec::new();
    if saved.is_some() {
        let read = std::fs::File::open(&path)
            .and_then(|file| file.take(REPLAY_BYTES).read_to_end(&mut bytes));
        if read.is_ok_and(|n| n > 0) {
            let note = winc_i18n::t!("terminal-output-restored");
            bytes.extend_from_slice(format!("\x1b[0;2m{note}\x1b[0m\r\n").as_bytes());
        } else {
            bytes.clear();
        }
    }
    OutputStart {
        name,
        replay: bytes,
        record: os_bytes(path.as_os_str()),
    }
}

/// 清理 `dir` 中不在 `keep` 里的孤立输出文件以及未写完的临时文件。
fn prune_dir(dir: &Path, keep: &HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_str().is_some_and(|name| keep.contains(name)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// 在后台线程删掉 `dir` 中不在 `keep` 里的文件（与 Winc `prune_in_background` 保持一致）。
pub(crate) fn prune_in_background(dir: PathBuf, keep: HashSet<String>) {
    let spawned = std::thread::Builder::new()
        .name("tinc-terminal-outputs".to_owned())
        .spawn(move || prune_dir(&dir, &keep));
    if let Err(error) = spawned {
        if crate::i18n::is_en() {
            eprintln!("tinc: failed to prune terminal outputs: {error}");
        } else {
            eprintln!("tinc: 无法清理终端输出：{error}");
        }
    }
}

/// 生成新的唯一输出文件名：时间（纳秒）、进程号与递增计数，只含字母、数字与 `-`。
fn new_name() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{now:x}-{:x}-{n:x}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_output_replays_saved_bytes_with_restored_notice() {
        let dir = std::env::temp_dir().join(format!("tinc-output-test-{}", new_name()));
        std::fs::create_dir_all(&dir).unwrap();
        let saved_name = "pane-saved-1";
        std::fs::write(dir.join(saved_name), b"hello from previous session\r\n").unwrap();

        let fresh = start_output(&dir, None);
        assert!(!fresh.name.is_empty());
        assert!(fresh.replay.is_empty());
        assert!(!fresh.record.is_empty());

        let restored = start_output(&dir, Some(saved_name));
        assert_eq!(restored.name, saved_name);
        let text = String::from_utf8_lossy(&restored.replay);
        assert!(text.starts_with("hello from previous session\r\n"));
        assert!(text.contains(winc_i18n::t!("terminal-output-restored")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_dir_removes_orphans_and_keeps_active_files() {
        let dir = std::env::temp_dir().join(format!("tinc-prune-test-{}", new_name()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("keep-1"), b"a").unwrap();
        std::fs::write(dir.join("orphan-1"), b"b").unwrap();
        std::fs::write(dir.join("keep-1.partial"), b"c").unwrap();

        let keep: HashSet<String> = ["keep-1".to_owned()].into_iter().collect();
        prune_dir(&dir, &keep);

        assert!(dir.join("keep-1").exists());
        assert!(!dir.join("orphan-1").exists());
        assert!(!dir.join("keep-1.partial").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
