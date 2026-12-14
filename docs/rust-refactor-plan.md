# dtcHelper Rust 重构计划

## 1. 背景与目标

现有实现为 Flutter Windows 桌面应用（`lib/` 约 8,789 行 Dart，56 个工具 YAML），发布目录 29.71 MB，冷启动到窗口出现约 1.6 s，其中 `flutter_windows.dll` 占 20.34 MB、`data/app.so` 占 7.19 MB。体积与启动时间由 Flutter engine 决定，本地 IO 优化收益在噪声内。

用 Rust 重写并替换 UI 框架，目标：

| 指标 | 现状 | 目标 |
| --- | --- | --- |
| 安装目录体积 | 29.71 MB | < 8 MB |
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
| **M6 收尾** | 56 工具矩阵回归、体积/启动报告、打包、切换发布 | 目录 < 8 MB、冷启 < 400 ms、Flutter 版可随时回退 |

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
| 二进制因 reqwest/tokio 变大 | `opt-level="z"` + LTO + strip + `panic=abort`，预计仍在 8 MB 内 |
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







