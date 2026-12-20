# dtcHelper

> [!WARNING]  
> 本项目可实现性较低，已停止维护。

Windows 桌面端的开发者工具链助手：检测本机环境，安装与升级语言 SDK、开发环境、编辑器和命令行工具，并通过 YAML 配置扩展新工具与自定义流程。

基于 Rust + Slint 构建（软件渲染，单文件可执行），安装、下载、命令执行统一在后台任务队列中完成，不阻塞界面。

> 原 Flutter 实现已弃用，冻结在 Git tag `flutter-legacy-final`，代码已从工作区移除。当前仓库只维护 Rust 版本。

## 功能

- **工具链检测**：扫描受管安装目录、常见安装路径与 PATH，读取版本并区分「已安装 / 可升级 / 未安装」；先展示定位结果，版本探测在后台补齐。
- **安装与升级**：支持用户级（免管理员）与系统级（UAC 提权）两种范围，可指定历史版本；同一工具只保留一个版本。安装向导按「安装配置 → 镜像配置 → 扩展选项」分步引导，无对应内容的步骤自动跳过。
- **后台任务**：下载（含进度显示、断点续传与系统代理识别）、解压、执行命令均在任务队列中运行，可实时查看日志，支持取消。
- **下载校验与容错**：支持 `sha256` 或 `SHASUMS256.txt` 一类校验文件，也会自动采用 GitHub Release / Go JSON 等版本 API 自带的 SHA-256 摘要；下载后校验失败会删除文件；下载或校验失败会自动切换镜像，剩余镜像按最近失败率（7 天半衰期时间衰减）优先尝试更稳定的镜像。重试次数（0–10）与基础退避（100–10000 毫秒）可在设置页调整。
- **缓存复用与失败回滚**：已下载文件校验通过时直接复用，重装不再重复下载；便携式安装会先备份旧版本，切换入口、PATH 或环境变量失败时自动恢复原版本与入口。
- **日志与错误建议**：启动、任务与崩溃信息写入 `%APPDATA%\DTCHelper\logs\`（2 MB 轮转，保留 3 份）；设置页可应用内查看最近日志，并一键把全部日志与诊断信息打包为 zip 反馈包。任务失败时按网络、证书、权限、磁盘、未找到等类型给出处理建议，并按错误类型自动推荐操作（如网络类推荐换源重试、权限类推荐提权重试、磁盘不足推荐清理下载缓存、未找到推荐环境体检），任务中心可直接执行对应操作。
- **环境体检**：检查 PATH 重复项与失效目录、受管目录中未被引用的版本目录、断链或缺失的入口联接、指向不存在路径的环境变量；用户级问题可在设置页一键修复（移除条目、删除目录、重建联接、删除变量），系统级只报告不自动修改。
- **多下载源与软件源**：每个工具内置 npmmirror、清华 TUNA、阿里云、goproxy.cn 等下载镜像，安装时可切换或填写自定义镜像（填写时会预先探测地址可达性），自定义镜像还可单独指定版本来源地址（按工具保存）；包管理器软件源（如 npm registry、pip index、GOPROXY）可单独选择或选择不配置。
- **YAML 工具配置**：内置 56 个工具链配置，支持在用户目录放置自定义 YAML 覆盖或新增工具，加载时做结构校验。
- **自定义流程**：导入 YAML 流程文件并执行下载、解压、命令、PATH、环境变量等步骤，流程同样做 Schema 校验；条件支持 `all` / `any` / `not` 嵌套，流程可通过 `inputs` 在运行前交互输入变量。
- **扩展与附加组件**：安装编辑器时可一并安装语言扩展（如 VS Code 中文语言包并静默设置 `locale`），安装 Godot 时可附带导出模板。
- **卸载**：仅对「本应用安装过」的工具提供卸载入口，按安装方式清理目录、PATH、环境变量或注册表卸载项。
- **桌面快捷方式**：桌面程序安装后可选择创建快捷方式。

## 内置工具链

| 类别 | 工具 |
| --- | --- |
| 语言运行时 | Node.js、Deno、Bun、Kotlin、Python、JDK、Go、Rust、Ruby、MinGW-w64、PHP、.NET SDK、Dart |
| 构建工具 | CMake、Ninja、Gradle、Apache Maven |
| 开发框架 | Flutter、Electron、React Native、Tauri、Spring Boot CLI |
| 数据库与中间件 | MariaDB、PostgreSQL、Redis、DBeaver |
| 游戏引擎 | Godot、Unity Hub、Cocos Creator |
| 移动与小程序 | Android Studio、微信开发者工具、HBuilderX |
| 编辑器与 IDE | Visual Studio Code、Sublime Text、IntelliJ IDEA、PyCharm、Zed、Neovim、Eclipse、Dev-C++、Visual Studio 2026、Visual Studio 2022 |
| AI Agent | TRAE CN、Claude Code、Codex CLI、Gemini CLI、GitHub Copilot CLI、OpenCode、Qwen Code、iFlow CLI、CodeBuddy Code |
| 效率工具 | Git、7-Zip、PowerShell 7、Terraform、Docker Desktop |

安装方式按工具配置为以下三类：

| 模式 | 说明 |
| --- | --- |
| `portable` | 解压官方压缩包到受管目录，通过 `current` 目录联接与 PATH 暴露命令（用户级不带管理员，系统级解压到 Program Files 并写入机器 PATH） |
| `installer` | 运行官方安装包静默安装（MSI 使用 `msiexec /qn`，可选 UAC 提权） |
| `manager` | 交由工具自身的包管理器处理（支持 npm、pnpm、uv、pipx、winget、scoop、rustup）；包管理器未安装时给出安装提示，失败时按管理器自身的卸载能力回滚 |

## 界面

- **首页**：只展示本应用安装过的工具链，显示状态、版本、路径，支持升级、重装、打开目录、卸载。
- **工具链安装**：展示全部内置与自定义工具，按分类折叠分组，页面下方可展开「自定义流程」区域，导入、运行、删除流程。
- **搜索与筛选**：首页与安装页顶部提供搜索框，可按名称、标识、描述或分类过滤；安装页另支持「仅已安装」筛选与「按名称排序」，搜索时自动展开命中的分类。
- **设置**：默认安装范围、默认软件源配置、工具链配置重载、下载缓存清理、下载重试次数/基础退避、镜像回退顺序与近期失败率、环境体检、应用内日志查看与反馈打包、本地目录入口（含日志目录）。
- **底部任务栏**：显示任务队列与实时日志。
- **任务中心**：查看任务列表与日志；失败或取消的任务可「重试」，安装类任务还可「换源重试」与「提权重试」（切换到系统级范围并通过 UAC 提权），推荐操作以主按钮与提示文案高亮；磁盘不足或未找到类失败可按建议一键清理缓存或运行环境体检。

工具卡片按窗口宽度自适应 1–4 列。

## 环境要求

- Windows 10 / 11（x64）
- Rust 1.85 及以上（MSVC 工具链）
- Visual Studio 2022 生成工具（MSVC 链接器）

## 构建

```powershell
# 调试运行
cargo run -p dtc-app

# 发布构建
cargo build --release -p dtc-app
```

发布产物：`target\release\dtc-app.exe`。

打包分发（编译 → 收集可执行文件与工具链配置 → 压缩到用户 Downloads）：

```powershell
powershell -ExecutionPolicy Bypass -File .\export.ps1
```

输出 `DTCHelper-<版本号>-win64.zip`，包内为 `DTCHelper.exe` 与 `assets\toolchains\*.yaml`。

## 测试与校验

```powershell
# 单元测试与集成测试
cargo test --workspace --tests

# 格式与静态检查（CI 同款，clippy 告警视为错误）
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings

# 运行时自检工具
cargo run -p dtc-core --bin dtc-verify -- all
cargo run -p dtc-core --bin dtc-verify -- detect node   # 检测指定工具
cargo run -p dtc-core --bin dtc-verify -- versions node # 解析最新版与历史版本
cargo run -p dtc-core --bin dtc-verify -- checksum .\\Cargo.toml # 计算文件 SHA-256
cargo run -p dtc-core --bin dtc-verify -- matrix        # 全量工具矩阵回归
cargo run -p dtc-core --bin dtc-verify -- health        # 环境体检（只读）
```

`dtc-verify` 其余命令：`paths`、`archive`、`archive-roundtrip`、`junction`、`process`、`env`、`env-write-test`、`download`、`checksum`、`settings`、`plan`、`task`、`flows`、`flow`、`health`。

CI（`.github/workflows/ci.yml`）在 Windows runner 上对 push 到 `main` 与所有 PR 执行 `fmt` → `clippy -D warnings` → `test`。

发布（`.github/workflows/release.yml`）：推送形如 `v0.3.4` 的标签时，在 Windows runner 上校验标签与 `Cargo.toml` 版本号一致，调用 `export.ps1` 打包，并创建 GitHub Release 上传 `DTCHelper-<版本号>-win64.zip`。例如：

```powershell
git tag v0.3.4
git push origin v0.3.4
```

每次更改项目后都应提交并推送代码。

测试文件：

- `crates/dtc-core/tests/toolchain_assets.rs`：内置 YAML 的解析、排序、兼容写法与校验配置解析（按目录文件数校验数量，不硬编码工具数）。
- `crates/dtc-core/tests/tool_matrix.rs`：依赖引用、编辑器联动与扩展筛选。
- `crates/dtc-core/tests/flow_layer.rs`：流程解析、校验与执行，扩展 `locale` 写入。
- `crates/dtc-core/tests/system_layer.rs`：路径规范化、压缩包处理、目录联接、软件源环境变量。
- `crates/dtc-core/tests/fixtures/`：版本解析与校验文件的离线录制样本，供单元测试做快照断言。

## 数据目录

| 路径 | 用途 |
| --- | --- |
| `%APPDATA%\DTCHelper\settings.json` | 设置、安装记录（`installs`） |
| `%APPDATA%\DTCHelper\flows\` | 自定义流程 YAML |
| `%APPDATA%\DTCHelper\toolchains\` | 用户自定义 / 覆盖的工具链 YAML |
| `%APPDATA%\DTCHelper\downloads\` | 下载缓存（未完成的 `.part` 会在下次同源下载时续传） |
| `%APPDATA%\DTCHelper\logs\` | 日志（`app.log`，超过 2 MB 轮转，保留 3 份） |
| `%APPDATA%\DTCHelper\icons\` | 工具图标缓存 |
| `%APPDATA%\DTCHelper\version_cache.json`、`version_list_cache.json` | 在线最新版本与安装对话框版本列表缓存（TTL 6 小时） |
| `%LOCALAPPDATA%\DTCHelper\toolchains\<toolId>\<version>` | 用户级受管安装的版本目录 |
| `%LOCALAPPDATA%\DTCHelper\toolchains\<toolId>\current` | 指向当前版本的目录联接，`current.txt` 记录版本号 |
| `%LOCALAPPDATA%\DTCHelper\temp\` | 临时文件 |

## 项目结构

```
Cargo.toml                      # workspace 与依赖版本
crates/
├── dtc-core/                   # 核心能力
│   ├── src/
│   │   ├── models.rs           # 工具定义、类别、安装范围与方式
│   │   ├── registry/           # 工具链注册表与 YAML 解析（内置 + 用户覆盖）
│   │   ├── detection.rs        # 工具定位与版本探测（两阶段）
│   │   ├── install.rs          # 安装编排、版本解析
│   │   ├── uninstall.rs        # 卸载
│   │   ├── flow.rs             # 自定义流程解析、校验与执行
│   │   ├── extensions.rs       # 扩展安装与 locale 写入
│   │   ├── addons.rs           # 附加组件下载与解压
│   │   ├── shortcut.rs         # 开始菜单 / 桌面快捷方式
│   │   ├── settings.rs         # settings.json 读写
│   │   ├── logging.rs          # 日志轮转与崩溃记录
│   │   ├── health.rs           # 环境体检（PATH、版本目录、入口联接、环境变量）
│   │   ├── tasks.rs            # 后台任务队列、日志与进度
│   │   ├── win/                # 下载、解压、环境变量、PATH、提权、进程、目录联接、主题
│   │   └── bin/verify.rs       # dtc-verify 自检工具
│   └── tests/                  # 集成测试
├── dtc-ui/                     # Slint 界面
│   ├── ui/app.slint            # 主窗口：侧栏、页面切换与对话框装配
│   ├── ui/theme.slint          # 主题色板
│   └── ui/components/          # 拆出的组件：图标、基础控件、工具列表、搜索栏、设置页、安装对话框、任务中心、确认框、日志查看、流程输入
└── dtc-app/                    # 应用入口、状态管理与视图绑定
    └── src/state.rs            # 状态骨架（类型、启动、回调绑定）
        src/state/              # dialog / flows / health / icons / logs / tasks / uninstall / versions / view 子模块
assets/toolchains/              # 内置工具链 YAML（唯一来源，打包时复制到 exe 旁）
export.ps1                      # 打包脚本
rustfmt.toml                    # 格式化配置
.github/workflows/ci.yml        # fmt + clippy + test 质量门禁
docs/                           # 设计与重构记录、优化路线
```

## 工具链 YAML 配置

内置配置位于 `assets/toolchains/`。要新增或覆盖工具，把同结构 YAML 放入 `%APPDATA%\DTCHelper\toolchains\`，然后在「设置 → 工具链配置 → 重新加载配置」生效。同 `id` 的用户配置会覆盖内置配置。

一个最小示例（节选）：

```yaml
schema: 1
id: node
order: 10
name: Node.js
description: JavaScript 运行时，附带 npm 包管理器
category: runtime   # runtime / buildTool / framework / database / gameEngine / mobile / editor / aiAgent / utility
icon: https://svgl.app/library/nodejs.svg
homepage: https://nodejs.org/

detect:
  executable: node.exe
  versionArgs: ["--version"]
  versionRegex: 'v?(\d+\.\d+\.\d+)'
  knownPaths:
    - '%ProgramFiles%\nodejs\node.exe'

version:
  fallback: '26.13.1'
  list:                    # 可安装的历史版本列表
    - type: json
      urls: ['{{mirror}}/index.json']
      root: list
      filters:
        - path: version
          matches: '^v\d+\.\d+\.\d+$'
      output: version
      stripPrefix: v
  sources:                 # 推荐 / 最新版本
    - type: json
      urls: ['{{mirror}}/index.json']
      root: list
      filters:
        - path: lts
          notEquals: false
      output: version
      stripPrefix: v
      order: max

artifacts:
  user:
    fileName: 'node-v{{version}}-win-x64.zip'
    url: '{{mirror}}/v{{version}}/{{fileName}}'
    checksums:
      url: '{{mirror}}/v{{version}}/SHASUMS256.txt'
  system:
    fileName: 'node-v{{version}}-x64.msi'
    url: '{{mirror}}/v{{version}}/{{fileName}}'
    checksums:
      url: '{{mirror}}/v{{version}}/SHASUMS256.txt'

install:
  user:
    mode: portable
  system:
    mode: installer
    executable: msiexec
    args: ['/i', '{{installer}}', '/qn', '/norestart', 'ADDLOCAL=ALL']

uninstall:
  displayName: 'Node.js'

packageSources:
  - id: npmmirror
    name: 'npmmirror 淘宝源'
    default: true
    env:
      NPM_CONFIG_REGISTRY: 'https://registry.npmmirror.com'
  - id: official
    name: 'npm 官方源'
    env:
      NPM_CONFIG_REGISTRY: 'https://registry.npmjs.org'

mirrors:
  - id: npmmirror
    name: 'npmmirror 淘宝源'
    baseUrl: 'https://npmmirror.com/mirrors/node'
  - id: official
    name: '官方源'
    baseUrl: 'https://nodejs.org/dist'

defaultMirror: npmmirror
```

### 配置要点

- **版本来源**支持 `json`、`listing`（HTML / JSON / XML 前缀匹配）、`textRegex`、`githubRelease`、`jsonIndex`、`constant`；可通过 `filters`、`stripPrefix` / `stripSuffix`、`order`（`max` / `min` / `first`）处理。
- **模板变量**：`{{version}}`、`{{mirror}}`、`{{fileName}}`、`{{installer}}`、`{{toolchain}}`；顶层 `variables` 可自定义变量，另内置 `{{os}}` / `{{arch}}`。
- **通配符**：`detect.executable`、`knownPaths`、`shortcut.target` 支持 `*`（如 Godot 的 `Godot_v*_win64.exe`）。
- **扩展**（`extensions`）：声明 id、展示名、是否默认勾选、适用的语言工具链 `languages` 以及生效后写入的 `locale` / `localeFile`。
- **附加组件**（`addons`）：声明名称、下载地址、目标目录，可在安装时勾选一并安装（如 Godot 导出模板）；支持 `sha256` 或 `checksums` 校验，校验失败会删除下载文件并跳过该组件。
- **镜像**：`mirrors` 可写成列表或 `id: {...}` 映射；仅配置单一官方源时不显示下载源选择。下载、校验失败或镜像不可用时自动尝试下一个镜像，剩余镜像按历史失败率排序，同分时按设置页配置的回退顺序或 YAML 顺序。
- **校验**（`artifacts.*`）：`sha256` 直接给出期望哈希（支持模板变量，不含模板时必须是 64 位十六进制）；`checksums.url` 指向 `SHASUMS256.txt` 一类校验文件，`checksums.file` 可指定文件名字模板（默认使用安装包文件名）。除 Node.js 外，Gradle、Terraform、Rust、CMake、PowerShell、Dart、IntelliJ IDEA、PyCharm、Kotlin 等已补充校验文件配置；版本 API 返回的摘要（GitHub Release `assets[].digest`、Go JSON `files[].sha256`、Flutter Release JSON 的 `archive` + `sha256`、PHP 元数据，以及带 `sha256` + 文件路径的 JSON）会自动按安装包文件名匹配使用。校验文件解析兼容 UTF-8 BOM、注释、CRLF、文件名含空格、GNU `*` 前缀与 BSD 格式；校验失败会删除下载文件并切换镜像；未配置时跳过校验。
- **断点续传**：下载中断或取消后保留 `.part` 与 `.part.url`，下次从同一地址续传；服务器不支持 `Range` 时自动从头下载。
- **缓存复用与下载重试**：`%APPDATA%\DTCHelper\downloads\` 中已存在同名校验通过的文件时直接复用；未配置 SHA-256（含版本 API 摘要）的工具不做缓存复用。设置页可调整下载重试次数与基础退避，安装、流程下载与附加组件共用同一重试策略。
- **失败回滚**：便携安装解压到临时目录并备份旧版本目录，安装成功后才会清理旧版本；任一步失败会恢复旧版本目录、`current` 联接、`current.txt`、PATH 与环境变量。`installer` / `manager` 模式会恢复 PATH、环境变量并清理本次残留；`installer` 可在 YAML 中声明 `backup: true` 或 `backupDir` 开启安装目录级备份恢复。包管理器卸载未配置 `args` / `script` 时按 `npm`、`pnpm`、`uv`、`pipx`、`winget`、`scoop` 的安装参数推断回退清理命令。
- **软件源**（`packageSources`）：每个软件源声明 `name`、是否默认（`default`）与 `env` 环境变量映射，安装时在「镜像配置」步骤选择其一或「不配置」。
- **包管理器切换**：安装对话框会把 `npm` / `pnpm` 与 `uv` / `pipx` 作为可选的包管理器列出；所选管理器会写入安装记录，卸载与失败回滚沿用同一管理器。
- **自定义镜像版本来源**：安装对话框选择自定义镜像后可填写独立的版本来源地址；该地址按工具保存到设置，版本列表与最新版本解析使用它，下载仍使用自定义镜像地址。
- **卸载**：`uninstall` 支持 `displayName`（注册表匹配）、`args`、`script`（自定义 PowerShell）与 `envKeys`；`manager` 模式下可用 `script` 或 `args`（作为包管理器卸载参数，支持 `{{version}}` / `{{mirror}}` 模板）清理安装。
- 支持标量代替单元素列表（如 `versionArgs: "--version"`、`urls:` 单条地址）。

## 自定义流程 YAML

流程文件放在 `%APPDATA%\DTCHelper\flows\`，或在「工具链安装 → 自定义流程」中导入。文件必须包含 `schema: 1`，加载时校验结构、步骤类型、必填字段、变量引用与条件/重试字段；导入时会先展示解析后的步骤、`run` 命令清单与系统级提权提示，确认后才复制。

```yaml
schema: 1
name: npm 镜像配置（示例）
description: 将 NPM_CONFIG_REGISTRY 指向 npmmirror，并验证 npm 当前源。
variables:
  npmRegistry: https://registry.npmmirror.com
steps:
  - name: 写入镜像环境变量
    type: env
    key: NPM_CONFIG_REGISTRY
    value: ${npmRegistry}
    scope: user
  - name: 验证 npm 源
    type: run
    command: npm
    args: [config, get, registry]
    allowFailure: true
```

### 步骤类型

| type | 必填字段 | 可选字段 |
| --- | --- | --- |
| `download` | `url`、`dest` | — |
| `http` | `url` | `method`（GET/POST/PUT/PATCH/DELETE/HEAD）、`headers`、`body`、`expect`（`200` 或 `200-299`，默认 2xx）、`timeout`（秒）、`dest`（保存响应体）、`allowFailure` |
| `extract` | `archive`、`dest` | — |
| `run` | `command` | `args`、`cwd`、`timeout`（秒）、`allowFailure` |
| `path` | `action`（add/remove）、`path` | `scope`（user/system） |
| `env` | `key` | `value`（省略表示删除）、`scope` |
| `mkdir` | `path` | — |
| `copy` | `from`、`to` | — |
| `delete` | `path` | — |

所有步骤通用可选字段：

- `when`：执行条件。叶子条件为 `path` + `exists`（默认 `true`）或 `variable` + `equals` / `notEquals`；`all`（且）、`any`（或）与 `not`（非，单个子条件映射）可嵌套组合，最多 4 层；条件不满足时跳过该步骤并写入任务日志。
- `inputs`：流程级交互输入定义。每项支持 `name`（必填，变量名）、`label`、`default`、`placeholder`、`required`；运行流程前会弹出输入表单（必填项为空会提示），值可继续用于预览与步骤模板。命令行可用 `dtc-verify flow <文件> --var 名称=值` 传入。
- `retries`（0–10）与 `retryDelay`（秒，默认 1）：失败后按 1×/2×/4× 指数退避重试，单次等待最长 30 秒。

```yaml
- name: 仅在本地 Node 环境写入镜像
  type: env
  key: NPM_CONFIG_REGISTRY
  value: https://registry.npmmirror.com
  when:
    all:
      - path: ${TOOLCHAINS}/node
      - any:
          - variable: mode
            equals: "local"
          - path: ${APPDATA}/npm
```

交互输入示例：

```yaml
schema: 1
name: 创建自定义目录
inputs:
  - name: target
    label: 目标目录
    default: D:/tools/demo
    placeholder: 输入目标目录
    required: true
steps:
  - name: 创建目录
    type: mkdir
    path: ${target}
    when:
      not:
        path: ${target}/skip
```

运行前会先弹出预览确认：预览解析变量、求值条件，标注「执行 / 跳过 / 异常」与需要 UAC 的步骤，并列出 `run` 命令，全程不产生副作用；命令行可用 `dtc-verify flow <文件> --dry-run` 查看同样的预览，`--var 名称=值` 可配合 `--dry-run` 或实际运行提供输入值。

### 内置变量

`APPDATA`、`LOCALAPPDATA`、`USERPROFILE`、`TEMP`、`APP_ROOT`、`TOOLCHAINS`、`DOWNLOADS`、`FLOWS`；使用 `${变量名}` 引用，可在 `variables` 中定义自定义变量并嵌套引用。

## 说明与限制

- 用户级安装无需管理员权限；系统级安装会弹出 UAC 提权窗口。请只在可信环境使用。
- 发布版可执行文件未签名，首次运行可能触发 SmartScreen 提示。
- 版本探测需要执行工具自身的 `--version` 等命令，个别工具（如部分 Electron / JVM 编辑器）首次探测可能稍慢；可在配置中关闭 `detect` 版本探测。
- 下载缓存默认保留，可在设置页查看占用并手动清理，或开启「任务结束后自动清除缓存」。
- 校验覆盖 Node.js、Gradle、Terraform、Rust、CMake、PowerShell、Dart、IntelliJ IDEA、PyCharm、Kotlin 的校验文件配置，以及 GitHub Release / Go JSON / PHP / Flutter 等版本 API 自带摘要；附加组件同样支持 `sha256` / `checksums` 校验。仍有部分工具上游未提供 SHA-256，未配置校验时只做 HTTP 层校验，不会阻止安装，也不会复用下载缓存。
- 失败回滚覆盖便携式安装的版本目录、入口联接、PATH 与环境变量；`installer` / `manager` 模式默认恢复环境并清理残留（可用 `backup` / `backupDir` 增加安装目录级备份）。扩展、附加组件或快捷方式在主体安装成功后失败时，主工具会保留。
- 遇到异常或崩溃时，可在「设置 → 本地目录 → 日志目录」找到 `app.log`，或使用「设置 → 日志与反馈 → 查看日志」在应用内查看最近日志，并「一键打包反馈」导出包含日志与诊断信息的 zip。
