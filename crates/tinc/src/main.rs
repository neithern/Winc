//! `tinc` 独立终端可执行文件入口，具体实现位于 `tinc-app`。

#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    tinc_app::run();
}
