//! 系统层纯逻辑与临时目录内可验证的行为。

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use dtc_core::win::download::SystemProxy;
use dtc_core::win::{archive, hash, junction, path_utils};

fn temp_dir(name: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_micros())
        .unwrap_or_default();
    // 写在工程 target 目录：应用数据目录在测试沙箱下可能被重定向或拒绝访问。
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("test-tmp")
        .join(format!("{name}-{stamp}"));
    fs::create_dir_all(&directory).expect("创建测试目录失败");
    directory
}

#[test]
fn normalizes_and_compares_paths() {
    assert_eq!(path_utils::normalize(r"C:\Tools\\demo\"), r"C:\Tools\demo");
    assert_eq!(path_utils::normalize("C:/Tools/demo/"), r"C:\Tools\demo");
    assert_eq!(path_utils::normalize("D:\\"), "D:\\");
    assert!(path_utils::equals(r"C:\Tools\Demo", "c:/tools/demo"));
    assert!(!path_utils::equals(r"C:\Tools", r"C:\Tools2"));

    assert!(path_utils::is_inside(
        r"C:\Tools\demo\bin",
        r"C:\Tools\demo"
    ));
    assert!(path_utils::is_inside(r"C:\Tools\demo", r"C:\Tools\demo"));
    assert!(!path_utils::is_inside(r"C:\Tools\demo2", r"C:\Tools\demo"));
}

#[test]
fn splits_path_and_trims_url() {
    let entries = path_utils::split_path("C:\\a;; C:\\b ;");
    assert_eq!(entries, vec!["C:\\a".to_string(), "C:\\b".to_string()]);
    assert!(path_utils::split_path("   ").is_empty());
    assert_eq!(
        path_utils::trim_url(" https://example.com/demo// "),
        "https://example.com/demo"
    );
}

#[test]
fn expands_known_variables_only() {
    let unknown = path_utils::expand_environment(r"C:\%DTC_HELPER_NOT_SET%\bin");
    assert_eq!(unknown, r"C:\%DTC_HELPER_NOT_SET%\bin");

    if std::env::var("USERPROFILE").is_ok() {
        let expanded = path_utils::expand_environment("%USERPROFILE%\\dtc");
        assert!(!expanded.contains('%'), "已定义的变量应被展开：{expanded}");
    }
}

#[test]
fn selects_proxy_per_host() {
    let proxy = SystemProxy {
        enabled: true,
        servers: vec![
            ("http".to_string(), "127.0.0.1:7890".to_string()),
            ("https".to_string(), "127.0.0.1:7891".to_string()),
        ],
        bypass: vec!["<local>".to_string(), "*.example.com".to_string()],
    };

    assert_eq!(
        proxy.proxy_for("nodejs.org"),
        Some("127.0.0.1:7891".to_string())
    );
    assert_eq!(proxy.proxy_for("mirrors.example.com"), None);
    assert_eq!(proxy.proxy_for("intranet"), None);

    let wildcard = SystemProxy {
        bypass: vec!["*".to_string()],
        ..proxy
    };
    assert_eq!(wildcard.proxy_for("nodejs.org"), None);

    let disabled = SystemProxy {
        enabled: false,
        ..wildcard
    };
    assert_eq!(disabled.proxy_for("nodejs.org"), None);
}

#[test]
fn archive_roundtrip_single_root() {
    let base = temp_dir("archive");
    let zip_path = base.join("sample.zip");
    let entries = vec![
        (
            "demo/readme.txt".to_string(),
            "第一行\n第二行\n".as_bytes().to_vec(),
        ),
        ("demo/bin/demo.exe".to_string(), vec![0x4D, 0x5A, 0x90]),
    ];

    archive::create_zip(&zip_path, &entries).expect("生成压缩包失败");
    let extracted = archive::extract(&zip_path, &base.join("out")).expect("解压失败");

    assert!(
        extracted.ends_with("demo"),
        "应返回单根目录：{}",
        extracted.display()
    );
    assert_eq!(
        fs::read_to_string(extracted.join("readme.txt")).unwrap_or_default(),
        "第一行\n第二行\n"
    );
    assert!(extracted.join("bin").join("demo.exe").exists());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn finds_sha256_in_checksum_files() {
    let first = "a".repeat(64);
    let second = "b".repeat(64);
    let text = format!(
        "# SHASUMS256\n{first}  node-v22.11.0-win-x64.zip\n{second} *node-v22.11.0-x64.msi\n"
    );

    assert_eq!(
        hash::find_sha256(&text, "node-v22.11.0-win-x64.zip"),
        Some(first.clone())
    );
    // 传入完整路径时按文件名匹配。
    assert_eq!(
        hash::find_sha256(&text, r"C:\Downloads\node-v22.11.0-x64.msi"),
        Some(second.clone())
    );
    assert_eq!(hash::find_sha256(&text, "missing.zip"), None);

    let bsd = format!("SHA256 (demo.zip) = {first}");
    assert_eq!(hash::find_sha256(&bsd, "demo.zip"), Some(first.clone()));

    let single = format!("{second}\n");
    assert_eq!(hash::find_sha256(&single, "anything.zip"), Some(second));

    assert!(hash::is_sha256(&"c".repeat(64)));
    assert!(!hash::is_sha256(&"c".repeat(63)));
}

#[test]
fn computes_file_sha256() {
    let base = temp_dir("sha256");
    let file = base.join("demo.txt");
    fs::write(&file, b"abc").expect("写入测试文件失败");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("创建测试运行时失败");
    let digest = runtime
        .block_on(hash::sha256_file(&file))
        .expect("计算 SHA-256 失败");
    assert_eq!(
        digest,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn creates_and_removes_junction() {
    let base = temp_dir("junction");
    let target = base.join("target");
    let link = base.join("current");
    fs::create_dir_all(&target).expect("创建目标目录失败");
    fs::write(target.join("marker.txt"), "junction-ok").expect("写入标记文件失败");

    if junction::create(&target, &link).is_err() || !junction::exists(&link) {
        // 沙箱或受限目录不允许创建重解析点时跳过，CLI 的 `dtc-verify junction` 会在真实环境验证。
        eprintln!("跳过目录联接断言：当前环境不允许创建或识别联接");
        let _ = fs::remove_dir_all(&base);
        return;
    }
    assert_eq!(
        fs::read_to_string(link.join("marker.txt")).unwrap_or_default(),
        "junction-ok"
    );

    let resolved = junction::read_target(&link).expect("解析联接失败");
    // 联接目标可能被系统规范化（例如展开路径中的 `..`），两侧都取规范路径再比较。
    let resolved = fs::canonicalize(&resolved).unwrap_or(resolved);
    let expected = fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
    assert!(path_utils::equals(
        &resolved.display().to_string(),
        &expected.display().to_string()
    ));

    junction::remove(&link).expect("删除联接失败");
    assert!(!junction::exists(&link));
    assert!(target.exists(), "删除联接不应影响目标目录");

    let _ = fs::remove_dir_all(&base);
}
