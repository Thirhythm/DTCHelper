//! 流程引擎、扩展 locale 与流程目录读写的行为契约。

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use dtc_core::extensions::apply_locale;
use dtc_core::flow::{self, FlowEngine};
use dtc_core::tasks::{TaskQueue, TaskStatus};
use dtc_core::win::download::DownloadClient;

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
fn builtin_flows_are_valid() {
    let flows = flow::builtin_flows();
    assert!(!flows.is_empty(), "应至少包含一个内置流程");
    let names: Vec<&str> = flows.iter().map(|flow| flow.name.as_str()).collect();
    assert!(names.contains(&"npm 镜像配置（示例）"));
    assert!(names.contains(&"VS Code 中文语言包（示例）"));
    assert!(names.contains(&"Node.js 便携安装（示例）"));

    for flow in &flows {
        assert!(flow.builtin, "内置流程应标记 builtin：{}", flow.name);
        assert!(
            !flow.has_errors(),
            "内置流程应校验通过：{} → {:?}",
            flow.name,
            flow.issues
                .iter()
                .map(|issue| issue.message.as_str())
                .collect::<Vec<_>>()
        );
        assert!(flow.is_valid(), "内置流程应可运行：{}", flow.name);
    }

    let node = flows
        .iter()
        .find(|flow| flow.id == "builtin:node-portable")
        .expect("缺少 Node 示例");
    assert_eq!(node.steps.len(), 4);
    assert_eq!(node.steps[0].kind, "download");
    assert_eq!(node.steps[2].kind, "path");
}

#[test]
fn reports_chinese_validation_errors() {
    let cases: Vec<(&str, &str)> = vec![
        ("", "流程文件顶层必须是键值映射"),
        (
            "schema: 2\nname: 演示\nsteps:\n  - type: mkdir\n    path: C:/demo\n",
            "不支持的 schema 版本：2（当前支持 1）",
        ),
        (
            "name: 演示\nsteps:\n  - type: mkdir\n    path: C:/demo\n",
            "缺少 schema 字段，应为 schema: 1",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - type: pause\n    path: C:/demo\n",
            "第 1 个步骤类型不受支持：pause",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 下载\n    type: download\n    url: https://example.com/a.zip\n",
            "步骤「下载」缺少必填字段 dest",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - type: mkdir\n    path: ${NOPE}\n",
            "引用了未定义的变量：NOPE",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: PATH\n    type: path\n    action: append\n    path: C:/demo\n",
            "步骤「PATH」的 action 只能是 add 或 remove",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 环境\n    type: env\n    key: DEMO\n    scope: machine\n",
            "步骤「环境」的 scope 只能是 user 或 system",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 命令\n    type: run\n    command: npm\n    args: config get registry\n",
            "步骤「命令」的 args 必须是数组",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 命令\n    type: run\n    command: npm\n    timeout: 很久\n",
            "步骤「命令」的 timeout 必须是数字（秒）",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 下载\n    type: download\n    url: ftp://example.com/a.zip\n    dest: C:/demo/a.zip\n",
            "步骤「下载」的 url 必须是 http/https 地址",
        ),
        (
            "schema: 1\nname: 演示\nvariables:\n  1bad: x\nsteps:\n  - type: mkdir\n    path: C:/demo\n",
            "变量名不合法：1bad（仅支持字母、数字、下划线）",
        ),
        ("schema: 1\nname: 演示\nsteps: []\n", "steps 不能为空"),
    ];

    for (content, expected) in cases {
        let config = flow::parse(content, "case", None, false);
        assert!(
            config.has_errors(),
            "应识别为校验失败：{expected}\n{content}"
        );
        let messages: Vec<&str> = config
            .issues
            .iter()
            .map(|issue| issue.message.as_str())
            .collect();
        assert!(
            messages.iter().any(|message| message.contains(expected)),
            "缺少期望的错误文案：{expected}\n实际：{messages:?}"
        );
    }

    let invalid_step = flow::parse(
        "schema: 1\nname: 演示\nsteps:\n  - 直接文本\n",
        "case",
        None,
        false,
    );
    assert!(
        invalid_step
            .issues
            .iter()
            .any(|issue| issue.message.contains("第 1 个步骤格式错误"))
    );
}

#[test]
fn applies_locale_to_configuration_file() {
    let directory = temp_dir("locale");
    let file = directory.join("argv.json");

    apply_locale(&file, "zh-cn").expect("写入新配置失败");
    let content = fs::read_to_string(&file).unwrap();
    assert!(content.contains("\"locale\": \"zh-cn\""), "{content}");

    fs::write(
        &file,
        "// 注释里的 \"locale\": \"xx\" 不应被替换\n{\n  \"locale\": \"en\",\n  \"debug\": true\n}\n",
    )
    .unwrap();
    apply_locale(&file, "zh-cn").expect("替换配置失败");
    let content = fs::read_to_string(&file).unwrap();
    assert!(content.contains("\"locale\": \"zh-cn\""), "{content}");
    assert!(!content.contains("\"locale\": \"en\""), "{content}");
    assert!(
        content.contains("// 注释里的 \"locale\": \"xx\""),
        "{content}"
    );
    assert!(content.contains("\"debug\": true"), "{content}");
}

#[test]
fn loads_imports_and_rejects_flows() {
    let directory = temp_dir("flows");
    let valid = "schema: 1\nname: 本地示例\nsteps:\n  - type: mkdir\n    path: C:/demo\n";
    fs::write(directory.join("local.yaml"), valid).unwrap();

    let flows = flow::load_flows(&directory);
    assert_eq!(
        flows.len(),
        flow::builtin_flows().len() + 1,
        "内置流程应全部加载，并额外包含 1 个自定义流程"
    );
    let local = flows
        .iter()
        .find(|flow| !flow.builtin)
        .expect("缺少自定义流程");
    assert_eq!(local.name, "本地示例");
    assert!(!local.has_errors());

    let invalid_source = directory.join("bad.yaml");
    fs::write(
        &invalid_source,
        "schema: 1\nname: 错误示例\nsteps:\n  - type: pause\n",
    )
    .unwrap();
    let error = flow::import_flow(&invalid_source, &directory).expect_err("应拒绝非法流程");
    assert!(error.contains("流程文件校验失败"), "{error}");
    assert!(error.contains("第 1 个步骤类型不受支持：pause"), "{error}");

    let source = directory.join("外部.yaml");
    fs::write(
        &source,
        "schema: 1\nname: 测试 流程\nsteps:\n  - type: mkdir\n    path: C:/demo\n",
    )
    .unwrap();
    let imported = flow::import_flow(&source, &directory).expect("导入失败");
    assert_eq!(imported.name, "测试 流程");
    let target = directory.join("测试-流程.yaml");
    assert!(target.is_file(), "导入目标不存在：{}", target.display());
    assert!(
        imported
            .file_path
            .as_ref()
            .map(|path| path.is_file())
            .unwrap_or(false)
    );

    let error = flow::delete_flow(&flow::builtin_flows()[0]).expect_err("内置示例不可删除");
    assert!(error.contains("内置示例不可删除"));
}

#[tokio::test]
async fn runs_flow_in_temporary_directory() {
    let directory = temp_dir("flow-run");
    let base = directory.display().to_string().replace('\\', "/");
    fs::write(directory.join("source.txt"), "flow-ok").unwrap();

    let content = format!(
        "schema: 1
name: 临时目录流程
variables:
  base: \"{base}\"
steps:
  - name: 创建目录
    type: mkdir
    path: ${{base}}/out
  - name: 复制文件
    type: copy
    from: ${{base}}/source.txt
    to: ${{base}}/out/copied.txt
  - name: 删除源文件
    type: delete
    path: ${{base}}/source.txt
"
    );
    let config = flow::parse(&content, "run", None, false);
    assert!(!config.has_errors(), "{:?}", config.issues);

    let downloads = DownloadClient::new().expect("初始化下载客户端失败");
    let engine = FlowEngine::new(&downloads, &[]);
    let queue = TaskQueue::new(None);
    let (status, snapshot) = queue
        .run("flow-run", "流程测试", |context| async move {
            engine.run(&config, &context).await
        })
        .await;

    assert_eq!(
        status,
        TaskStatus::Succeeded,
        "流程执行失败：{:?}",
        snapshot
            .logs
            .iter()
            .map(|entry| entry.message.as_str())
            .collect::<Vec<_>>()
    );
    let copied = fs::read_to_string(directory.join("out").join("copied.txt")).unwrap();
    assert_eq!(copied, "flow-ok");
    assert!(!directory.join("source.txt").exists(), "源文件应被删除");
    assert!(
        snapshot
            .logs
            .iter()
            .any(|entry| entry.message.contains("流程「临时目录流程」执行完成"))
    );
}
