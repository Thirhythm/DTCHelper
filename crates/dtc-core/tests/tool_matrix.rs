//! 工具矩阵回归的离线契约：依赖引用、编辑器联动与扩展筛选。

use std::collections::HashSet;
use std::path::PathBuf;

use dtc_core::install::InstallService;
use dtc_core::models::InstallMode;
use dtc_core::registry::ToolRegistry;

fn registry() -> ToolRegistry {
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("toolchains");
    ToolRegistry::load(&assets, None)
}

#[test]
fn requires_reference_existing_tools() {
    let registry = registry();
    let ids: HashSet<&str> = registry.tools().iter().map(|tool| tool.id.as_str()).collect();
    let mut checked = 0;
    for tool in registry.tools() {
        for id in &tool.requires {
            checked += 1;
            assert!(
                ids.contains(id.as_str()),
                "{} 的 requires 引用了不存在的工具 {id}",
                tool.id
            );
        }
    }
    assert!(checked >= 10, "依赖关系数量异常：{checked}");
}

#[test]
fn extension_languages_reference_existing_tools() {
    let registry = registry();
    let ids: HashSet<&str> = registry.tools().iter().map(|tool| tool.id.as_str()).collect();
    for tool in registry.tools() {
        for extension in &tool.extensions {
            for id in &extension.languages {
                assert!(
                    ids.contains(id.as_str()),
                    "{} 的扩展 {} 引用了不存在的工具 {id}",
                    tool.id,
                    extension.id
                );
            }
            if extension.is_language_pack() {
                assert!(
                    tool.locale_file.is_some(),
                    "{} 的扩展 {} 声明了 locale，但缺少 localeFile",
                    tool.id,
                    extension.id
                );
            }
        }
    }
}

#[test]
fn editor_only_offers_language_packs() {
    let registry = registry();
    let vscode = registry.by_id("vscode").expect("缺少 VS Code 配置");
    assert!(vscode.is_editor());

    let installable = vscode.install_extensions();
    assert!(!installable.is_empty());
    assert!(
        installable
            .iter()
            .all(|extension| extension.is_language_pack()),
        "编辑器安装时不应提供非语言包扩展"
    );

    let defaults = vscode.default_extension_ids();
    assert_eq!(
        defaults,
        vec!["ms-ceintl.vscode-language-pack-zh-hans".to_string()]
    );

    let linked = vscode.editor_extensions_for("python");
    assert!(
        linked.iter().any(|extension| extension.id == "ms-python.python"),
        "VS Code 应为 Python 提供语言扩展"
    );
    assert!(
        linked.iter().all(|extension| !extension.is_language_pack()),
        "编辑器联动只提供非语言包扩展"
    );
}

#[test]
fn editor_candidates_cover_common_languages() {
    let registry = registry();
    for tool_id in ["python", "jdk", "go", "rust"] {
        let candidates: Vec<&str> = registry
            .tools()
            .iter()
            .filter(|tool| {
                tool.is_editor() && !tool.editor_extensions_for(tool_id).is_empty()
            })
            .map(|tool| tool.id.as_str())
            .collect();
        assert!(
            !candidates.is_empty(),
            "{tool_id} 至少应有一个可选编辑器"
        );
    }
}

#[test]
fn every_scope_has_artifact_or_version_list() {
    let registry = registry();
    for tool in registry.tools() {
        let scopes = tool.install_scopes();
        assert!(!scopes.is_empty(), "{} 未配置安装范围", tool.id);
        for scope in scopes {
            let mode = tool
                .install_for(scope)
                .map(|action| action.mode)
                .expect("缺少安装动作");
            if mode == InstallMode::Manager {
                continue;
            }
            let mirror = tool.default_mirror();
            let has_template = tool.artifact_for(scope).is_some()
                || mirror
                    .artifacts
                    .iter()
                    .any(|(item, _)| *item == scope);
            if has_template {
                let version = tool.fallback_version().unwrap_or("0.0.0");
                InstallService::plan(tool, scope, &mirror.id, version).unwrap_or_else(|error| {
                    panic!("{} {} 安装包地址无法生成：{error}", tool.id, scope.as_str())
                });
            } else {
                assert!(
                    tool.has_version_list(),
                    "{} {} 既无安装包模板也无版本目录",
                    tool.id,
                    scope.as_str()
                );
            }
        }
    }
}
