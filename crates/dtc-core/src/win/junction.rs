//! 目录联接（Junction）创建与删除。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// 创建目录联接；已存在时先删除。
pub fn create(target: &Path, link: &Path) -> io::Result<()> {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)?;
    }
    if junction::exists(link).unwrap_or(false) {
        junction::delete(link)?;
    }
    junction::create(target, link)
}

/// 删除目录联接（不影响目标目录）。
pub fn remove(link: &Path) -> io::Result<()> {
    if junction::exists(link)? {
        junction::delete(link)?;
    }
    Ok(())
}

pub fn exists(link: &Path) -> bool {
    junction::exists(link).unwrap_or(false)
}

/// 读取联接指向的目标目录。
pub fn read_target(link: &Path) -> io::Result<PathBuf> {
    junction::get_target(link)
}
