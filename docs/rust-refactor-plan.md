# dtcHelper Rust 重构计划

> 2026-12-15：Rust 版已接管维护与发布，Flutter 版冻结在 tag `flutter-legacy-final` 并从工作区移除。本文保留重构期间的原始记录，文中 `native/` 路径对应当时的工程位置，现已上移到仓库根目录（`crates/`、`Cargo.toml`、`export.ps1`）。

## 1. 背景与目标

现有实现为 Flutter Windows 桌面应用（`lib/` 约 8,789 行 Dart，56 个工具 YAML），发布目录 29.71 MB，冷启动到窗口出现约 1.6 s，其中 `flutter_windows.dll` 占 20.34 MB、`data/app.so` 占 7.19 MB。体积与启动时间由 Flutter engine 决定，本地 IO 优化收益在噪声内。

用 Rust 重写并替换 UI 框架，目标：

| 指标 | 现状 | 目标 |
| --- | --- | --- |
| 安装目录体积 | 29.71 MB | 不作约束，仅记录实测值（原定 ≤ 10 MB，已取消） |
| 冷启动到窗口出现 | ~1.6 s | < 400 ms |
| 常驻内存 | Flutter engine 主导 | < 60 MB |
| 功能 | 56 工具全量 | 全量对齐，不裁剪 |

非目标（明确不做）：

- 不改 `assets/toolchains/*.yaml` 格式与字段语义，现有 56 个配置文件零改动复用。
- 不改 `%APPDATA%\dtcHelper` 数据格式，`settings.json` 与 Flutter 版双向兼容。
- 不改变安装/卸载/提权的行为语义（用户级免管理员、系统级走 UAC、单版本共存策略不变）。
- 重构期间不删除 Flutter 代码，直到 Rust 版本通过 M6。

## 2. 选型结论

| 项 | 结论 |
| --- | --- |
| GUI 框架 | **Slint 1.19**（原生渲染，内置 fluent 风格）；M0 验证不通过时回退 **Dioxus 0.7**（WebView2） |
| 中文文字 | Slint 自动加载系统字体，`default-font-family: "Microsoft YaHei UI"`，避免方框 |
| 中文输入 | Slint 经 winit 的 `Ime` / preedit 事件支持组合输入，M0 用微软拼音与搜狗实机验收 |
| 并发模型 | tokio 单 runtime 承载下载、进程、HTTP；UI 线程只渲染与收事件 |
| 语言版本 | Rust stable（本机 1.100.1），edition 2024 |

选择 Slint 的理由：原生渲染、无 WebView2 运行时依赖，可同时满足体积与启动目标，内置 fluent 风格可替代 `fluent_ui`。Dioxus 的 IME 由 Chromium 承载、最成熟，但依赖 WebView2，启动多 300–500 ms、内存更高，作为回退而非首选。

分层的关键约束：**`dtc-core` 不引用任何 UI 类型**。若 M0 判定 Slint 不达标，只需重写 `dtc-ui`，领域层零返工。

## 3. 工程结构

```
dtchelper/
├─ lib/                      # 现有 Flutter 版本，冻结为对照基线
├─ assets/toolchains/*.yaml  # 唯一来源，Rust 构建期复制，不另存副本
└─ native/
   ├─ Cargo.toml             # workspace（edition 2024）
   ├─ crates/
   │  ├─ dtc-core/           # 领域层，零 UI 依赖，可单独编 CLI
   │  │  └─ src/{models,registry,detection,version,install,uninstall,flow,tasks,win}
   │  ├─ dtc-ui/             # Slint 组件与视图模型
   │  │  └─ ui/{app,home,install,task_center,settings,dialogs}.slint
   │  └─ dtc-app/            # 可执行程序：窗口、托盘、单实例、提权入口
   └─ build.rs               # 复制 assets、嵌入图标与版本信息
```

## 4. 依赖替换映射

| 现有（Dart/Flutter） | 替换（Rust） | 说明 |
| --- | --- | --- |
| `fluent_ui` 4.18 | Slint 内置 `fluent` style + 主题 token | 去掉整套控件依赖 |
| `flutter_riverpod` | Slint 属性 + `VecModel` + 单一 AppState | UI 只读快照，写操作发命令 |
| `yaml` 3.1 | `serde_norway`（`serde_yaml` 已停维护） | 字段全部 `Option`，兼容单值/映射写法 |
| `dart:io HttpClient` | `reqwest` + native-tls（schannel） | 保留 `.part` 原子改名、代理跟随、证书错误中文提示 |
| `reg query` 读系统代理 | `winreg` 直读 WinINET | 去掉进程启动开销 |
| PowerShell 读写环境变量 | 直写 `HKCU\Environment` + `WM_SETTINGCHANGE` | 快一个量级，免解析输出 |
| PowerShell `Start-Process -Verb RunAs` | 自身 exe 提权重入（`ShellExecuteEx runas`）+ UTF-8 JSON 作业/结果文件 | 消除命令行转义与中文路径风险；保留 PowerShell 路径兜底 |
| `mklink /J` | `junction` crate | 不依赖 shell |
| `Process.start` + `taskkill /T` | `tokio::process` + Job Object（`KILL_ON_JOB_CLOSE`） | 超时杀整棵进程树，不再依赖管道回收 |
| 解压 | `zip` crate | Godot `.tpz` 同为 zip |
| `file_selector` | `rfd` | 原生文件对话框 |
| `flutter_svg` | Slint `Image` 的 svg feature | — |
| 日志 | `tracing` + 滚动文件 | 落在 `%APPDATA%\dtcHelper\logs` |

## 5. 模块迁移清单

| 模块 | 来源 | 行数 | 迁移要点 |
| --- | --- | --- | --- |
| 检测 | `lib/core/detection/tool_detector.dart` | 241 | 保留两阶段：文件系统定位即回调，随后并发 6 探测版本 |
| 版本 | `lib/core/installer/version_resolver.dart` | 747 | 6 类来源（json / listing / textRegex / githubRelease / jsonIndex / constant）+ 主版本与 `+build` 分段比较 |
| 安装 | `lib/core/installer/install_service.dart` | 781 | portable / portable-system / installer / manager 四路径做成可单测分支 |
| 卸载 | `lib/core/installer/uninstall_service.dart` | 490 | 注册表卸载项匹配、MSI 转 `/X{GUID} /qn`、rustup 特例 |
| 配置解析 | `lib/core/registry/tool_config_parser.dart`、`yaml_utils.dart` | 655 + 76 | 单值/映射兼容、模板变量、中文错误文案逐条对齐 |
| 流程引擎 | `lib/core/flow/flow_config.dart`、`flow_engine.dart` | 554 | 7 种步骤类型、内置变量表 |
| 任务 | `lib/core/tasks/task.dart`、`provider` | 117 + 105 | 取消令牌、800 行日志环形缓冲、120 ms 节流 |
| 附加能力 | `extension_installer` / `addon_installer` / `shortcut_manager` | 423 | 扩展 + locale 写入、附加组件下载解压、快捷方式 |
| UI | `lib/ui/widgets`、`lib/ui/pages` | 2,402 | 重写为 Slint 组件，交互契约按现有页面保持 |

## 6. 里程碑与出口标准

| 节点 | 内容 | 出口标准 |
| --- | --- | --- |
| **M0 框架验收** | 最小窗口：中文标题/正文、输入法组合输入、暗色跟随、600 行日志列表滚动、release 体积与冷启动实测 | 中文无方框、输入法可用、启动 ≤ 500 ms；不达标即切 Dioxus |
| **M1 骨架与解析** | workspace、模型、YAML 解析与校验 | 56/56 YAML 解析成功，错误文案与现版一致 |
| **M2 系统层** | 下载/解压/环境变量/注册表/Junction/进程/提权，编出 `dtc-core` CLI | CLI 在临时目录完成下载+解压+PATH 写入并回滚 |
| **M3 编排** | 检测、版本、安装、卸载、任务队列 | 与 Flutter 版同机检测结果逐条 diff 一致；`settings.json` 互读 |
| **M4 UI** | 首页、安装页、任务中心、设置、安装对话框、卸载确认 | 现有 `ui_smoke_test` 断言逐条复现（工具数 56、分组、状态文案） |
| **M5 流程与附加** | 流程引擎、扩展/locale、附加组件、快捷方式、镜像 env | 内置流程样例全部跑通，非法 YAML 报中文错误 |
| **M6 收尾** | 56 工具矩阵回归、体积/启动报告、打包、切换发布 | 冷启 < 400 ms、Flutter 版可随时回退（体积只记录，不设上限） |

## 7. 单一来源与兼容约束

- YAML：`assets/toolchains` 为唯一来源，`native/build.rs` 复制到产物旁；禁止在 `native/` 内另存副本。
- 数据目录：Rust 版读写同一个 `%APPDATA%\dtcHelper`，`settings.json` 字段保持一致（`installs` / `defaultScope` / `configureMirrorEnv` / `autoClearDownloadCache`）。
- 行为对照：同一台机器先跑 Flutter 版记录检测快照，再跑 Rust 版 diff，差异必须显式解释。
- Git：Rust 工程新增在 `native/`，不改动 `lib/`；切换发布前 Flutter 版本冻结为 tag。

## 8. 风险与对策

| 风险 | 对策 |
| --- | --- |
| Slint 中文输入法边缘行为（候选窗定位、粘贴） | M0 用微软拼音 + 搜狗实机验收；不通过切 Dioxus，成本仅限 `dtc-ui` |
| Slint 富文本/表格能力弱 | 日志用 `ListView` 单行自绘 + 级别着色；不做复杂表格 |
| 双份代码期 YAML 漂移 | 单一来源 + 构建期复制，禁止副本 |
| 提权重入被安全软件拦截 | 保留现有 PowerShell 提权脚本作为兜底，失败自动回退 |
| 二进制因 reqwest/tokio 变大 | `opt-level="z"` + LTO + strip + `panic=abort` 控制增长；不设体积上限 |
| 重构期无法交付 | Flutter 版本保持可发布，Rust 版本达到 M4 才接管发布 |

## 9. 验证策略

1. 把 `test/core_logic_test.dart`（479 行）的断言逐条翻成 Rust 单测，作为行为契约。
2. 解析快照测试：56 个 YAML 的字段树快照，防止解析退化。
3. 同机对照：Flutter 版与 Rust 版检测结果 diff。
4. 破坏性操作（真实安装、UAC、系统级写入）不进自动化流程；用临时目录 + 假安装包验证，最终由人工在真机确认。
5. 体积与启动：release 构建后统计产物目录大小，并按"进程启动 → 首帧"计时。

## 10. 执行约定

- 自动化验证只做只读检测与临时目录内的下载/解压，不写入本机 PATH、不执行提权安装。
- 真实安装、卸载、系统级写入由使用者手动执行确认。
- M0 阶段只新增 `native/` 与 `docs/`，不改动 Flutter 侧任何文件。

## 11. M0 实测记录

环境：Windows x86_64，Rust 1.100.1，Slint 1.19.1，release（`opt-level="z"` + LTO + strip + `panic=abort`）。

| 项 | 结果 |
| --- | --- |
| 可执行文件体积 | 7.36 MB（femtovg 版 7.39 MB） |
| 进程创建 → 窗口可见 | 30–32 ms（4 次，`.NET Process.Start` + `EnumWindows` 测量） |
| 窗口创建耗时（进程内） | 软件渲染 7–9 ms；femtovg 239 ms |
| 首帧（进程内） | 9–11 ms |

结论与决策：

- **渲染后端选用 `renderer-software`**。femtovg 的 GL 上下文初始化耗时约 230 ms，占启动时间绝大部分；软件渲染把窗口创建降到 10 ms 以内，同时避免远程桌面/虚拟机环境下 OpenGL 不可用的问题。
- 特性裁剪为 `["std", "backend-winit", "renderer-software", "compat-1-18"]`，去掉 software/femtovg 双后端与 accessibility，体积从 8.04 MB 降到 7.36 MB。
- 用 PowerShell `Start-Process` 测量会额外引入约 300 ms 的 ShellExecute 开销，后续体积/启动复测统一用 `.NET Process.Start` + `EnumWindows` 口径，避免误判。
- 待人工确认项：中文字形（无方框）、拼音输入法候选窗与上屏、600 行列表滚动流畅度。

## 12. 待确认项（当前按"是"执行）

1. Slint 优先、Dioxus 回退的选型路线。
2. Flutter 版本保留为可发布 tag 直到 M6。
3. 本机验证授权范围按第 10 节执行：仅只读检测与临时目录内的下载/解压，真实安装、卸载、系统级写入由人工执行。

## 13. 进度记录

**M0 完成**（人工确认通过）：中文显示无方框、拼音输入法候选窗与上屏正常、600 行日志滚动跟手。数据见第 11 节。

**M1 完成**：

| 文件 | 内容 |
| --- | --- |
| `native/crates/dtc-core/src/yaml.rs` | 等价于 `yaml_utils.dart`：标量当列表、空值按缺失、映射键序保留、`{key: {...}}` 注入 id |
| `native/crates/dtc-core/src/models.rs` | 全部模型与派生语义：类别、安装范围、版本来源、安装动作、扩展、附加组件、镜像、`default_mirror` 等 |
| `native/crates/dtc-core/src/registry/parser.rs` | 逐条对照 Dart 版的校验顺序与中文错误文案 |
| `native/crates/dtc-core/src/registry/mod.rs` | 内置目录加载、用户目录覆盖、按 `order` + `id` 排序、问题收集 |
| `native/crates/dtc-core/tests/toolchain_assets.rs` | 10 项测试，覆盖 56/56 配置解析、排序、单值兼容、镜像映射写法、遗留 `mirrorEnv`、各类错误文案 |

验证：`cargo test -p dtc-core` 10 项全部通过；`cargo check --workspace` 无警告。

**M2 完成**（Windows 适配层 + 验证命令行）：

| 文件 | 内容 |
| --- | --- |
| `win/paths.rs` | 数据目录约定（`%APPDATA%\dtcHelper`、`%LOCALAPPDATA%\dtcHelper`），与现版逐项一致 |
| `win/path_utils.rs` | 路径规范化/比较、PATH 拆分、URL 修剪、`%ENV%` 展开 |
| `win/process.rs` | tokio 子进程、逐行采集回调、超时 `taskkill /T /F`、UTF-8 → ANSI 代码页回退解码、隐藏控制台 |
| `win/download.rs` | reqwest + schannel、系统代理（注册表读取 + 绕行匹配）、进度、取消、`.part` 原子改名、证书错误中文提示并重试一次 |
| `win/archive.rs` | zip 解压（拒绝越界路径）、单根目录返回、目录内容整理、验证用打包 |
| `win/env.rs` | 注册表直读写（保留 `REG_EXPAND_SZ`）、`WM_SETTINGCHANGE` 广播、PATH 去重合并 |
| `win/junction.rs` | 目录联接创建、解析、删除 |
| `win/elevation.rs` | PowerShell `RunAs` + 结果文件（沿用现版方案，脚本以 UTF-8 BOM 落盘） |
| `bin/dtc-verify.rs` | 验证命令行：`paths` / `archive-roundtrip` / `junction` / `process` / `env` / `env-write-test` / `download` |

验证结果：

| 项 | 结果 |
| --- | --- |
| zip 生成 + 解压 + 单根目录 | 通过，11 ms |
| 目录联接创建、读取文件、解析目标、删除 | 通过 |
| 子进程输出采集（含 stderr、中文） | 通过 |
| 超时终止进程树 | 通过，2 s 超时实际 2.3 s 结束 |
| 用户/系统 PATH 读取与合并去重 | 通过，10 + 9 合并为 28 项 |
| 下载（nodejs.org index.json，341 KB） | 通过，1.57 s，`.part` 已清理 |
| `cargo test -p dtc-core` | 16 项通过（含 6 项系统层单测） |

实现说明与偏差：

- **提权仍走 PowerShell** `Start-Process -Verb RunAs` + 结果文件，未改为自身 exe 重入：UAC 交互本身耗时以秒计，PowerShell 开销可忽略，而自提权重入需手写 `SHELLEXECUTEINFO` 结构，风险高于收益。
- **超时终止使用 `taskkill /T /F`**，暂未引入 Job Object；两者对子进程树的可见行为一致，Job Object 留待需要强保证时再换。
- **输出解码增加 ANSI 代码页回退**：实测中文 Windows 下 `powershell.exe` 默认输出 GBK，仅按 UTF-8 解码会得到乱码，与现版 `decodeBytes` 的回退行为对齐。
- **环境变量写入保留原值类型**：原值为 `REG_EXPAND_SZ` 时继续写入可展开类型，比 .NET `SetEnvironmentVariable` 一律写 `REG_SZ` 更稳妥。
- 命令行默认不写环境变量；`env-write-test` 需显式执行，会写入并立即删除 `DTC_HELPER_VERIFY`。
- 测试环境注意：系统 `%TEMP%` 在沙箱下会被重定向，目录联接因此不可见，测试统一改用应用临时目录。

下一步 M3：检测、版本解析、安装与卸载编排，任务队列与日志事件。

**M3 完成**（检测、版本、安装、卸载、任务队列）：

| 文件 | 内容 |
| --- | --- |
| `detection.rs` | 两阶段检测：文件系统定位即回调，随后并发 6 探测版本；受管目录优先、PATH 扫描跳过 WindowsApps、`*` 通配符展开、8 s 超时 |
| `version.rs` | 版本比较（主版本段 + `+build` 段）与 6 类来源解析：json / listing / textRegex / githubRelease / jsonIndex / constant |
| `install.rs` | 安装编排：版本解析 → 安装包地址模板 → 下载 → portable / installer / manager 三条路径；staging 解压、版本目录、目录联接、current.txt、PATH 与环境变量、configFile、安装后校验 |
| `uninstall.rs` | 便携目录清理、注册表卸载项匹配（MSI 转 `/X{GUID} /qn`）、rustup 卸载、用户 PATH 与环境变量清理 |
| `settings.rs` | `settings.json` 读写（`installs` / `defaultScope` / `configureMirrorEnv` / `autoClearDownloadCache`），ISO 8601 时间戳，临时文件原子替换 |
| `tasks.rs` | 任务上下文：日志环形缓冲 800 条、进度、取消令牌、120 ms 节流推送 |
| `win/clock.rs` | 本地时间戳（日志展示） |

验证结果：

| 项 | 结果 |
| --- | --- |
| 全量检测（56 个工具） | 10/56 已安装，5.4 s（Flutter 版基线约 5 s） |
| 检测到的工具 | jdk / rust / dart / mingw / flutter / vscode / trae-cn / visualstudio / git / 7zip |
| 在线版本解析（node） | 26.15.0，1.2 s；历史版本 885 项 |
| 在线版本解析（mingw，githubRelease） | 16.2.0，0.4 s；历史版本 12 项 |
| 安装地址模板（`plan`） | 48 个模板地址 + 7 个依赖版本目录，0 失败 |
| settings.json 往返 | 通过，字段与现版一致 |
| 任务队列 | 日志采集、进度、取消均通过 |
| `cargo test -p dtc-core` | 21 项通过 |

范围说明：

- 按原计划，扩展与 locale、附加组件、桌面快捷方式、软件源写入属于 M5，本阶段只实现安装/卸载主链路；`install.rs`、`uninstall.rs` 中未包含这些步骤。
- 真实安装与卸载未在本机执行（会改动机器环境）。安装链路的无副作用部分（版本解析、地址模板、settings、任务队列）已全部验证；落盘、PATH 写入、UAC 与卸载留待真机手测。

下一步 M4：Slint 界面（首页、安装页、任务中心、设置）与任务事件对接。

**M4 完成**（界面与事件绑定）：

| 文件 | 内容 |
| --- | --- |
| `dtc-ui/ui/theme.slint` | 明暗色板（跟随系统）、强调色与语义色 |
| `dtc-ui/ui/app.slint` | 侧边栏（首页 / 工具链安装 / 设置）、两个工具列表页、设置页、底部任务栏、任务中心、安装对话框、卸载确认 |
| `dtc-app/src/state.rs` | 注册表与设置加载、两阶段检测回调、安装/卸载任务、任务事件推送、模型刷新、设置持久化 |
| `dtc-app/src/main.rs` | 运行时初始化、首帧计时、事件循环 |

界面实现要点：

- 工具列表用 `ListView` + 扁平模型（分组标题 + 双列卡片）虚拟化渲染，避免 56 张卡片一次性布局。
- 检测结果、任务快照都通过 `invoke_from_event_loop` 回到 UI 线程；任务事件沿用 120 ms 节流。
- 卡片按状态显示「安装 / 升级 / 重新安装」，运行中的任务在卡片内显示进度与「取消」。
- 首页仅展示 `settings.json` 中记录过的工具；无记录时显示空状态与「去安装」。

验证结果：

| 项 | 结果 |
| --- | --- |
| release 构建 | 成功 |
| 启动到窗口显示 | 13 ms |
| 常驻内存 | 31 MB |
| 可执行文件 | 9.93 MB（超过 8 MB 目标，M6 统一优化） |
| 全量检测接入 UI | 56 个工具，10 个已安装，状态与路径正确渲染 |
| `cargo test -p dtc-core` | 21 项通过，`cargo check --workspace` 无警告 |

本阶段未包含（按计划归入 M5）：

- 扩展与 locale、附加组件、桌面快捷方式、镜像环境变量写入。
- 安装对话框的历史版本列表（当前仅支持手动输入版本）、工具品牌图标（当前用状态标签替代）。
- 自定义流程页（YAML 流程引擎）。

待人工确认：界面视觉（明暗主题、卡片密度）、安装对话框与卸载确认的交互、任务中心日志可读性。

界面返工记录（首轮实机截图发现）：

- 页头行（标题 + 重新检测）被 `HorizontalLayout` 的默认拉伸撑成整列高度，按钮变成竖条；改为固定 `height: 32px` + `vertical-stretch: 0`。
- 底部任务栏的 1px 分隔线在无布局父级中默认垂直居中，横穿文字；改为绝对定位（`x/y/width/height`）并置于栏顶。
- 设置页四个分组会平分剩余高度；改为 `vertical-stretch: 0` 并使用 `ScrollView`。
- 空状态「去安装」按钮被横向拉满；改为居中布局内的定宽按钮。
- 窗口固定 680 高在低分辨率屏幕上会把底部栏挤出屏幕；改为按主屏尺寸收缩（上限 1000×680，用 `Window` 的 `window-width` / `window-height` 属性绑定）。

**M5 完成**（流程引擎与附加能力）：

| 文件 | 内容 |
| --- | --- |
| `crates/dtc-core/src/flow.rs` | 流程解析（7 类步骤、`schema: 1` 校验）、中文错误文案逐条对齐、内置 3 个样例、流程目录加载/导入/删除、步骤执行（download / extract / run / path / env / mkdir / copy / delete） |
| `crates/dtc-core/src/extensions.rs` | 扩展安装（`extensionArgs` 模板、`.cmd/.bat` 走 shell）、`localeFile` 语言写入（保留注释行、替换或追加） |
| `crates/dtc-core/src/addons.rs` | 附加组件下载→解压→按 `stripRoot` 复制到模板目标目录；脚本型组件用 PowerShell 流式日志 |
| `crates/dtc-core/src/shortcut.rs` | 开始菜单/桌面快捷方式创建与删除，安装与卸载共用同一套脚本 |
| `crates/dtc-core/src/install.rs` | `InstallRequest` 新增 `packageSource` / `extensions` / `addons` / `createDesktopShortcut`；安装后依次附加组件 → 扩展 → 软件源环境变量 → 快捷方式 |
| `crates/dtc-core/src/uninstall.rs` | 卸载时清理开始菜单与桌面快捷方式 |
| `crates/dtc-ui/ui/app.slint` | 侧边栏「自定义流程」页；安装对话框改为可滚动表单，新增软件源、附加内容、扩展、桌面快捷方式选项；对话框按窗口高度收缩 |
| `crates/dtc-app/src/state.rs` | 流程列表/详情/运行/导入（`rfd` 文件选择）/删除确认；安装对话框勾选状态回写与软件源默认值 |
| `crates/dtc-core/src/bin/verify.rs` | 新增 `flows`（校验内置样例与用户流程）、`flow <文件>`（执行流程） |
| `crates/dtc-core/tests/flow_layer.rs` | 5 项：内置样例、中文校验文案、locale 写入、目录加载/导入/删除、临时目录流程执行 |

验证结果：

| 项 | 结果 |
| --- | --- |
| `cargo test -p dtc-core --tests` | 26 项通过（5 单元 + 5 流程 + 6 系统层 + 10 配置解析） |
| 内置流程样例 | 3/3 校验通过（npm 镜像、VS Code 中文语言包、Node 便携安装） |
| 临时目录流程执行 | mkdir / copy / delete 全部按预期落盘，任务日志完整 |
| 非法 YAML | 13 类错误均返回对应中文文案（schema、类型、必填字段、变量、action、scope、args、timeout、url） |
| locale 写入 | 新建 `argv.json`、替换已有 `"locale"`、跳过注释行均通过 |
| `cargo check --workspace --all-targets` | 无警告 |
| release 构建 | 成功；启动到窗口 16 ms；可执行文件 10.73 MB（`rfd` 增加约 0.8 MB，M6 统一优化） |
| 界面截图 | 首页、工具链安装、自定义流程页渲染正常：流程列表显示 3 个内置样例、步数与「内置示例」标记，详情展示步骤名称与摘要 |

范围说明：

- 编辑器联动安装（安装主工具时顺带安装所选编辑器及其语言包）与 `requires` 依赖批量安装未纳入 M5，留待 M6 工具矩阵回归时统一处理；当前安装编辑器时对话框只展示语言包扩展。
- 按第 10 节验证约定，自动验证未执行内置样例的真实副作用（写入 `NPM_CONFIG_REGISTRY`、安装 VS Code 扩展），仅校验结构并在临时目录执行等价流程。
- 安装对话框的附加组件/扩展/软件源/桌面快捷方式交互，以及真实安装落盘、快捷方式与 UAC 流程仍需真机手测。

下一步 M6：56 工具矩阵回归、体积与启动优化（目标 < 8 MB、冷启 < 400 ms）、打包与发布切换。

**M6 完成**（工具矩阵、体积与发布）：

| 文件 | 内容 |
| --- | --- |
| `dtc-core/src/bin/verify.rs` | 新增 `matrix [工具 id] [--probe]`：结构引用校验（requires、扩展 languages、localeFile、安装包来源）、只读检测、并发 4 的在线版本解析、安装包地址 HEAD 可达性；GitHub 403 限流与网络不可达单列为环境因素，不计入失败 |
| `dtc-core/tests/tool_matrix.rs` | 5 项离线契约：requires 引用、扩展 languages 引用与 localeFile、编辑器只提供语言包、常见语言的编辑器候选、每个范围都有安装包来源 |
| `dtc-core/src/models.rs` | `ToolExtension::is_language_pack`、`install_extensions`、`editor_extensions_for`、`default_extension_ids` |
| `dtc-core/src/install.rs` | `InstallRequest` 新增 `editor` / `editor_extensions`，主工具安装完成后在该编辑器中装入语言扩展 |
| `dtc-core/src/win/download.rs` | 新增 `probe`（HEAD 返回状态码），`exists` 改为复用 |
| `dtc-app/src/state.rs` | 安装确认按「依赖 → 编辑器 → 主工具」生成步骤并顺序入队；对话框新增依赖、编辑器、编辑器扩展三块状态与回调 |
| `dtc-ui/ui/app.slint` | 安装对话框新增依赖勾选、编辑器下拉、编辑器扩展勾选 |
| `assets/toolchains/git.yaml` | 最新版改为按 `^v\d+\.\d+\.\d+\.windows\.1$` 过滤并取最大，修复 GitHub 发布 `.windows.2` 重生版时镜像地址 404 |
| `native/export.ps1` | 打包脚本：release 构建、收集 exe 与 56 个 YAML、输出 zip |
| `native/Cargo.toml` | 依赖特性裁剪：zip 仅 `deflate`、reqwest 关闭默认特性只留 `stream` + `native-tls`、regex 精简为 `std` + `perf` + `unicode-perl`（去掉 unicode 全量表，保留 `\d` 等 Perl 类） |

回归结果：

| 项 | 结果 |
| --- | --- |
| `dtc-verify matrix --probe`（首轮） | 56 个工具、0 处结构问题；48 个模板地址 + 7 个版本目录地址；36 个编辑器联动组合；56/56 版本解析成功；54 个安装包地址全部可达 |
| `dtc-verify matrix --probe`（末轮，GitHub 接口限流） | 结构 0 问题、检测 10/56（3.6 s）；55 成功（16 内置回退）+ 1 受限（dev-cpp，HTTP 403）；51 个地址 0 错误、3 个受 gh-proxy 网络波动影响 |
| `cargo test -p dtc-core --tests` | 31 项通过（原 26 + 新增 5） |
| `cargo check --workspace --all-targets` | 无警告 |
| release 体积 | 9.59 MB（10,732,032 → 10,052,096 字节，缩减 0.65 MB） |
| 冷启动到窗口可见 | 两轮：78/44/39/39 与 81/49/48 ms，中位 44–49 ms；进程内首帧 7–9 ms |
| 打包 | `dtcHelper-0.1.0-rust-win64.zip` 5.24 MB，解包 57 个文件 9.69 MB；包内程序可正常启动 |

矩阵回归发现的问题与修复：

- `git` 的最新版来源取 `/releases/latest`，遇到 `.windows.2` 重生版时得到 `2.56.1.windows.2`，地址模板再拼 `.windows.1` 变成重复后缀，npmmirror 实际只同步 `.windows.1`，两个范围均 404。改为复用版本列表接口、过滤 `.windows.1` 后取最大值，版本与地址恢复一致。
- 首轮探测中 docker 出现连接重置、复测通过，属网络波动；末轮 gh-proxy 的 ruby / godot / zed 三个地址不可达，同样归为网络因素，地址全部返回 200 的记录见首轮。
- 裁剪 `regex` 的 unicode 特性会让 `\d` 无法编译，`number_parts` 静默返回空、版本比较失效（单测 `compares_versions_with_build_segment` 暴露）。最终保留 `std` + `perf` + `unicode-perl`。


体积偏差说明：

- Slint 下限约 7.36 MB（M0 同特性实测）：`i-slint-backend-winit` 强制启用 `i-slint-core` 的 `svg` 与 `image-decoders`，生成的界面代码会引用内嵌 SVG 图标，尝试去掉这两个特性后编译失败，因此无法通过特性开关移除 resvg/usvg 与图片解码。
- 实测无效项：删除 `rfd` 仅省 7 KB（Windows 端本就用 windows-sys）；`/OPT:ICF`、`/OPT:REF` 无变化。
- 剩余可压缩项是 HTTP 栈（reqwest/hyper/native-tls，估 1.2–1.5 MB）与 `regex`（约 0.3–0.4 MB）。经确认本阶段不重写下载层；体积上限已取消，后续只记录实测值，不再作为验收条件。

发布说明：

- 按确认结果只产出 Rust 包，未打 Flutter tag、未改 README，`lib/` 保持不变，Flutter 版仍可构建回退。
- `native/export.ps1` 输出到 `%USERPROFILE%\Downloads`，包内为 `dtcHelper.exe` + `assets\toolchains\*.yaml`。

M6 待人工确认：依赖批量安装与编辑器联动安装的真实落盘（依赖先装、编辑器先装、语言包写入编辑器配置）尚未在真机执行；新增对话框交互（依赖勾选、编辑器下拉、编辑器扩展勾选）需实机检查。

## 14. UI 结构对齐（2026-12-15）

按"完全对齐 Flutter 版 UI（含品牌图标）"实施，目标是让 Slint 版的页面构成、信息层级与交互路径与 `lib/ui` 一致，而不是仅视觉近似。

结构对齐清单：

| 区域 | 对齐内容 |
| --- | --- |
| 侧边栏 | 仅「首页 / 工具链安装」，设置固定在底部；移除独立「自定义流程」页 |
| 首页 | 标题 + 重新检测；空状态（图标、文案、去安装）；仅展示 `settings.json` 记录过的工具 |
| 安装页 | 标题 + 重新检测、配置问题提示条、分类工具卡片；底部内嵌「自定义流程」折叠区（列表 + 详情 + 运行/导入/删除），折叠状态跨刷新保留 |
| 分类 | 标题行可点击折叠，首页与安装页各自记忆折叠状态 |
| 卡片 | 40×40 图标位（品牌 SVG，失败回退包裹图标）、名称、状态胶囊、版本与来源、可执行路径；底部主操作（安装/升级/重新安装）+ 目录/卸载图标按钮，运行中显示进度与取消 |
| 底部任务栏 | 46 px；运行中环形指示、队列点、空闲勾选；标题与消息、150 px 进度、任务计数、任务中心入口 |
| 任务中心 | 左侧「任务列表」+ 清理已完成图标，右侧标题/取消、消息、日志（倒序）；底部关闭 |
| 设置 | 四个分组；默认范围改为单选样式；缓存与本地目录行与 Flutter 版一致 |
| 安装对话框 | 三步向导（安装配置 / 镜像配置 / 扩展选项）+ 步骤指示器 + 上一步/下一步/开始安装 |

安装向导细节：

- 第一步：安装方式（多范围时单选，展示便携式/安装器/包管理器，同模式多范围追加范围名）、版本下拉（在线列表 + 手动刷新 + 加载态 + 数量/错误提示）、桌面快捷方式。
- 第二步：下载源（含「自定义镜像」与 URL 输入校验）、包管理器软件源（「不配置」+ 列表）。
- 第三步：依赖（勾选、版本下拉、错误提示、扩展勾选）、可选组件、编辑器（未安装提示、扩展勾选）、主工具扩展/语言包。
- 版本改为在线列表：打开对话框、切换下载源时异步调用 `VersionResolver::list_versions`；用代次 + 请求序号丢弃过期结果。选定版本同时透传 `download_url`，修复此前仅模板地址生效的问题。

品牌图标：

- `dtc-core::win::download` 新增 `get_bytes`；图标缓存在 `%APPDATA%\dtcHelper\icons\<toolId>.svg`。
- 启动与重新加载配置时，先读磁盘缓存，再按 4 并发拉取缺失图标；界面线程按工具 id 惰性解码 `slint::Image::load_from_svg_data`，失败回退内置包裹图标。

修改文件：

| 文件 | 内容 |
| --- | --- |
| `crates/dtc-ui/ui/app.slint` | 按 Flutter 结构重写页面、卡片、任务栏、任务中心；安装对话框改为向导；新增图标/按钮/单选/步骤指示组件 |
| `crates/dtc-ui/ui/theme.slint` | 新增强调浅色、悬停、输入背景等 token |
| `crates/dtc-app/src/state.rs` | 分类折叠、流程区并入列表、向导状态机、版本/依赖列表加载、图标下载与解码、任务栏计数 |
| `crates/dtc-core/src/win/download.rs` | 新增 `get_bytes` |
| `crates/dtc-core/src/win/paths.rs` | 新增 `icons_dir` 并纳入 `ensure` |

验证结果：

| 项 | 结果 |
| --- | --- |
| `cargo check --workspace --all-targets` | 通过，无警告 |
| Slint 编译 | 通过，无 binding loop 警告 |
| `cargo test -p dtc-core --tests` | 31 项全部通过（5 单元 + 5 流程 + 6 系统层 + 5 工具矩阵 + 10 配置解析） |
| release 构建 | 成功；`dtc-app.exe` 10,438,656 字节（9.96 MiB），仅记录，不设体积上限 |

待人工确认：

- GUI 运行与视觉（中文字形、卡片密度、折叠动画、步骤指示器、图标显示）未做自动化截图验证：本次仅完成编译、测试与构建，未在桌面启动程序。
- 在线版本列表、依赖版本下拉、自定义镜像校验、任务中心日志滚动需实机走查；真实安装/卸载与 UAC 仍按第 10 节约定由人工执行。









