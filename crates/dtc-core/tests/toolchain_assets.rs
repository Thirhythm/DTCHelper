//! 工具链 YAML 解析的行为契约，与 Flutter 版 `tool_config_parser` 对齐。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use dtc_core::models::{InstallMode, InstallScope, ManagerKind};
use dtc_core::registry::{ToolRegistry, parse};

fn assets_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("toolchains")
}

fn yaml_file_count(directory: &Path) -> usize {
    fs::read_dir(directory)
        .expect("读取工具链配置目录失败")
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            name.ends_with(".yaml") || name.ends_with(".yml")
        })
        .count()
}

/// 一份可解析的最小配置，`extra` 用于追加被测字段。
fn minimal(extra: &str) -> String {
    format!(
        "schema: 1\n\
         id: demo\n\
         name: 演示\n\
         detect:\n  executable: demo.exe\n\
         version:\n  sources:\n    type: constant\n    value: '1.0.0'\n\
         install:\n  user:\n    mode: portable\n\
         mirrors:\n  - id: official\n    name: 官方源\n    baseUrl: https://example.com/demo\n\
         {extra}"
    )
}

fn parse_extra(extra: &str) -> dtc_core::models::ToolDefinition {
    let content = minimal(extra);
    match parse(&content, "test.yaml") {
        Ok(tool) => tool,
        Err(error) => panic!("配置应当解析成功，实际报错：{error}"),
    }
}

fn parse_errors(text: &str) -> Vec<String> {
    match parse(text, "test.yaml") {
        Ok(_) => panic!("配置应当校验失败"),
        Err(error) => error.errors,
    }
}

#[test]
fn builtin_toolchains_parse_and_sort() {
    let registry = ToolRegistry::load(&assets_dir(), None);
    let issues: Vec<String> = registry
        .issues()
        .iter()
        .map(|item| item.to_string())
        .collect();
    assert!(issues.is_empty(), "存在解析问题：{issues:#?}");
    let expected_count = yaml_file_count(&assets_dir());
    assert!(expected_count > 0, "内置工具链配置目录为空");
    assert_eq!(
        registry.tools().len(),
        expected_count,
        "加载的工具数量应与目录中的 YAML 文件数量一致"
    );

    let mut ids = HashSet::new();
    for tool in registry.tools() {
        assert!(ids.insert(tool.id.clone()), "重复的 id：{}", tool.id);
        let source = tool
            .source_path
            .as_deref()
            .unwrap_or_else(|| panic!("{} 缺少来源路径", tool.id));
        assert!(
            Path::new(source).is_file(),
            "{} 的来源文件不存在：{source}",
            tool.id
        );
        assert!(!tool.mirrors.is_empty(), "{} 未配置 mirrors", tool.id);
        assert!(
            !tool.version.sources.is_empty(),
            "{} 未配置版本来源",
            tool.id
        );
        assert!(
            !tool.install_scopes().is_empty(),
            "{} 未配置安装范围",
            tool.id
        );
        for mirror in &tool.mirrors {
            assert!(
                mirror.base_url.starts_with("http://") || mirror.base_url.starts_with("https://"),
                "{} 的镜像 {} 地址不合法：{}",
                tool.id,
                mirror.id,
                mirror.base_url
            );
        }
    }

    let sorted: Vec<(&i64, &str)> = registry
        .tools()
        .iter()
        .map(|tool| (&tool.order, tool.id.as_str()))
        .collect();
    let mut expected = sorted.clone();
    expected.sort();
    assert_eq!(sorted, expected, "工具链应按 order、id 排序");
}

#[test]
fn node_matches_expected_shape() {
    let registry = ToolRegistry::load(&assets_dir(), None);
    let node = registry.by_id("node").expect("应存在 node 配置");

    assert_eq!(node.category, dtc_core::models::Category::Runtime);
    assert!(node.has_version_list(), "node 应支持历史版本列表");
    assert_eq!(node.default_mirror_id.as_deref(), Some("npmmirror"));
    assert_eq!(node.default_mirror().id, "npmmirror");
    assert!(node.has_mirror_choice());
    assert_eq!(node.package_sources.len(), 2);
    assert_eq!(
        node.default_package_source()
            .map(|source| source.id.as_str()),
        Some("npmmirror")
    );
    assert_eq!(
        node.install_scopes(),
        vec![InstallScope::User, InstallScope::System]
    );
    assert!(node.artifact_for(InstallScope::User).is_some());
    assert!(node.artifact_for(InstallScope::System).is_some());
    let checksum = node
        .artifact_for(InstallScope::User)
        .and_then(|artifact| artifact.checksums.as_ref())
        .expect("node 用户级安装包应配置校验文件");
    assert!(checksum.url.contains("SHASUMS256.txt"));
    assert_eq!(
        node.install_for(InstallScope::User)
            .map(|action| action.mode),
        Some(dtc_core::models::InstallMode::Portable)
    );
    assert_eq!(node.version.parts.len(), 0);
}

#[test]
fn scalar_and_list_forms_are_equivalent() {
    // 单值写法应被当作单元素列表。
    let tool = parse(
        "schema: 1\n\
         id: demo\n\
         name: 演示\n\
         detect:\n  executable: demo.exe\n  versionArgs: --version\n  knownPaths: C:\\Tools\\demo.exe\n\
         version:\n  sources:\n    type: constant\n    value: '1.0.0'\n\
         install:\n  user:\n    mode: portable\n\
         mirrors:\n  - id: official\n    name: 官方源\n    baseUrl: https://example.com/demo\n",
        "test.yaml",
    )
    .expect("单值写法应解析成功");

    assert_eq!(tool.version_args, vec!["--version".to_string()]);
    assert_eq!(tool.known_paths, vec!["C:\\Tools\\demo.exe".to_string()]);
    assert_eq!(tool.version.sources.len(), 1);
    assert!(!tool.has_version_list());
}

#[test]
fn mirrors_mapping_form_injects_id() {
    let tool = parse(
        "schema: 1\n\
         id: demo\n\
         name: 演示\n\
         detect:\n  executable: demo.exe\n\
         version:\n  sources:\n    type: constant\n    value: '1.0.0'\n\
         install:\n  user:\n    mode: portable\n\
         mirrors:\n  tuna:\n    name: 清华 TUNA\n    baseUrl: https://mirrors.tuna.tsinghua.edu.cn/demo\n  official:\n    name: 官方源\n    baseUrl: https://example.com/demo\n\
         defaultMirror: tuna\n",
        "test.yaml",
    )
    .expect("映射写法应解析成功");

    assert_eq!(tool.mirrors.len(), 2);
    assert_eq!(tool.mirrors[0].id, "tuna");
    assert_eq!(tool.default_mirror().id, "tuna");
    assert!(tool.has_mirror_choice());
}

#[test]
fn legacy_mirror_env_becomes_package_source() {
    let tool = parse_extra("mirrorEnv:\n  NPM_CONFIG_REGISTRY: https://registry.npmmirror.com\n");

    assert_eq!(tool.package_sources.len(), 1);
    let source = &tool.package_sources[0];
    assert_eq!(source.id, "mirrorEnv");
    assert_eq!(source.name, "国内镜像");
    assert!(source.default_enabled);
    assert_eq!(source.env[0].1, "https://registry.npmmirror.com");
}

#[test]
fn reports_missing_required_fields() {
    let errors = parse_errors(
        "schema: 2\n\
         id: Bad_Id\n\
         name: ''\n\
         detect: {}\n\
         version: {}\n\
         install: {}\n",
    );

    for expected in [
        "缺少或不受支持的 schema，应为 schema: 1",
        "id 只能包含小写字母、数字、- 和 _",
        "缺少 name",
        "缺少 detect.executable",
        "version.sources 不能为空",
        "install 需要至少声明 user 或 system 之一",
        "mirrors 不能为空",
    ] {
        assert!(
            errors.iter().any(|error| error == expected),
            "缺少错误「{expected}」，实际：{errors:#?}"
        );
    }
}

#[test]
fn reports_addon_missing_fields() {
    let errors = parse_errors(&minimal("addons:\n  templates:\n    name: 导出模板\n"));
    assert!(
        errors
            .iter()
            .any(|error| error == "addons.templates 缺少 url、target"),
        "实际：{errors:#?}"
    );
}

#[test]
fn parses_artifact_sha256_and_checksums() {
    let tool = parse_extra(
        "artifacts:\n\
         \x20 user:\n\
         \x20   fileName: 'demo-{{version}}.zip'\n\
         \x20   url: '{{mirror}}/demo-{{version}}.zip'\n\
         \x20   sha256: '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'\n\
         \x20   checksums:\n\
         \x20     url: '{{mirror}}/SHA256SUMS'\n\
         \x20     file: 'demo-{{version}}.zip'\n",
    );

    let artifact = tool
        .artifact_for(InstallScope::User)
        .expect("应解析出用户级安装包配置");
    assert_eq!(
        artifact.sha256.as_deref(),
        Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
    );
    let checksums = artifact.checksums.as_ref().expect("应解析出校验文件配置");
    assert_eq!(checksums.url, "{{mirror}}/SHA256SUMS");
    assert_eq!(checksums.file.as_deref(), Some("demo-{{version}}.zip"));
}

#[test]
fn reports_invalid_artifacts_checksums() {
    let missing_url = parse_errors(&minimal(
        "artifacts:\n\
         \x20 user:\n\
         \x20   fileName: demo.zip\n\
         \x20   checksums:\n\
         \x20     file: demo.zip\n",
    ));
    assert!(
        missing_url
            .iter()
            .any(|error| error == "artifacts.user.checksums 缺少 url"),
        "实际：{missing_url:#?}"
    );

    let missing_target = parse_errors(&minimal(
        "artifacts:\n\
         \x20 user:\n\
         \x20   sha256: '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'\n",
    ));
    assert!(
        missing_target
            .iter()
            .any(|error| error == "artifacts.user 至少需要 fileName 或 url"),
        "实际：{missing_target:#?}"
    );
}

#[test]
fn parses_addon_sha256_and_checksums() {
    let tool = parse_extra(
        "addons:\n\
         \x20 templates:\n\
         \x20   url: '{{mirror}}/templates-{{version}}.zip'\n\
         \x20   target: '{{installDir}}/templates'\n\
         \x20   sha256: '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'\n\
         \x20   checksums:\n\
         \x20     url: '{{mirror}}/SHA256SUMS'\n\
         \x20     file: 'templates-{{version}}.zip'\n",
    );
    let addon = tool.addons.first().expect("应解析出附加组件");
    assert_eq!(
        addon.sha256.as_deref(),
        Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
    );
    let checksums = addon
        .checksums
        .as_ref()
        .expect("应解析出附加组件校验文件配置");
    assert_eq!(checksums.url, "{{mirror}}/SHA256SUMS");
    assert_eq!(checksums.file.as_deref(), Some("templates-{{version}}.zip"));
}

#[test]
fn reports_invalid_sha256_and_addon_checksums() {
    let invalid_artifact = parse_errors(&minimal(
        "artifacts:\n\
         \x20 user:\n\
         \x20   fileName: demo.zip\n\
         \x20   sha256: not-a-hash\n",
    ));
    assert!(
        invalid_artifact
            .iter()
            .any(|error| error == "artifacts.user.sha256 必须是 64 位十六进制 SHA-256"),
        "实际：{invalid_artifact:#?}"
    );

    let invalid_addon = parse_errors(&minimal(
        "addons:\n\
         \x20 templates:\n\
         \x20   url: '{{mirror}}/t.zip'\n\
         \x20   target: '{{installDir}}'\n\
         \x20   sha256: abc\n\
         \x20   checksums:\n\
         \x20     file: t.zip\n",
    ));
    assert!(
        invalid_addon
            .iter()
            .any(|error| error == "addons.templates.sha256 必须是 64 位十六进制 SHA-256"),
        "实际：{invalid_addon:#?}"
    );
    assert!(
        invalid_addon
            .iter()
            .any(|error| error == "addons.templates.checksums 缺少 url"),
        "实际：{invalid_addon:#?}"
    );
}

#[test]
fn reports_unknown_default_mirror() {
    let errors = parse_errors(&minimal("defaultMirror: missing\n"));
    assert!(
        errors
            .iter()
            .any(|error| error == "defaultMirror 未在 mirrors 中定义：missing"),
        "实际：{errors:#?}"
    );
}

#[test]
fn reports_unsupported_version_source_type() {
    let errors = parse_errors(
        "schema: 1\n\
         id: demo\n\
         name: 演示\n\
         detect:\n  executable: demo.exe\n\
         version:\n  sources:\n    type: unknown\n\
         install:\n  user:\n    mode: portable\n\
         mirrors:\n  - id: official\n    name: 官方源\n    baseUrl: https://example.com/demo\n",
    );
    assert!(
        errors
            .iter()
            .any(|error| error == "version.sources[0].type 不受支持：unknown"),
        "实际：{errors:#?}"
    );
}

#[test]
fn rejects_non_mapping_document() {
    let errors = parse_errors("- a\n- b\n");
    assert_eq!(errors, vec!["顶层必须是键值映射".to_string()]);
}

#[test]
fn manager_mode_accepts_supported_package_managers() {
    for name in ["npm", "pnpm", "uv", "pipx", "winget", "scoop", "rustup"] {
        let content = format!(
            "schema: 1\n\
             id: demo\n\
             name: 演示\n\
             detect:\n  executable: demo.exe\n\
             version:\n  sources:\n    type: constant\n    value: '1.0.0'\n\
             install:\n  user:\n    mode: manager\n    manager: {name}\n\
             mirrors:\n  - id: official\n    name: 官方源\n    baseUrl: https://example.com/demo\n"
        );
        let tool = parse(&content, "test.yaml")
            .unwrap_or_else(|error| panic!("{name} 应解析成功：{error}"));
        assert_eq!(
            tool.install_for(InstallScope::User)
                .and_then(|action| action.manager_kind()),
            ManagerKind::from_name(name),
            "{name} 应被识别为受支持的包管理器"
        );
    }
}

#[test]
fn rejects_unsupported_manager_name() {
    let errors = parse_errors(
        "schema: 1\n\
         id: demo\n\
         name: 演示\n\
         detect:\n  executable: demo.exe\n\
         version:\n  sources:\n    type: constant\n    value: '1.0.0'\n\
         install:\n  system:\n    mode: manager\n    manager: yarn\n\
         mirrors:\n  - id: official\n    name: 官方源\n    baseUrl: https://example.com/demo\n",
    );
    assert!(
        errors.iter().any(|error| error
            == "install.system.manager 不受支持：yarn（可选 rustup/npm/pnpm/uv/pipx/winget/scoop）"),
        "实际：{errors:#?}"
    );
}

#[test]
fn builtin_tools_use_supported_managers() {
    let registry = ToolRegistry::load(&assets_dir(), None);
    for tool in registry.tools() {
        for scope in tool.install_scopes() {
            let action = tool.install_for(scope).expect("缺少安装动作");
            if action.mode != InstallMode::Manager {
                continue;
            }
            assert!(
                action.manager_kind().is_some(),
                "{} 的 {} 安装使用了不受支持的包管理器：{:?}",
                tool.id,
                scope.as_str(),
                action.manager
            );
        }
    }
}
