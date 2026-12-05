//! 构建期注入 git 提交号（#80 (T3)）：`PIXELDRAW_GIT_COMMIT` 供 `header` 的
//! `git_commit` 锁定可复现的二进制来源。git 不可用、不是仓库或任何一步失败
//! 都只回退到 `"unknown"`，绝不让构建失败。
//!
//! 同时登记提交号真正依赖的仓库文件（#83）：HEAD、HEAD 指向的符号引用与
//! `packed-refs`。每次提交 / checkout 都会改动其中之一，cargo 因此只在提交
//! 真的变了时重跑本脚本。路径一律用 `git rev-parse --git-path` 解析，链接
//! worktree（`.git/worktrees/<name>/HEAD`）与 packed refs 都不会指错；任何
//! 一步失败只是少登记一个路径，不报错、不制造噪音。

use std::process::Command;

fn main() {
    println!("cargo:rustc-env=PIXELDRAW_GIT_COMMIT={}", git_commit());
    for path in rebuild_paths() {
        println!("cargo:rerun-if-changed={path}");
    }
}

/// 当前 HEAD 的完整提交号；拿不到时为 `"unknown"`。
fn git_commit() -> String {
    git_output(&["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".into())
}

/// 一次 `git` 调用成功时的去空白 stdout；git 缺失、非仓库或失败时返回
/// `None`（构建脚本必须能在没有 git 的环境里静默降级）。
fn git_output(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

/// 提交号可能变化的仓库文件（`--git-path` 对链接 worktree 也安全）：
/// HEAD 本身、HEAD 指向的符号引用（如 `refs/heads/feat/x`）与 `packed-refs`。
fn rebuild_paths() -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(head) = git_output(&["rev-parse", "--git-path", "HEAD"]) {
        paths.push(head);
    }
    if let Some(reference) = git_output(&["rev-parse", "--symbolic-full-name", "HEAD"])
        && let Some(path) = git_output(&["rev-parse", "--git-path", &reference])
    {
        paths.push(path);
    }
    if let Some(packed) = git_output(&["rev-parse", "--git-path", "packed-refs"]) {
        paths.push(packed);
    }
    paths
}
