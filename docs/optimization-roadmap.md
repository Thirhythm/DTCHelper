# 优化与扩展方向

> 记录时间：2026-12-17
> 适用版本：0.3.0（Rust + Slint）
> 本文档整理当前实现的机会点与优先级，作为后续迭代的输入。

功能闭环（检测 → 安装 → 卸载 → 扩展/附加组件 → 自定义流程）已经完整，剩余空间主要在**可靠性/安全**、**工程可维护性**和**产品化扩展**三条线上。

> 更新（2026-12-18）：前文各“已实现”条目中标注“后续可……”的遗留项已全部收尾，详见第二十三节；尚未开始的独立功能（多版本切换、CLI、环境快照、应用自更新、远程工具库、平台化细节）仍按原记录保留。

## 一、可靠性（最高优先级）

| 方向 | 现状 | 建议 |
| --- | --- | --- |
| 安装包完整性校验 | 已支持 `artifacts.*.sha256`（直接给出哈希）与 `artifacts.*.checksums`（读取 `SHASUMS256.txt` 等校验文件）；未配置时跳过校验 | 为更多工具补充校验配置；后续可接入版本 API 自带摘要（如 Go JSON、GitHub Release digest） |
| 断点续传与重试 | 下载保留同源 `.part`，通过 `Range`/206 续传；网络中断、超时或连接提前关闭时按 600ms / 1.2s / 2.4s 指数退避自动重试（最多 3 次），重试仍从断点继续 | 后续可把重试次数与退避做成设置项 |
| 镜像 failover | 首选用户选择的镜像，下载/校验失败后按失败率自动排列其余镜像（拉普拉斯平滑，同分按设置页回退顺序 / YAML 顺序）；每个镜像按地址记录成功/失败次数写入 `mirror_stats.json` 并在设置页展示失败率 | 可加入时间衰减窗口，避免历史失败长期影响排序 |
| 自定义镜像 | 已修正：`mirror_url` 现在会透传到安装编排，`custom` 不再回落到默认镜像；自定义镜像失败并回退到内置镜像时，任务日志会明确提示「自定义镜像不可用，已回退到 XX」；安装对话框输入或选择自定义镜像时异步探测版本源地址可达性并显示结果（不可达仅提示，不阻止安装） | 可支持为自定义镜像单独配置版本来源 |
| 安装事务化 | 已实现：便携模式解压到 staging 后先备份旧版本目录，切换入口、PATH、环境变量任一步失败都会恢复旧版本、入口联接与版本记录；installer / manager 模式安装前快照 PATH、相关环境变量与目录存在性，失败时恢复环境并清理本次残留，已有旧安装保留不卸载；UAC 取消等未产生副作用的失败不触发回滚 | 可按需扩展安装目录级备份与更多包管理器的清理脚本 |
| 下载缓存复用 | 已实现：已存在缓存文件且配置了 SHA-256 时先校验，通过即跳过下载；未配置校验的工具仍重新下载 | 为更多工具补充校验配置，扩大缓存复用范围 |
| 结构化错误 | 已实现 `ErrorKind`（网络 / 证书 / 权限 / 磁盘满 / 未找到 / 完整性），任务失败时给出处理建议；任务中心支持「重试」「换源重试」与「提权重试」，并按错误类型自动推荐操作（网络/证书/完整性 → 换源重试，权限 → 提权重试，不可用时回退重试） | 可继续按错误类型推荐环境体检修复、缓存清理等一键操作 |
| 落盘日志与崩溃捕获 | 已实现 `logs/app.log` 大小轮转（2 MB × 3 份）、任务日志落盘、panic hook 记录调用栈；设置页可打开日志目录 | 增加应用内日志查看与“一键打包反馈” |

## 二、正确性与体验

1. **“可升级”依赖静态 YAML**：已实现。`detection.rs` 优先使用在线最新版本比较；在线结果按工具 id + 镜像地址写入 `version_cache.json`（TTL 6 小时），过期或缺失时后台刷新，失败回退配置里的 `version.fallback`。
2. **版本列表缓存与预取**：已实现。`version_cache.rs` 新增 `VersionListCache`（内存 + `version_list_cache.json`，TTL 6 小时），按「工具 id + 镜像 id + 规范化镜像地址」保存版本与下载地址；打开安装对话框、切换镜像、加载依赖版本列表时优先命中缓存，手动刷新仍绕过缓存重新请求并覆盖；进入安装页后后台分批（每批 4 个）预取带版本列表工具的默认镜像列表，已有新鲜缓存或预取进行中时跳过；应用内共享同一个 `DownloadClient`。
3. **图标延迟加载**：已实现。启动时只读磁盘缓存，不再批量请求；检测完成后仅为已安装工具补齐图标，其余图标在进入安装页时按需分批（每批 4 个）下载并写回缓存，已排队或缓存的工具不重复请求。
4. **工具列表搜索/筛选**：已实现。首页与安装页新增搜索栏（`components/search_bar.slint`），按名称、标识、描述与分类匹配；安装页支持「仅已安装」筛选与「按名称排序」，搜索时自动展开命中分类，无匹配时显示空状态提示。
5. **多版本并存与切换**：`prune_versions` 强制只保留一个版本；对 JDK / Node / Python 用户，多版本 + 切换 `current` 联接是刚需，也能顺带支持“回滚到上一版本”。
6. **环境体检**：已实现。`crates/dtc-core/src/health.rs` 检查 PATH 重复项与失效目录、受管目录中未被 `current` 引用的版本目录、断链/缺失的入口联接、残留的安装临时目录，以及指向不存在路径的用户环境变量；设置页「环境体检」展示结果，用户级问题可一键修复，系统级只报告不自动修改。

## 三、架构与工程

1. **拆分巨型文件**：已拆分。`crates/dtc-app/src/state.rs` 从约 95 KB 降到约 22 KB，仅保留类型、启动、回调绑定与公共骨架；其余逻辑拆入 `state/dialog/`（安装对话框，按入口交互、表单刷新、版本加载、确认编排拆分）、`state/view.rs`（列表/设置模型）、`state/tasks.rs`（任务与重试）、`state/flows.rs`、`state/uninstall.rs`、`state/icons.rs`。Slint 侧 `app.slint` 从约 2100 行降到约 690 行，抽出了 `components/` 下的 `models`、`icons`、`widgets`、`tool_list`、`settings_page`、`install_dialog`、`task_center`、`confirm_dialog`。`dialog` 已按同类逻辑再拆一层，后续可继续收敛 `Inner + Mutex` 数据流。
2. **数据流改造**：已实现。新增 `crates/dtc-app/src/state/events.rs`，定义 `AppEvent` 枚举与 `Refresh` 区域位标记；后台业务结果（任务快照、检测结果、版本列表、镜像探测、体检、安装/卸载完成、最新版本、图标）统一经 `emit_event` 投递，界面状态变更统一经 `App::dispatch` 进入；`apply_event` 是唯一的状态归约入口，`refresh_ui` 按事件返回的刷新掩码集中调用各 `refresh_*`，其他模块不再手工组合刷新调用。
3. **CI 与质量门禁**：已新增 `rustfmt.toml` 与 `.github/workflows/ci.yml`（Windows runner，`fmt --check` → `clippy -D warnings` → `test`），并修复了全仓库 clippy 告警、统一了格式。后续可再加 `cargo-deny` / `cargo-audit`，并让 `export.ps1` 在 tag 触发时自动产出 Release。
4. **测试韧性**：已实现。`toolchain_assets.rs` 不再硬编码内置工具数量，改为统计 `assets/toolchains` 目录中的 YAML 文件并校验来源路径存在；`flow_layer.rs` 不再硬编码内置流程数量；新增 `crates/dtc-core/tests/fixtures/` 录制的 HTML/JSON/TOML 离线快照测试，覆盖 JSON、目录列表（含探测）、textRegex、GitHub Release、JSON Index 两级索引，以及缺失录制时回退 `version.fallback`。
5. **配置解析覆盖**：已实现。补充校验文件解析测试（GNU 两空格 / `*` 前缀、BSD、单哈希、注释与 CRLF、完整路径匹配）与 `artifacts.*.sha256` / `checksums` 字段解析及缺字段报错专项测试。

## 四、产品扩展

1. **CLI 子命令**：`dtc-core` 已是独立 crate，可暴露 `dtc install node`、`dtc detect --json`，供脚本/CI 复现环境，GUI 与 CLI 共用编排。
2. **环境快照导出/导入**：把已装工具、版本、镜像/软件源配置导出为 YAML，新机器一键复现（团队 profile）。
3. **应用自更新**：目前无更新检查；可读取版本清单 → 下载 → 校验 → 替换 exe。
4. **远程工具库/配置热更新**：56 个 YAML 随 exe 打包，加工具需发版；可做带签名/版本号的远程 registry，支持社区贡献。
5. **更多包管理器**：已支持 npm、pnpm、uv、pipx、winget、scoop 与 rustup；检测结果会标注「包管理器（npm）」等来源，可识别并直接接管已有外部安装。后续可把包管理器切换做成安装对话框中的可选安装方式。
6. **流程能力**：已实现。条件步骤（`when.path` + `exists`、`when.variable` + `equals` / `notEquals`）、dry-run 预览（`flow::plan` 与 `dtc-verify flow --dry-run`）、HTTP 步骤（`http`，GET/POST/PUT/PATCH/DELETE/HEAD）、步骤重试（`retries` / `retryDelay`）；导入时展示步骤、`run` 命令清单与 UAC 提权提示并二次确认，运行前同样先预览确认；条件支持 `all`（且）/ `any`（或）嵌套组合（见第二十二节）。后续可支持条件取反与流程变量交互输入。
7. **平台化细节**：便携模式（exe 同级 data 目录）、PAC / `HTTP_PROXY` 代理（当前仅读 WinINET 静态代理）、国际化（Slint 硬编码中文）、无障碍（Cargo 特性已裁掉 `accessibility`）、托盘常驻。

## 五、建议顺序

1. 校验 + 镜像 failover + 断点续传（已落地；回退顺序、失败统计与自动重试已补齐，继续补工具校验配置）。
2. 下载缓存复用 + 安装事务化回滚（已落地：便携模式目录级回滚，installer / manager 模式环境与残留回滚）。
3. 落盘日志与崩溃捕获、结构化错误（已落地：界面重试按钮、换源重试、提权重试与按错误类型推荐操作；日志查看待扩展）。
4. 拆 `state.rs` / `app.slint` + 建 CI（已落地，可继续加 cargo-deny / Release 流程）。
5. 产品功能：搜索与筛选已完成；后续推进多版本切换、CLI、自更新等。
6. 环境体检（已落地，已补齐提权重试与错误类型推荐）：PATH、版本目录、入口联接与环境变量检查，可继续扩展按错误类型推荐修复。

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

## 十一、安装事务化：installer / manager 模式失败回滚（2026-12-18）

- **安装前快照**：`crates/dtc-core/src/install.rs` 新增 `EnvSnapshot`（记录目标范围 PATH 与本次涉及的变量）、`DirectorySnapshot`（记录目录安装前是否存在，回滚只清理本次新建目录）；`detection.rs` 新增 `ToolDetector::installed_location` 做轻量安装前定位，不执行版本探测。
- **installer 模式**：安装程序失败或取消后恢复 PATH 与 `action.env` 变量；安装前不存在该工具时，复用卸载层新增的 `uninstall::cleanup_partial_install`（自定义脚本或注册表静默卸载项）清理残留，安装前已存在旧版本则保留现有安装不卸载。
- **manager / npm 模式**：失败时调用 npm 卸载脚本清理全局包、删除本次新建的 PATH 目录并恢复环境变量；安装前已存在旧版本时不执行卸载。
- **manager / rustup 模式**：
  - 用户级：尝试执行 `rustup self uninstall -y`，清理本次新建的 `~/.rustup`、`~/.cargo` 及其 `bin` 目录，恢复用户 PATH 与环境变量；
  - 系统级：通过单次提权脚本清理残留目录、执行 rustup 自卸载，并把 Machine `Path`、`RUSTUP_HOME`、`CARGO_HOME` 恢复到安装前快照；已存在的目录不删除。
- **副作用判定**：新增内部 `StepFailure` 区分“已执行但失败”与“未产生副作用即失败”（如取消 UAC、进程启动失败），后者不触发回滚，避免重复弹窗或误清理。
- **软件源环境变量**：`configure_package_source` 写入中途失败时恢复本次已修改的用户环境变量。
- **测试**：新增环境变量快照去重、目录快照只删除新建目录、系统级 rustup 回滚脚本内容（含保留已有目录与旧安装不清理）共 3 项单元测试；`cargo fmt --check`、`clippy -D warnings` 与全部测试通过。


## 十二、镜像策略完善（2026-12-18）

- **统计按镜像地址隔离**：`crates/dtc-core/src/mirror_stats.rs` 改为以规范化后的 `baseUrl` 作为统计键，记录 `id` / `name` / `baseUrl` 与成功/失败次数，避免不同工具的同名镜像（如多个 `official`）互相污染；旧版按 id 存放的 `mirror_stats.json` 仍可读取，设置页摘要附带主机名便于区分。
- **按失败率自动排序**：新增拉普拉斯平滑得分 `(failures + 1) / (attempts + 2)`（无记录为 0.5）；`install.rs` 的 `ordered_mirrors` 按得分升序排列剩余镜像，同分时按用户配置的回退顺序 / YAML 顺序；用户当前选择的镜像始终在首位。
- **自定义镜像可达性探测**：新增 `version::mirror_probe_url`，优先渲染版本来源中首个引用 `{{mirror}}` 的地址模板，无法渲染时退回基础地址；安装对话框输入自定义地址（450ms 防抖）或切换到自定义镜像时异步 HEAD 探测（服务器不支持 HEAD 时退回 GET），界面显示「检测中… / 地址可达（HTTP xxx）/ 地址不可用 / 无法连接」。探测结果仅作提示，不阻止继续安装，过期请求通过代次与请求序号丢弃。
- **测试**：新增统计按地址隔离与排序得分、旧格式兼容、按失败率重排回退镜像、自定义镜像探测地址模板渲染共 4 项测试；`cargo fmt --check`、`clippy -D warnings` 与全部测试通过。

## 十三、在线最新版本 + TTL 缓存（2026-12-18）

- **缓存模块**：新增 `crates/dtc-core/src/version_cache.rs`，`version_cache.json` 按「工具 id + 规范化镜像地址」保存 `version` / `downloadUrl` / `updatedAt`；默认 TTL 6 小时，命中新鲜缓存不再发起网络请求，过期后重新解析并覆盖；写入采用临时文件改名，文件损坏或缺字段按空缓存处理。解析失败不写缓存，由调用方回退静态 `version.fallback`。
- **检测判断**：`detection.rs` 新增 `detect_all_with_latest` / `detect_with_latest` 与 `apply_latest_versions`，可升级判断优先取在线最新版本，缺失时回退 `version.fallback`；在线版本更新后无需重新执行版本探测即可刷新已安装工具的“可升级”状态与提示文案。
- **安装编排**：`install.rs` 解析最新版本改为走 `resolve_cached`，与检测共用同一份缓存，缓存命中时连带复用直接下载地址（如 GitHub Release 资产地址）。
- **界面流程**：新增 `crates/dtc-app/src/state/versions.rs`；启动/重载时先用缓存中仍新鲜的版本参与检测，检测结束后仅对已安装且缓存缺失或过期的工具按每批 4 个并发刷新在线版本，逐个写回缓存并就地更新列表；安装完成后同样补一次刷新，卸载后沿用已有在线版本。刷新失败保持静态 fallback 显示。
- **测试**：新增缓存 TTL 过期与磁盘持久化、损坏文件容错与默认镜像映射、在线版本优先于静态 fallback、更新已检测结果共 4 项测试；`cargo fmt`、`clippy -D warnings` 与全部测试通过。

## 十四、安装对话框二层拆分（2026-12-18）

- **目录化**：`crates/dtc-app/src/state/dialog.rs`（约 1300 行）拆为 `state/dialog/`：
  - `mod.rs`（约 555 行）：对话框打开、步骤/镜像/包源切换、自定义镜像可达性探测、各选项勾选回调与共享辅助（版本标签、安装方式文案、镜像解析、URL 校验）；
  - `form.rs`（约 262 行）：`refresh_dialog` 表单同步、自定义探测结果局部刷新、依赖行展平与编辑器展示名；
  - `versions.rs`（约 135 行）：主工具与依赖版本列表的异步加载、请求序号防过期；
  - `confirm.rs`（约 384 行）：`confirm_install` 依赖 → 编辑器 → 主工具步骤编排、配置落盘与 `spawn_install_steps` 顺序执行。
- **可见性**：跨模块调用的方法改为 `pub(in crate::state)`，其余保留 `pub(super)`，外部调用方（`state.rs`、`state/tasks.rs`）无需改动。
- **校验**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace` 全部通过。

## 十五、错误处理增强（2026-12-18）

- **错误类型透传**：`crates/dtc-core/src/tasks.rs` 新增 `TaskSnapshot.error_kind`，任务失败时记录 `ErrorKind`（成功或取消为 `None`），供界面按类型推荐操作。
- **推荐动作**：新增 `RecommendedAction`（重试 / 换源重试 / 提权重试）与 `ErrorKind::recommended_action()`：网络、证书、完整性推荐换源重试，权限推荐提权重试，磁盘满、未找到、取消与其他推荐重试；应用层结合任务可用能力回退（无法换源或提权时退回重试，不可重试则无推荐）。推荐操作在任务中心以主按钮样式高亮，并在消息下方显示「建议：换源重试 / 提权重试」。
- **提权重试**：`crates/dtc-app/src/state/tasks.rs` 新增 `elevated_step`；仅当安装步骤为用户级、工具配置了系统级 `installer`（且具备系统级安装包或镜像覆盖）或 `rustup` 管理器时可用，切换为 `InstallScope::System` 并丢弃只对原范围有效的 `download_url`，由现有安装编排触发 UAC；便携式与 npm 全局安装不提供提权。`retry-task` 新增模式 `2` 对应提权重试。
- **界面**：`crates/dtc-ui/ui/components/task_center.slint` 与 `app.slint` 新增 `selected-task-can-elevate-retry`、`selected-task-recommended-action`、`selected-task-recommendation` 属性及「提权重试」按钮。
- **测试**：新增错误类型推荐映射、失败任务记录 `error_kind`、用户级步骤提权转换（node / rustup 支持，便携式与 npm 不支持，已系统级不再提供）与按错误类型/能力解析推荐动作共 4 项测试；`cargo fmt --check`、`clippy -D warnings` 与全部测试通过。

## 十六、版本列表缓存与预取（2026-12-18）

- **缓存模块**：`crates/dtc-core/src/version_cache.rs` 新增 `VersionListCache`，以「工具 id + 镜像 id + 规范化镜像基础地址」为键，将版本列表及 `downloadUrl` 写入 `version_list_cache.json`（默认 TTL 6 小时）；命中新鲜缓存不再请求网络，空列表不写入缓存，文件损坏或缺字段按空缓存处理，写入采用临时文件改名。新增 `list_versions_cached`（优先缓存，未命中后请求并写入）与 `list_versions_refresh`（绕过缓存强制刷新并覆盖）。
- **对话框加载**：`crates/dtc-app/src/state/dialog/versions.rs` 打开对话框、切换镜像与加载依赖版本列表时优先读取缓存，命中后立即展示；版本列表刷新按钮改为强制刷新，仍用请求序号与对话框代次丢弃过期结果。
- **预取**：`crates/dtc-app/src/state/versions.rs` 新增 `prefetch_version_lists`，进入安装页（侧边栏新增 `install-page-opened` 回调，首页「去安装」沿用 `open-install-page`）后为带版本列表且支持版本选择的工具按默认镜像分批（每批 4 个）预取，已有新鲜缓存或预取进行中时跳过。
- **共享下载客户端**：`App` 持有惰性初始化的 `Arc<DownloadClient>`，版本列表加载、自定义镜像探测、最新版本刷新、图标下载、流程与安装任务统一复用，不再每次新建连接池。
- **测试**：新增版本列表缓存 TTL 过期与磁盘持久化、损坏文件容错与按镜像隔离、缓存复用与强制刷新覆盖共 3 项测试；`cargo fmt --check`、`clippy -D warnings` 与全部测试通过。

## 十七、测试韧性增强（2026-12-18）

- **去掉数量硬编码**：`crates/dtc-core/tests/toolchain_assets.rs` 改为遍历 `assets/toolchains` 统计 `.yaml` / `.yml` 文件数并与注册表加载数量比对，同时校验每个工具的来源文件存在；`crates/dtc-core/tests/flow_layer.rs` 不再断言内置流程固定为 3 个，改为非空、包含预期示例并以下拉方式校验自定义流程数量。
- **离线版本解析快照**：`VersionResolver` 新增测试专用的 fixture 传输层（按完整 URL 命中录制文本，未命中视为请求失败），测试不发起任何网络请求；新增 `crates/dtc-core/tests/fixtures/versions/` 录制样本，覆盖：
  - Node.js `index.json`（LTS 过滤、stripPrefix、版本列表排序）与缺失录制回退 `version.fallback`；
  - Python 目录 HTML 列表与 `HEAD` 探测回退到存在安装包的版本；
  - Go JSON 稳定版本筛选；
  - Rust `channel-rust-stable.toml` textRegex 与 GitHub Releases 过滤（草稿/预发布/非语义化标签）；
  - Dev-C++ GitHub Release `latest` API 与 `downloadUrl` 模板渲染；
  - .NET JSON Index 两级索引（`releases-index` → `releases.json`）并跳过 EOL 渠道。
- **配置解析与校验覆盖**：
  - `win/hash.rs` 新增 `is_sha256` 与校验文件解析测试，使用 `tests/fixtures/hash/SHASUMS256.txt` 录制样本验证 GNU 两空格、`*` 前缀、BSD 格式、完整路径匹配与缺失文件，并覆盖注释、CRLF、纯哈希文件与非法输入；
  - `toolchain_assets.rs` 新增 `artifacts.user.sha256` / `checksums.url` / `checksums.file` 解析测试，以及 `checksums` 缺少 `url`、安装包缺少 `fileName`/`url` 的中文报错断言。
- **校验**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace --tests` 全部通过。

## 十八、AppEvent 单向数据流（2026-12-18）

- **事件与归约**：新增 `crates/dtc-app/src/state/events.rs`：
  - `AppEvent` 覆盖两类来源：后台业务结果（`TaskUpdated`、`ToolDetected`、`DetectionFinished`、`LatestVersion`、`IconLoaded`、`MainVersionsLoaded`、`DependencyVersionsLoaded`、`CustomProbeFinished`、`HealthFinished`、`ToolInstalled`、`ToolUninstalled`、`InstallStepFinished`、`InstallBatchFinished`）与界面意图（搜索/筛选/排序、折叠、任务选择与清理、设置保存、缓存清理、流程选择/提示、体检启动、对话框选择与确认等）；
  - `apply_event` 是唯一的状态归约入口，异步结果在此校验代次/请求序号并写入 `Inner`，返回 `Refresh` 位掩码；
  - `refresh_ui` 按 `Theme / Issues / Settings / Rows / Tasks / Flows / Health / Dialog / CustomProbe` 固定顺序刷新受影响区域；
  - 后台线程只通过 `App::emit`（内部 `slint::invoke_from_event_loop`）投递事件，界面线程回调直接 `App::dispatch`。
- **调用点收敛**：移除 `state.rs` 中的 `update_settings`、`refresh_all_sync`，`view.rs` 中的 `sync_columns`、`toggle_category`、`set_search_text`，`icons.rs` 中的 `insert_icon`，`versions.rs` 中的 `apply_latest_version`；所有 `slint::invoke_from_event_loop` 刷新与 `refresh_*` 直接调用都收敛到 `events.rs`。任务队列 sink、检测回调、版本/探测/图标/体检/安装/卸载/流程的后台任务改为产出事件；安装与卸载完成时的设置落盘和检测结果回写从后台线程移入归约，统一在界面线程生效。
- **测试**：新增 `Refresh` 掩码、列表状态事件（搜索/折叠/筛选/排序/列数无变化跳过）、体检事件（重复启动短路、结果回写）与任务事件（快照更新、清理已完成）共 4 项测试；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace` 全部通过。

## 十九、图标延迟加载（2026-12-18）

- **取消启动即下载**：`crates/dtc-app/src/state.rs` 启动与重载时只调用 `load_cached_icons` 读取磁盘缓存，不再为全部工具发起网络请求。
- **按范围加载**：`crates/dtc-app/src/state/icons.rs` 新增 `IconScope::Installed` 与 `IconScope::All`；检测完成后仅补齐已安装工具（安装记录或检测到外部安装），首页图标随首轮检测陆续出现；进入安装页（侧边栏「工具链安装」与首页「去安装」）时再补齐其余工具，沿用每批 4 个的并发限制。
- **请求去重**：`Inner` 新增 `icons_requested`，记录已排队或尝试过的工具 id，重复进入安装页、或图标下载失败后不会反复发起请求；重载注册表时清空并重新按需加载。
- **测试**：新增已安装范围筛选、跳过已缓存与已请求图标共 2 项单元测试；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace --tests` 全部通过。

## 二十、更多包管理器（2026-12-18）

- **管理器类型**：`crates/dtc-core/src/models.rs` 新增 `ManagerKind`（rustup / npm / pnpm / uv / pipx / winget / scoop）与 `MANAGER_NAMES`，提供名称解析、`uses_installer()` 与 `is_package_manager()`；`InstallActionConfig::manager_kind()` 统一解析 YAML 的 `install.*.manager`。
- **命令定位与来源识别**：新增 `crates/dtc-core/src/package_manager.rs`，集中维护各管理器的命令候选名、常见安装位置（如 pnpm 的 `%LOCALAPPDATA%\pnpm`、scoop 的 `%USERPROFILE%\scoop\shims`、winget 的 WindowsApps、uv/pipx 的 `~/.local/bin`）与未安装提示；`manager_for_path` 按目录识别安装来源，`~/.local/bin` 因 uv 与 pipx 共用不做猜测。
- **安装编排**：`install.rs` 的下载跳过条件改为所有非 rustup 包管理器；npm 专用逻辑泛化为 `install_with_package_manager` / `run_package_manager`，统一查找管理器命令、执行参数、写入 PATH、安装后验证，并在失败时调用 `rollback_package_manager` 清理残留、恢复环境；`rustup` 仍走原有安装包路径与回滚。
- **卸载**：`uninstall.rs` 在 manager 模式下按类型分流：rustup 沿用专用卸载；其它管理器优先执行 `uninstall.script`，未配置脚本时执行 `uninstall.args`（渲染后传给包管理器）；残留清理复用同一逻辑，失败只记录不阻断回滚；共用全局目录（npm/pnpm 等）卸载后保留 PATH 条目。
- **配置校验**：`registry/parser.rs` 在 `mode: manager` 时校验 `manager` 是否受支持，未知名称直接报错并列出可选项。
- **检测标注**：`detection.rs` 的来源名称优先匹配工具自身配置的包管理器目录（如 npm 工具的 `%APPDATA%\npm`），再按常见全局目录兜底，显示为「包管理器（npm）」等；外部已安装的工具因此可被识别并直接纳入「已安装 / 可升级」判断。
- **测试**：新增管理器名称解析、安装包需求判定、命令候选与来源识别、YAML 支持与拒绝未知管理器、内置工具管理器校验、检测来源标注共 8 项测试；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace` 全部通过。

## 二十一、流程能力增强（2026-12-18）

- **条件步骤**：`crates/dtc-core/src/flow.rs` 新增 `FlowCondition`，步骤通过 `when` 声明执行条件：
  - `when.path` + `when.exists`（默认 `true`）：路径存在 / 不存在时执行；
  - `when.variable` + `when.equals` / `when.notEquals`：变量值相等 / 不相等时执行；
  - 校验覆盖 `when` 非映射、缺少 `path` / `variable`、两者同时出现、`exists` 非布尔、缺少 `equals` / `notEquals`、`variable` 未定义；运行时条件不满足写入任务日志「跳过步骤「x」：条件不满足（…）」，条件描述中的变量已展开。
- **HTTP 步骤**：新增 `http` 类型（`SUPPORTED_TYPES` 扩展到 9 种）：
  - 字段：`url`（必填）、`method`（GET/POST/PUT/PATCH/DELETE/HEAD，默认 GET）、`headers`、`body`、`expect`（状态码或 `200-299` 范围，默认 2xx）、`timeout`、`dest`（保存响应体）、`allowFailure`；
  - `win/download.rs` 新增 `DownloadClient::request` 与 `HttpResponse`，复用现有直连 / 系统代理选择与重定向策略，4xx / 5xx 交由 `expect` 判断；
  - 本机地址（`127.0.0.0/8`、`localhost`、`::1`）改为始终直连，避免系统代理拦截本地接口（该问题会导致本地回环请求失败）。
- **步骤重试**：`retries`（0–10）与 `retryDelay`（秒，默认 1）对所有步骤类型生效；按 1×/2×/4× 指数退避（单次最长 30 秒），每次重试写任务日志「步骤「x」失败，第 N 次重试」，退避期间保持取消响应；已取消（含 UAC 取消）不重试。
- **dry-run 预览**：新增 `flow::plan()` 与 `FlowPlan` / `PlannedStep` / `PlanStatus`：解析变量、求值条件、标注「执行 / 跳过 / 异常」与系统级提权步骤（`path` / `env` 且 `scope: system`），汇总 `run` 命令清单，全程不产生副作用；`FlowPlan::preview_text()` 同时供界面确认框与命令行输出。
- **导入安全确认**：`import_flow` 拆分为 `read_flow`（只读解析校验）与 `save_import`（复制到流程目录）；界面导入时先展示解析后的步骤、`run` 命令清单与 UAC 提示，确认后才复制，导入本身不执行流程。
- **界面**：`run_selected_flow` 改为先弹出「运行前预览」确认，确认后才启动任务；`ConfirmDialog` 新增 `confirm-accept-text` 属性（运行 / 导入 / 卸载 / 删除）与可滚动内容区（540×420），长预览不再溢出；`Inner` 新增 `pending_flow_run` / `pending_flow_import`，取消或确认时与删除、卸载互斥。
- **命令行**：`dtc-verify flow <文件> --dry-run` 打印流程预览（解析后的步骤、条件、提权标记与命令清单）后退出，不执行任何步骤。
- **测试**：新增条件 / HTTP / 重试共 12 项校验用例、预览（条件命中、跳过、提权、命令清单、无副作用）、运行时条件跳过、失败重试日志、本地 HTTP 端到端（201 + 保存响应）、系统代理回环直连共 6 项测试；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace` 全部通过。

## 二十二、流程条件组合（and/or）（2026-12-18）

- **条件模型**：`FlowCondition` 从单一叶子扩展为四类：`Path`、`Variable`，以及 `All(Vec<FlowCondition>)`（`all`，逻辑与）与 `Any(Vec<FlowCondition>)`（`any`，逻辑或）；组合可任意嵌套 `all` / `any`，最大 4 层（`MAX_CONDITION_DEPTH`）。
- **解析与求值**：`when` 解析改为递归函数 `parse_condition` / `parse_condition_list`；运行时 `evaluate_condition` 对 `all` 短路于首个不成立条件、对 `any` 短路于首个成立条件，子条件解析失败仍按原错误上抛（如未定义变量）。
- **校验**：`validate` 内联条件检查抽为递归 `validate_condition`，新增「`when.all` / `when.any` 必须是数组」「至少需要一个条件」「每一项必须是键值映射」「叶子条件不能与 all / any 同时使用」「不能同时使用 all 与 any」「嵌套层级过深」等文案；原有叶子条件错误文案保持兼容。
- **描述**：`resolved_label` 对组合条件输出「（A 且 B）」「（A 或 B）」，嵌套组合自带括号，预览与任务日志可直接阅读。
- **文档**：README 补充 `all` / `any` 说明与组合示例；本条记录为路线图 §四.6 的后续扩展。
- **测试**：`validates_conditions_http_and_retries` 增加 7 条组合条件校验用例；新增 `combines_conditions_with_all_and_any` 覆盖预览判定（执行 / 跳过）、`且` / `或` 描述、运行时组合条件执行与跳过日志；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace` 全部通过。

## 二十三、已实现条目遗留项收尾（2026-12-18）

- **校验配置与版本 API 摘要**：`version.rs` 从版本 API 条目递归提取「文件名 + SHA-256」摘要，支持 GitHub Release `assets[].digest`（`sha256:...`）、Go JSON `files[].sha256`，以及带 `sha256` / `checksum` 与 `name` / `filename` / `path` 的 JSON 元数据；`VersionEntry` / `ResolvedVersion` / `CachedVersion` / 版本列表缓存均透传摘要。安装编排在未显式配置 `artifacts.*.sha256` / `checksums` 时按安装包文件名匹配摘要，下载缓存复用与校验自动生效。新增 Gradle、Terraform、Rust、CMake、PowerShell 的校验文件配置（连同原有 Node.js 共 6 个工具；其余由 API 摘要覆盖或上游未提供 SHA-256）。
- **下载重试设置**：`Settings` 新增 `downloadRetries`（0–10）与 `downloadRetryBaseDelayMs`（100–10000），设置页「下载重试」可修改并保存；`RetryPolicy` 支持自定义重试次数与基础退避（仍按 1×/2×/4×/8× 指数增长）。`DownloadClient` 持有可更新的默认策略，安装、流程下载与附加组件共用；安装请求仍显式携带策略。旧版 `settings.json` 缺失字段回退 3 次 / 600ms。
- **镜像统计时间衰减**：`MirrorStat` 新增 `lastUpdated`；排序得分使用 7 天半衰期的时间衰减权重，并在记录新结果前先按半衰期衰减历史计数，旧失败长期影响逐渐淡出。设置页镜像摘要显示近期失败率；旧版无时间戳记录保持原行为。
- **自定义镜像独立版本来源**：`Settings.customVersionSources` 按工具保存独立版本来源地址；`version_cache` 新增 `resolve_cached_with_version_base`、`list_versions_cached_with_version_base`、`list_versions_refresh_with_version_base`，使用独立来源解析版本与版本列表而下载地址仍按自定义镜像模板构建（缓存按来源地址隔离，并丢弃来源返回的下载地址）。安装对话框自定义镜像下新增「版本来源」输入框，安装编排通过 `InstallRequest.version_base_url` 透传。
- **安装事务化扩展**：`installer` 安装动作支持 YAML `backup: true` 或 `backupDir`（模板）开启安装目录级备份；安装前递归备份旧安装目录，失败回滚时恢复目录，成功或未产生副作用时清理备份。包管理器失败清理与正常卸载在缺少 `uninstall.args` / `script` 时，依据安装参数为 npm / pnpm / uv / pipx / winget / scoop 推断卸载命令；同时修复 `junction::read_target` 在部分环境下返回 `Global\` 前缀导致健康检查误判的问题。
- **结构化错误一键操作**：`RecommendedAction` 新增 `HealthCheck` 与 `ClearCache`；`DiskFull` 推荐清理下载缓存，`NotFound` 推荐环境体检；任务中心新增对应主按钮，分别一键运行环境体检（跳转设置页）或清理下载缓存，且对已无重试能力的失败任务同样可用。
- **应用内日志查看与一键反馈**：`logging` 新增 `log_files` / `recent_lines`（跨轮转文件、最新在前）与 `package_feedback`（zip 包含全部日志与 `diagnostics.txt` 诊断信息）；设置页新增「日志与反馈」分组与「查看日志 / 一键打包反馈」，新增 `LogViewer` 模态组件（刷新、打包、关闭）与 `state/logs.rs` 状态归约；反馈包保存位置由系统保存对话框选择。
- **安装对话框包管理器切换**：`package_manager` 新增 `alternative_managers` / `manager_choices` / `adapt_action`，支持 npm ↔ pnpm（`install`↔`add`、PATH 切换）与 uv ↔ pipx（`tool install` 增删、PATH）；安装对话框在「安装方式」下新增「包管理器」下拉框，所选管理器写入安装记录 `InstallRecord.manager`，安装、卸载、失败回滚均按所选管理器适配参数与卸载命令。
- **流程条件取反与变量交互输入**：`FlowCondition` 新增 `Not(Box<FlowCondition>)`，YAML 通过 `when.not`（单个子条件映射）使用，可与 `all` / `any` 嵌套并受 4 层限制，描述为「非…」；`FlowConfig` 新增 `inputs`（`name` / `label` / `default` / `placeholder` / `required`），校验变量名与重复定义并纳入已知变量；新增 `initial_variables`、`plan_with_variables`、`FlowEngine::run_with_variables`。界面新增 `FlowInputDialog`，运行含 `inputs` 的流程前先收集输入（必填校验），再把输入值应用于预览确认、执行与失败重试；CLI 新增 `dtc-verify flow <文件> --var 名称=值`（可配合 `--dry-run`）。
- **文档**：README 同步补充校验/摘要、重试设置、镜像衰减、自定义版本来源、安装目录备份、包管理器切换、`when.not` 与 `inputs` 用法。
- **测试与校验**：新增摘要提取与缓存透传、重试设置解析与持久化、镜像衰减与记录前衰减、自定义版本来源缓存隔离、安装目录备份恢复、包管理器参数适配与卸载推断、日志跨轮转读取与反馈 zip、`when.not` / `inputs` 校验与运行等测试；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace --tests` 全部通过（测试时将 `LOCALAPPDATA` / `APPDATA` 指向工作区内的可写测试目录）。
