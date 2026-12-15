//! zip 解压与目录整理。

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum ArchiveError {
    Io(String),
    Zip(String),
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "文件操作失败：{message}"),
            Self::Zip(message) => write!(formatter, "解压失败：{message}"),
        }
    }
}

impl std::error::Error for ArchiveError {}

impl From<io::Error> for ArchiveError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// 解压 zip 到目标目录；若压缩包只有一个根目录，返回该目录。
pub fn extract(archive: &Path, destination: &Path) -> Result<PathBuf, ArchiveError> {
    fs::create_dir_all(destination)?;

    let file = fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|error| ArchiveError::Zip(error.to_string()))?;

    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|error| ArchiveError::Zip(error.to_string()))?;
        // 拒绝 `..` 等越界路径，避免解压出目标目录。
        let Some(relative) = entry.enclosed_name() else {
            continue;
        };
        let target = destination.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut output = fs::File::create(&target)?;
            io::copy(&mut entry, &mut output)?;
        }
    }

    Ok(single_root(destination))
}

fn single_root(destination: &Path) -> PathBuf {
    let Ok(entries) = fs::read_dir(destination) else {
        return destination.to_path_buf();
    };
    let entries: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    if entries.len() == 1 && entries[0].is_dir() {
        return entries[0].clone();
    }
    destination.to_path_buf()
}

/// 把目录内容移动到目标目录（用于整理解压结果）。
pub fn move_directory_contents(source: &Path, destination: &Path) -> Result<(), ArchiveError> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)?.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name() else {
            continue;
        };
        let target = destination.join(name);
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            fs::rename(&path, &target)?;
        } else if metadata.is_file() {
            fs::copy(&path, &target)?;
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// 把 zip 打包到指定路径，供离线验证使用。
pub fn create_zip(
    destination: &Path,
    entries: &[(String, Vec<u8>)],
) -> Result<(), ArchiveError> {
    use std::io::Write;

    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = fs::File::create(destination)?;
    let mut writer = zip::ZipWriter::new(file);
    let options: zip::write::FileOptions<'_, ()> =
        zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    for (name, content) in entries {
        writer
            .start_file(name.as_str(), options)
            .map_err(|error| ArchiveError::Zip(error.to_string()))?;
        writer
            .write_all(content)
            .map_err(|error| ArchiveError::Zip(error.to_string()))?;
    }
    writer
        .finish()
        .map_err(|error| ArchiveError::Zip(error.to_string()))?;
    Ok(())
}
