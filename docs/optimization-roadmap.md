# 优化与扩展方向

> 记录时间：2026-12-17
> 适用版本：0.3.0（Rust + Slint）
> 本文档整理当前实现的机会点与优先级，作为后续迭代的输入。

功能闭环（检测 → 安装 → 卸载 → 扩展/附加组件 → 自定义流程）已经完整，剩余空间主要在**可靠性/安全**、**工程可维护性**和**产品化扩展**三条线上。

## 一、可靠性（最高优先级）

| 方向 | 现状 | 建议 |
| --- | --- | --- |
| 安装包完整性校验 | 已支持 `artifacts.*.sha256`（直接给出哈希）与 `artifacts.*.checksums`（读取 `SHASUMS256.txt` 等校验文件）；未配置时跳过校验 | 为更多工具补充校验配置；后续可接入版本 API 自带摘要（如 Go JSON、GitHub Release digest） |
| 断点续传与重试 | 下载保留同源 `.part`，通过 `Range`/206 续传；网络中断、超时或连接提前关闭时按 600ms / 1.2s / 2.4s 指数退避自动重试（最多 3 次），重试仍从断点继续 | 后续可把重试次数与退避做成设置项 |
| 镜像 failover | 首选用户选择的镜像，下载/校验失败后按设置页配置的回退顺序自动切换；未配置时按 YAML `mirrors` 顺序；每个镜像的成功/失败次数写入 `mirror_stats.json` 并在设置页展示失败率 | 后续可按失败率自动调整回退顺序 |
| 自定义镜像 | 已修正：`mirror_url` 现在会透传到安装编排，`custom` 不再回落到默认镜像；自定义镜像失败并回退到内置镜像时，任务日志会明确提示「自定义镜像不可用，已回退到 XX」 | 可在安装对话框中提前做自定义地址可达性探测 |
| 安装事务化 | 已实现：解压到 staging 后先备份旧版本目录，切换入口、PATH、环境变量任一步失败都会恢复旧版本、入口联接与版本记录；全部成功后才清理旧版本 | 补充非便携模式（installer / manager）的失败回滚策略 |
| 下载缓存复用 | 已实现：已存在缓存文件且配置了 SHA-256 时先校验，通过即跳过下载；未配置校验的工具仍重新下载 | 为更多工具补充校验配置，扩大缓存复用范围 |
| 结构化错误 | 已实现 `ErrorKind`（网络 / 证书 / 权限 / 磁盘满 / 未找到 / 完整性），任务失败时给出处理建议；任务中心支持「重试」与「换源重试」 | 继续增加「提权重试」与按错误类型自动推荐操作 |
| 落盘日志与崩溃捕获 | 已实现 `logs/app.log` 大小轮转（2 MB × 3 份）、任务日志落盘、panic hook 记录调用栈；设置页可打开日志目录 | 增加应用内日志查看与“一键打包反馈” |

## 二、正确性与体验

1. **“可升级”依赖静态 YAML**：`detection.rs` 用配置里的 `version.fallback` 比较版本；配置不随发版更新就永远显示“已是最新”。建议改为在线最新版本 + TTL 缓存，失败时回退静态值。
2. **版本列表无缓存**：每次打开安装对话框、切换镜像都会重新请求网络，且每次新建 `DownloadClient`。建议加内存/磁盘 TTL 缓存与预取。
3. **图标启动即下载**：启动时对未缓存工具批量发请求（当前 56 个）。建议延后到进入安装页或空闲时，或内嵌热门图标。
4. **工具列表搜索/筛选**：已实现。首页与安装页新增搜索栏（`components/search_bar.slint`），按名称、标识、描述与分类匹配；安装页支持「仅已安装」筛选与「按名称排序」，搜索时自动展开命中分类，无匹配时显示空状态提示。
5. **多版本并存与切换**：`prune_versions` 强制只保留一个版本；对 JDK / Node / Python 用户，多版本 + 切换 `current` 联接是刚需，也能顺带支持“回滚到上一版本”。
6. **环境体检**：已实现。`crates/dtc-core/src/health.rs` 检查 PATH 重复项与失效目录、受管目录中未被 `current` 引用的版本目录、断链/缺失的入口联接、残留的安装临时目录，以及指向不存在路径的用户环境变量；设置页「环境体检」展示结果，用户级问题可一键修复，系统级只报告不自动修改。

## 三、架构与工程

1. **拆分巨型文件**：已拆分。`crates/dtc-app/src/state.rs` 从约 95 KB 降到约 22 KB，仅保留类型、启动、回调绑定与公共骨架；其余逻辑拆入 `state/dialog.rs`（安装对话框）、`state/view.rs`（列表/设置模型）、`state/tasks.rs`（任务与重试）、`state/flows.rs`、`state/uninstall.rs`、`state/icons.rs`。Slint 侧 `app.slint` 从约 2100 行降到约 690 行，抽出了 `components/` 下的 `models`、`icons`、`widgets`、`tool_list`、`settings_page`、`install_dialog`、`task_center`、`confirm_dialog`。后续可继续把 `dialog.rs`（约 1200 行）中的表单刷新与确认/编排再拆一层。
2. **数据流改造**：当前是 `Inner + Mutex + 多个 refresh_*` 手工同步；可引入 `AppEvent` 枚举 + 单向数据流，把“业务结果 → UI 状态”的刷新收敛到一处。
3. **CI 与质量门禁**：已新增 `rustfmt.toml` 与 `.github/workflows/ci.yml`（Windows runner，`fmt --check` → `clippy -D warnings` → `test`），并修复了全仓库 clippy 告警、统一了格式。后续可再加 `cargo-deny` / `cargo-audit`，并让 `export.ps1` 在 tag 触发时自动产出 Release。
4. **测试韧性**：`toolchain_assets.rs` 硬编码内置工具数量（56），新增工具必须改测试；可改为遍历目录断言。版本解析建议使用录制的 HTML/JSON fixture 做离线快照测试。
5. **配置解析覆盖**：`sha256` / `checksums` 已支持，建议补充校验文件解析、缺字段报错的专项测试。

## 四、产品扩展

1. **CLI 子命令**：`dtc-core` 已是独立 crate，可暴露 `dtc install node`、`dtc detect --json`，供脚本/CI 复现环境，GUI 与 CLI 共用编排。
2. **环境快照导出/导入**：把已装工具、版本、镜像/软件源配置导出为 YAML，新机器一键复现（团队 profile）。
3. **应用自更新**：目前无更新检查；可读取版本清单 → 下载 → 校验 → 替换 exe。
4. **远程工具库/配置热更新**：56 个 YAML 随 exe 打包，加工具需发版；可做带签名/版本号的远程 registry，支持社区贡献。
5. **更多包管理器**：`manager` 模式只支持 rustup/npm，可扩展 winget/scoop/pnpm/uv/pipx，并识别接管已安装工具。
6. **流程能力**：`flow` 可加条件（if/exists）、dry-run 预览、HTTP 步骤、重试；安全上 `run` 步骤 + UAC 提权应在导入时展示命令清单并二次确认。
7. **平台化细节**：便携模式（exe 同级 data 目录）、PAC / `HTTP_PROXY` 代理（当前仅读 WinINET 静态代理）、国际化（Slint 硬编码中文）、无障碍（Cargo 特性已裁掉 `accessibility`）、托盘常驻。

## 五、建议顺序

1. 校验 + 镜像 failover + 断点续传（已落地；回退顺序、失败统计与自动重试已补齐，继续补工具校验配置）。
2. 下载缓存复用 + 便携安装失败回滚（已落地，继续覆盖 installer / manager 模式）。
3. 落盘日志与崩溃捕获、结构化错误（已落地，可继续做界面重试按钮与日志查看）。
4. 拆 `state.rs` / `app.slint` + 建 CI（已落地，可继续加 cargo-deny / Release 流程）。
5. 产品功能：搜索与筛选已完成；后续推进多版本切换、CLI、自更新等。
6. 环境体检（已落地）：PATH、版本目录、入口联接与环境变量检查，可继续扩展“提权重试”“按错误类型推荐修复”。

## 六、本次已落地的改动

- `crates/dtc-core/src/win/hash.rs`：新增 SHA-256 文件哈希与校验文件解析。
- `crates/dtc-core/src/win/download.rs`：`.part` 断点续传、`Range`/206 处理、失败保留断点、`.part.url` 防止跨地址误续传。
- `crates/dtc-core/src/models.rs` / `registry/parser.rs`：`artifacts.*.sha256` 与 `artifacts.*.checksums` 配置。
- `crates/dtc-core/src/install.rs`：
  - 下载后校验、镜像自动 failover、自定义镜像地址透传；
  - 缓存文件校验通过后直接复用，跳过重复下载；
  - 便携安装先备份旧版本，失败时回滚版本目录、`current` 联接、`current.txt`、PATH 与环境变量。
- `crates/dtc-core/src/logging.rs`：`logs/app.log` 轮转、任务日志落盘、崩溃记录。
- `crates/dtc-core/src/tasks.rs`：`ErrorKind` 分类与处理建议，任务失败时写入日志；同一任务 id 重试时替换旧记录。
- `crates/dtc-app/src/state.rs` / `dtc-ui/ui/app.slint`：任务中心支持失败任务重试、换源重试，并记住安装/流程/卸载的重试参数。
- `crates/dtc-app/src/main.rs`：日志初始化、panic hook、启动信息落盘。
- `crates/dtc-ui/ui/app.slint` / `dtc-app/src/state.rs`：设置页新增“日志目录”。
- `assets/toolchains/node.yaml`：为首个工具接入 `SHASUMS256.txt` 校验示例。
- `dtc-verify checksum <文件>`：运行时校验命令行。

## 七、本轮工程化改动（2026-12-17）

- **拆分 `state.rs`**：`crates/dtc-app/src/state.rs` 只保留类型定义、`App` 骨架、启动流程与回调绑定；安装对话框、列表模型、任务重试、流程、卸载、图标分别移入 `crates/dtc-app/src/state/{dialog,view,tasks,flows,uninstall,icons}.rs`，跨模块共享项通过 `pub(super)` 与父模块 glob 导入串联。
- **拆分 `app.slint`**：新增 `crates/dtc-ui/ui/components/`：
  - `models.slint`（Row 结构体）、`icons.slint`、`widgets.slint`（按钮/状态/侧栏项/设置容器）；
  - `tool_list.slint`（工具卡片与流程面板）、`settings_page.slint`；
  - `install_dialog.slint`（三步向导）、`task_center.slint`、`confirm_dialog.slint`。
  主文件只保留 `AppWindow` 的属性、回调与页面装配，对话框通过属性/回调双向绑定接入。
- **质量门禁**：新增 `rustfmt.toml`（edition 2024、max_width 100）与 `.github/workflows/ci.yml`（Windows：`fmt --check` → `clippy -D warnings` → `test`）。
- **clippy 清零**：修复 `redundant closure`、`collapsible_if`、`clamp` 用法、`filter().next_back()`、`slice::from_ref`、`match` 单分支等告警；全仓库执行 `cargo fmt` 统一格式。

## 八、路线图第 5 步：搜索与筛选（2026-12-17）

- **状态与模型**：`Inner` 新增 `search_text` / `installed_only` / `sort_by_name`；`build_rows` 统一做关键词匹配、已安装过滤与名称排序，搜索时自动展开全部命中分类；新增 `tool_matches`（名称 / 标识 / 描述 / 分类，忽略大小写）与 `tool_installed`（安装记录或检测到外部安装）。
- **界面**：新增 `crates/dtc-ui/ui/components/search_bar.slint`，首页与安装页顶部复用；安装页显示「仅已安装」筛选，首页保留原有空状态并在无匹配时改用搜索提示；安装页在搜索/筛选无结果时显示提示文案。
- **交互**：搜索框双向绑定，输入即刷新；「清除」按钮重置关键词；筛选与排序状态保存在内存中，检测刷新后仍然生效。
- **测试**：新增 `search_matches_name_description_and_category` 单元测试，覆盖名称、描述与分类匹配。

## 九、路线图第 6 步：环境体检（2026-12-17）

- **核心检查**：新增 `crates/dtc-core/src/health.rs`，`check()` 汇总四类问题：
  - PATH：用户范围与系统范围内重复的条目、展开变量后指向不存在路径的条目（含 `%VAR%` 展开，无法展开的跳过以免误报）；
  - 受管目录：用户级（`%LOCALAPPDATA%\DTCHelper\toolchains`）与系统级（`Program Files\DTCHelper\toolchains`）中未被 `current` 联接引用的版本目录、`.staging_*` / `.backup_*` 残留目录、空的工具目录；
  - 入口联接：断链（目标不存在）、缺失（`current.txt` 记录存在但联接不存在）、`current` 不是联接、指向工具目录之外；
  - 环境变量：用户环境变量中形如 `X:\...` 或 UNC 且展开后不存在的值（跳过 PATH 与分号分隔的列表）。
- **修复动作**：`HealthFix` 支持移除 PATH 条目、删除环境变量、删除受管目录内的目录、移除联接、按 `current.txt` 重建联接；只对用户级下发一键修复，系统级条目仅报告，避免静默提权。所有删除/重建动作校验目标位于受管工具链目录内。
- **界面**：设置页新增「环境体检」分组，显示问题摘要、级别色点与逐条修复按钮；应用启动时自动体检一次，也可手动「开始体检」，修复完成后自动重新扫描。
- **命令行**：`dtc-verify health` 以只读方式打印同样的检查结果，便于在无界面环境复现。
- **测试**：新增 5 项单元测试（PATH 重复/失效、孤儿版本目录与断链联接、缺失联接重建、空目录与残留临时目录、受管路径校验）；另修正 `system_layer` 中目录联接测试对 `..` 路径的断言（改为两侧取规范路径后比较）。

## 十、可靠性增强：自动重试与镜像回退（2026-12-17）

- **下载重试与退避**：`crates/dtc-core/src/win/download.rs` 新增 `download_with_retry`；网络中断、读超时、服务器提前关闭连接（已接收字节少于 `Content-Length` / `Content-Range`）按 600ms → 1.2s → 2.4s 指数退避重试，最多 3 次；每次重试都基于已落盘的 `.part` 续传，取消操作在退避等待期间也能立即生效。HTTP 状态错误、证书错误与磁盘错误不重试。
- **重试可见性**：安装编排传入重试回调，每次重试在任务日志写入「下载中断，第 N 次重试：原因」。
- **镜像回退顺序**：`Settings` 新增 `mirrorFallbackOrder`；`install.rs` 的 `mirror_candidates` 优先使用用户所选镜像，其余按用户顺序排列，未列出的镜像保持 YAML 顺序，配置为空时行为与之前一致。
- **镜像失败统计**：新增 `crates/dtc-core/src/mirror_stats.rs`，把每个镜像的成功/失败次数写入 `mirror_stats.json`（与 `settings.json` 分离，避免覆盖安装记录），提供失败率计算与设置页摘要；损坏文件按空统计处理。
- **自定义镜像提示**：自定义镜像失败并回退到内置镜像成功后，任务日志输出「自定义镜像不可用，已回退到 XX（地址）」；每次镜像失败同时记录累计失败率。
- **设置页**：新增「下载源」分组，可输入逗号分隔的回退顺序（回车或「保存」生效、「重置」清空），下方展示按尝试次数排序的镜像失败率摘要。
- **测试**：新增下载退避/可重试分类、镜像顺序排序、统计读写与损坏容错、回退顺序解析共 5 项测试；`cargo fmt`、`clippy -D warnings` 与全部测试通过。

