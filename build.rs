//! 构建期注入 git 提交号（#80 (T3)）：`PIXELDRAW_GIT_COMMIT` 供 `header` 的
//! `git_commit` 锁定可复现的二进制来源。git 不可用、不是仓库或任何一步失败
//! 都只回退到 `"unknown"`，绝不让构建失败。

use std::process::Command;

fn main() {
    println!("cargo:rustc-env=PIXELDRAW_GIT_COMMIT={}", git_commit());
}

/// 当前 HEAD 的完整提交号；拿不到时为 `"unknown"`。
fn git_commit() -> String {
    let Ok(output) = Command::new("git").args(["rev-parse", "HEAD"]).output() else {
        return "unknown".into();
    };
    if !output.status.success() {
        return "unknown".into();
    }
    let commit = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if commit.is_empty() {
        "unknown".into()
    } else {
        commit
    }
}
