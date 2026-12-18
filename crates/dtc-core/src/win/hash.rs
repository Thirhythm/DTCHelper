//! 文件哈希：校验下载产物完整性。

use std::fmt;
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub struct HashError {
    pub message: String,
}

impl fmt::Display for HashError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for HashError {}

impl From<std::io::Error> for HashError {
    fn from(error: std::io::Error) -> Self {
        Self {
            message: error.to_string(),
        }
    }
}

/// 计算文件的 SHA-256（小写十六进制）；大文件读取放到阻塞线程，避免占用运行时。
pub async fn sha256_file(path: &Path) -> Result<String, HashError> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || sha256_file_blocking(&path))
        .await
        .map_err(|error| HashError {
            message: format!("哈希计算任务异常：{error}"),
        })?
}

fn sha256_file_blocking(path: &Path) -> Result<String, HashError> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 256 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 是否为 64 位十六进制 SHA-256。
pub fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|character| character.is_ascii_hexdigit())
}

/// 从校验文件文本中提取指定文件的 SHA-256。
///
/// 兼容三种常见写法：
/// - GNU 校验文件：`<hash>  <文件名>` 或 `<hash> *<文件名>`
/// - BSD 校验文件：`SHA256 (<文件名>) = <hash>`
/// - 只包含一个哈希的 `.sha256` 文件
///
/// `file_name` 为空或校验文件中未声明文件名时，退化为返回第一个哈希。
pub fn find_sha256(text: &str, file_name: &str) -> Option<String> {
    let target = file_name
        .trim()
        .trim_start_matches('*')
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    let mut single: Option<String> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("SHA256 (") {
            if let Some((name, hash)) = rest.split_once(") = ") {
                let hash = hash.trim();
                if is_sha256(hash) && (target.is_empty() || name.eq_ignore_ascii_case(&target)) {
                    return Some(hash.to_lowercase());
                }
            }
            continue;
        }

        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        if !is_sha256(hash) {
            continue;
        }
        match parts.next() {
            Some(name) => {
                let name = name
                    .trim_start_matches('*')
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or_default()
                    .to_lowercase();
                if target.is_empty() || name == target {
                    return Some(hash.to_lowercase());
                }
            }
            None => {
                if single.is_none() {
                    single = Some(hash.to_lowercase());
                }
            }
        }
    }

    single
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const HASH_A: &str = "4d3d2f2e5f6a7b8c9d0e1f2a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e";
    const HASH_B: &str = "9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b9c8d7e6f5a4b3c2d1e0f9a8b";
    const HASH_C: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HASH_D: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn checksum_fixture() -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("hash")
            .join("SHASUMS256.txt");
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("读取 fixture {} 失败：{error}", path.display()))
    }

    #[test]
    fn recognizes_sha256_format() {
        assert!(is_sha256(HASH_A));
        assert!(is_sha256(&HASH_A.to_uppercase()));
        assert!(!is_sha256("abc"));
        assert!(!is_sha256(&format!("{HASH_A}0")));
        assert!(!is_sha256(&HASH_A.replace("4d", "zz")));
    }

    #[test]
    fn finds_hashes_in_gnu_and_bsd_checksum_fixtures() {
        let text = checksum_fixture();
        assert_eq!(
            find_sha256(&text, "node-v22.14.0-win-x64.zip").as_deref(),
            Some(HASH_A)
        );
        // GNU 校验文件里的 `*文件名` 写法。
        assert_eq!(
            find_sha256(&text, "node-v22.14.0-win-x64.7z").as_deref(),
            Some(HASH_B)
        );
        // BSD 校验文件：`SHA256 (文件名) = 哈希`。
        assert_eq!(
            find_sha256(&text, "node-v20.19.0-x64.msi").as_deref(),
            Some(HASH_D)
        );
        // 传入完整路径时按文件名部分匹配。
        assert_eq!(
            find_sha256(&text, "C:\\Downloads\\node-v20.19.0-win-x64.zip").as_deref(),
            Some(HASH_C)
        );
        assert_eq!(find_sha256(&text, "missing.zip"), None);
    }

    #[test]
    fn tolerates_comments_crlf_and_bare_hash_files() {
        let text = format!("# 注释行\r\n\r\n{}\r\n", HASH_A.to_uppercase());
        assert_eq!(find_sha256(&text, "anything.zip").as_deref(), Some(HASH_A));
        assert_eq!(find_sha256(&text, "").as_deref(), Some(HASH_A));
        assert_eq!(find_sha256("not a hash file\n", "anything.zip"), None);
        assert_eq!(find_sha256("", "anything.zip"), None);
    }
}
