//! 流程引擎、扩展 locale 与流程目录读写的行为契约。

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use dtc_core::extensions::apply_locale;
use dtc_core::flow::{self, FlowEngine, PlanStatus};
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

#[test]
fn validates_conditions_http_and_retries() {
    let cases: Vec<(&str, &str)> = vec![
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when: hello\n",
            "步骤「条件」的 when 必须是键值映射",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when:\n      exists: true\n",
            "步骤「条件」的 when 需要 path 或 variable",
        ),
        (
            "schema: 1\nname: 演示\nvariables:\n  mode: on\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when:\n      path: C:/demo\n      variable: mode\n",
            "步骤「条件」的 when 不能同时设置 path 与 variable",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when:\n      path: C:/demo\n      exists: maybe\n",
            "步骤「条件」的 when.exists 必须是 true 或 false",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when:\n      variable: NOPE\n      equals: on\n",
            "步骤「条件」的 when.variable 引用了未定义的变量：NOPE",
        ),
        (
            "schema: 1\nname: 演示\nvariables:\n  mode: on\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when:\n      variable: mode\n",
            "步骤「条件」的 when 需要 equals 或 notEquals",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when:\n      all: hello\n",
            "步骤「条件」的 when.all 必须是数组",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when:\n      all: []\n",
            "步骤「条件」的 when.all 至少需要一个条件",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when:\n      any:\n        - 直接文本\n",
            "步骤「条件」的 when.any 的每一项必须是键值映射",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when:\n      path: C:/demo\n      all:\n        - path: C:/other\n",
            "步骤「条件」的 when 不能与 all / any 组合同时使用",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when:\n      all:\n        - path: C:/a\n      any:\n        - path: C:/b\n",
            "步骤「条件」的 when 不能同时使用 all 与 any",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 条件\n    type: mkdir\n    path: C:/demo\n    when:\n      all:\n        - path: C:/a\n        - variable: NOPE\n          equals: x\n",
            "步骤「条件」的 when.variable 引用了未定义的变量：NOPE",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 重试\n    type: mkdir\n    path: C:/demo\n    retries: -1\n",
            "步骤「重试」的 retries 必须是非负整数",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 重试\n    type: mkdir\n    path: C:/demo\n    retryDelay: 很久\n",
            "步骤「重试」的 retryDelay 必须是数字（秒）",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 请求\n    type: http\n    url: ftp://example.com/api\n",
            "步骤「请求」的 url 必须是 http/https 地址",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 请求\n    type: http\n    url: https://example.com/api\n    method: FETCH\n",
            "步骤「请求」的 method 只能是",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 请求\n    type: http\n    url: https://example.com/api\n    headers: a\n",
            "步骤「请求」的 headers 必须是键值映射",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 请求\n    type: http\n    url: https://example.com/api\n    expect: abc\n",
            "步骤「请求」的 expect 必须是状态码",
        ),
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
}

#[test]
fn plans_flow_with_conditions_and_elevation() {
    let directory = temp_dir("flow-plan");
    let base = directory.display().to_string().replace('\\', "/");
    fs::write(directory.join("marker.txt"), "ok").unwrap();

    let content = format!(
        "schema: 1
name: 预览流程
variables:
  base: \"{base}\"
  mode: \"on\"
steps:
  - name: 创建目录
    type: mkdir
    path: ${{base}}/out
  - name: 条件命中
    type: mkdir
    path: ${{base}}/hit
    when:
      path: ${{base}}/marker.txt
  - name: 条件跳过
    type: mkdir
    path: ${{base}}/skip
    when:
      path: ${{base}}/missing.txt
  - name: 变量跳过
    type: mkdir
    path: ${{base}}/var-skip
    when:
      variable: mode
      equals: \"off\"
  - name: 系统 PATH
    type: path
    action: add
    path: ${{base}}/bin
    scope: system
  - name: 执行命令
    type: run
    command: node
    args: [--version]
    retries: 2
"
    );
    let config = flow::parse(&content, "plan", None, false);
    assert!(!config.has_errors(), "{:?}", config.issues);

    let plan = flow::plan(&config);
    assert_eq!(plan.steps.len(), 6);
    assert_eq!(plan.steps[1].status, PlanStatus::Run);
    assert_eq!(plan.steps[2].status, PlanStatus::Skip);
    assert_eq!(plan.steps[3].status, PlanStatus::Skip);
    assert!(plan.needs_elevation, "系统级 PATH 应标记需要提权");
    assert!(
        plan.commands.iter().any(|item| item == "node --version"),
        "应列出将要执行的命令：{:?}",
        plan.commands
    );

    let preview = plan.preview_text();
    assert!(preview.contains("[跳过] 条件跳过"), "{preview}");
    assert!(preview.contains("node --version"), "{preview}");
    assert!(preview.contains("UAC"), "{preview}");
    assert!(!directory.join("out").exists(), "预览不应产生副作用");
}

#[tokio::test]
async fn runs_flow_with_conditions_and_skips() {
    let directory = temp_dir("flow-when");
    let base = directory.display().to_string().replace('\\', "/");

    let content = format!(
        "schema: 1
name: 条件流程
variables:
  base: \"{base}\"
  mode: \"on\"
steps:
  - name: 创建标记
    type: mkdir
    path: ${{base}}/marker
  - name: 条件执行
    type: mkdir
    path: ${{base}}/made
    when:
      path: ${{base}}/marker
  - name: 条件跳过
    type: mkdir
    path: ${{base}}/skipped
    when:
      path: ${{base}}/nothing
  - name: 变量命中
    type: mkdir
    path: ${{base}}/var-hit
    when:
      variable: mode
      equals: \"on\"
  - name: 变量不等
    type: mkdir
    path: ${{base}}/var-skip
    when:
      variable: mode
      notEquals: \"on\"
"
    );
    let config = flow::parse(&content, "when", None, false);
    assert!(!config.has_errors(), "{:?}", config.issues);

    let downloads = DownloadClient::new().expect("初始化下载客户端失败");
    let engine = FlowEngine::new(&downloads, &[]);
    let queue = TaskQueue::new(None);
    let (status, snapshot) = queue
        .run("flow-when", "条件流程", |context| async move {
            engine.run(&config, &context).await
        })
        .await;

    let logs: Vec<&str> = snapshot
        .logs
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(status, TaskStatus::Succeeded, "{logs:?}");
    assert!(directory.join("made").is_dir(), "条件满足的步骤应执行");
    assert!(directory.join("var-hit").is_dir(), "变量条件满足应执行");
    assert!(!directory.join("skipped").exists(), "条件不满足不应创建");
    assert!(!directory.join("var-skip").exists(), "变量不相等不应创建");
    assert!(
        logs.iter()
            .any(|message| message.contains("跳过步骤「条件跳过」")),
        "{logs:?}"
    );
    assert!(
        logs.iter()
            .any(|message| message.contains("跳过步骤「变量不等」")),
        "{logs:?}"
    );
}

#[tokio::test]
async fn combines_conditions_with_all_and_any() {
    let directory = temp_dir("flow-combo");
    let base = directory.display().to_string().replace('\\', "/");
    fs::write(directory.join("marker.txt"), "ok").unwrap();

    let content = format!(
        "schema: 1
name: 组合条件流程
variables:
  base: \"{base}\"
  mode: \"on\"
steps:
  - name: 创建标记
    type: mkdir
    path: ${{base}}/out
  - name: 全部满足
    type: mkdir
    path: ${{base}}/all-hit
    when:
      all:
        - path: ${{base}}/marker.txt
        - variable: mode
          equals: \"on\"
  - name: 全部不满足
    type: mkdir
    path: ${{base}}/all-skip
    when:
      all:
        - path: ${{base}}/marker.txt
        - path: ${{base}}/missing.txt
  - name: 任一满足
    type: mkdir
    path: ${{base}}/any-hit
    when:
      any:
        - path: ${{base}}/missing.txt
        - variable: mode
          equals: \"on\"
  - name: 任一都不满足
    type: mkdir
    path: ${{base}}/any-skip
    when:
      any:
        - path: ${{base}}/missing.txt
        - variable: mode
          equals: \"off\"
  - name: 嵌套组合
    type: mkdir
    path: ${{base}}/nested
    when:
      any:
        - all:
            - variable: mode
              equals: \"on\"
            - path: ${{base}}/missing.txt
        - path: ${{base}}/marker.txt
"
    );
    let config = flow::parse(&content, "combo", None, false);
    assert!(!config.has_errors(), "{:?}", config.issues);

    let plan = flow::plan(&config);
    assert_eq!(plan.steps[1].status, PlanStatus::Run, "全部满足应执行");
    assert_eq!(plan.steps[2].status, PlanStatus::Skip, "全部不满足应跳过");
    assert_eq!(plan.steps[3].status, PlanStatus::Run, "任一满足应执行");
    assert_eq!(plan.steps[4].status, PlanStatus::Skip, "任一都不满足应跳过");
    assert_eq!(plan.steps[5].status, PlanStatus::Run, "嵌套组合应执行");
    assert!(
        plan.steps[1].note.contains(" 且 "),
        "条件描述应包含逻辑与：{}",
        plan.steps[1].note
    );
    assert!(
        plan.steps[3].note.contains(" 或 "),
        "条件描述应包含逻辑或：{}",
        plan.steps[3].note
    );

    let downloads = DownloadClient::new().expect("初始化下载客户端失败");
    let engine = FlowEngine::new(&downloads, &[]);
    let queue = TaskQueue::new(None);
    let (status, snapshot) = queue
        .run("flow-combo", "组合条件流程", |context| async move {
            engine.run(&config, &context).await
        })
        .await;

    let logs: Vec<&str> = snapshot
        .logs
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(status, TaskStatus::Succeeded, "{logs:?}");
    assert!(directory.join("all-hit").is_dir(), "组合条件全部满足应执行");
    assert!(directory.join("any-hit").is_dir(), "任一条件满足应执行");
    assert!(directory.join("nested").is_dir(), "嵌套组合应执行");
    assert!(
        !directory.join("all-skip").exists(),
        "全部条件判断应跳过部分不满足的步骤"
    );
    assert!(
        !directory.join("any-skip").exists(),
        "任一条件都不满足应跳过"
    );
    assert!(
        logs.iter()
            .any(|message| message.contains("跳过步骤「全部不满足」")),
        "{logs:?}"
    );
    assert!(
        logs.iter()
            .any(|message| message.contains("跳过步骤「任一都不满足」")),
        "{logs:?}"
    );
}

#[tokio::test]
async fn retries_failing_step_before_giving_up() {
    let directory = temp_dir("flow-retry");
    let base = directory.display().to_string().replace('\\', "/");
    let content = format!(
        "schema: 1
name: 重试流程
variables:
  base: \"{base}\"
steps:
  - name: 复制缺失文件
    type: copy
    from: ${{base}}/missing.txt
    to: ${{base}}/out.txt
    retries: 1
    retryDelay: 0.01
"
    );
    let config = flow::parse(&content, "retry", None, false);
    assert!(!config.has_errors(), "{:?}", config.issues);

    let downloads = DownloadClient::new().expect("初始化下载客户端失败");
    let engine = FlowEngine::new(&downloads, &[]);
    let queue = TaskQueue::new(None);
    let (status, snapshot) = queue
        .run("flow-retry", "重试流程", |context| async move {
            engine.run(&config, &context).await
        })
        .await;

    let logs: Vec<&str> = snapshot
        .logs
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(status, TaskStatus::Failed, "{logs:?}");
    assert!(
        logs.iter().any(|message| message.contains("第 1 次重试")),
        "应记录重试：{logs:?}"
    );
    assert!(
        logs.iter()
            .any(|message| message.contains("步骤「复制缺失文件」失败")),
        "{logs:?}"
    );
}

#[tokio::test]
async fn runs_http_step_against_local_server() {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("绑定本地端口失败");
    let address = listener.local_addr().expect("读取本地地址失败");
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(
                b"HTTP/1.1 201 Created\r\nContent-Length: 7\r\nConnection: close\r\n\r\ncreated",
            );
        }
    });

    let directory = temp_dir("flow-http");
    let base = directory.display().to_string().replace('\\', "/");
    let content = format!(
        "schema: 1
name: HTTP 流程
variables:
  base: \"{base}\"
steps:
  - name: 提交请求
    type: http
    url: http://{address}/api
    method: POST
    headers:
      X-Demo: flow
    body: hello
    expect: 201
    dest: ${{base}}/response.txt
"
    );
    let config = flow::parse(&content, "http", None, false);
    assert!(!config.has_errors(), "{:?}", config.issues);

    let downloads = DownloadClient::new().expect("初始化下载客户端失败");
    let engine = FlowEngine::new(&downloads, &[]);
    let queue = TaskQueue::new(None);
    let (status, snapshot) = queue
        .run("flow-http", "HTTP 流程", |context| async move {
            engine.run(&config, &context).await
        })
        .await;

    let logs: Vec<&str> = snapshot
        .logs
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(status, TaskStatus::Succeeded, "{logs:?}");
    let saved = fs::read_to_string(directory.join("response.txt")).unwrap();
    assert_eq!(saved, "created");
    assert!(
        logs.iter().any(|message| message.contains("201")),
        "{logs:?}"
    );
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

#[test]
fn validates_not_condition_and_input_definitions() {
    let cases: Vec<(&str, &str)> = vec![
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 取反\n    type: mkdir\n    path: C:/demo\n    when:\n      not: hello\n",
            "when.not 必须是键值映射",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 取反\n    type: mkdir\n    path: C:/demo\n    when:\n      path: C:/a\n      not:\n        path: C:/b\n",
            "when 不能与 not 组合同时使用",
        ),
        (
            "schema: 1\nname: 演示\nsteps:\n  - name: 取反\n    type: mkdir\n    path: C:/demo\n    when:\n      not:\n        all:\n          - path: C:/a\n      all:\n        - path: C:/b\n",
            "when 不能同时使用 not 与 all / any",
        ),
        (
            "schema: 1\nname: 演示\ninputs:\n  - name: 1bad\n    label: 错误\nsteps:\n  - name: 目录\n    type: mkdir\n    path: C:/demo\n",
            "输入变量名不合法",
        ),
        (
            "schema: 1\nname: 演示\ninputs:\n  - name: target\n    default: a\n  - name: target\n    default: b\nsteps:\n  - name: 目录\n    type: mkdir\n    path: C:/demo\n",
            "输入变量重复定义",
        ),
    ];
    for (content, expected) in cases {
        let config = flow::parse(content, "case", None, false);
        assert!(config.has_errors(), "应识别为校验失败：{expected}");
        let messages: Vec<&str> = config
            .issues
            .iter()
            .map(|issue| issue.message.as_str())
            .collect();
        assert!(
            messages.iter().any(|message| message.contains(expected)),
            "缺少期望错误文案：{expected}\n实际：{messages:?}"
        );
    }

    let config = flow::parse(
        "schema: 1\nname: 输入流程\ninputs:\n  - name: target\n    label: 目标目录\n    default: C:/default\n    required: true\nsteps:\n  - name: 创建\n    type: mkdir\n    path: ${target}\n    when:\n      not:\n        path: C:/skip\n",
        "input",
        None,
        false,
    );
    assert!(!config.has_errors(), "{:?}", config.issues);
    assert_eq!(config.inputs.len(), 1);
    assert_eq!(config.inputs[0].label, "目标目录");
    assert!(config.inputs[0].required);
    let plan = flow::plan_with_variables(&config, &[("target".into(), "C:/override".into())]);
    assert_eq!(plan.steps[0].status, PlanStatus::Run);
    assert!(
        plan.steps[0].summary.contains("C:/override"),
        "{}",
        plan.steps[0].summary
    );
    assert!(plan.steps[0].note.contains("非"), "{}", plan.steps[0].note);
}

#[tokio::test]
async fn runs_flow_with_interactive_inputs_and_not_condition() {
    let directory = temp_dir("flow-input");
    let base = directory.display().to_string().replace('\\', "/");
    let content = format!(
        "schema: 1
name: 输入流程
variables:
  base: \"{base}\"
inputs:
  - name: target
    label: 目标目录
    default: \"{base}/default\"
    required: true
steps:
  - name: 创建目标
    type: mkdir
    path: ${{target}}/made
  - name: 取反后跳过
    type: mkdir
    path: ${{base}}/not-skip
    when:
      not:
        path: ${{base}}
  - name: 取反后执行
    type: mkdir
    path: ${{base}}/not-run
    when:
      not:
        path: ${{base}}/missing-and-more.txt
"
    );
    let config = flow::parse(&content, "input", None, false);
    assert!(!config.has_errors(), "{:?}", config.issues);

    let downloads = DownloadClient::new().expect("初始化下载客户端失败");
    let engine = FlowEngine::new(&downloads, &[]);
    let queue = TaskQueue::new(None);
    let override_value = format!("{base}/override");
    let overrides = vec![("target".to_string(), override_value.clone())];
    let (status, snapshot) = queue
        .run("flow-input", "输入流程", move |context| async move {
            engine
                .run_with_variables(&config, &context, &overrides)
                .await
        })
        .await;
    assert_eq!(
        status,
        TaskStatus::Succeeded,
        "{:?}",
        snapshot
            .logs
            .iter()
            .map(|entry| entry.message.as_str())
            .collect::<Vec<_>>()
    );
    assert!(PathBuf::from(&override_value).join("made").is_dir());
    assert!(
        !PathBuf::from(format!("{base}/default"))
            .join("made")
            .exists()
    );
    assert!(!directory.join("not-skip").exists());
    assert!(directory.join("not-run").is_dir());
}
