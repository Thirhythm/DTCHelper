//! 工具链领域模型，字段语义与 Flutter 版 `tool_config.dart`、`tool_definition.dart` 一致。

use serde_norway::Value;

/// 工具类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Runtime,
    BuildTool,
    Framework,
    Database,
    GameEngine,
    Mobile,
    Editor,
    AiAgent,
    Utility,
}

/// 全部类别名称，用于校验提示。
pub const CATEGORY_NAMES: [&str; 9] = [
    "runtime",
    "buildTool",
    "framework",
    "database",
    "gameEngine",
    "mobile",
    "editor",
    "aiAgent",
    "utility",
];

impl Category {
    /// 固定展示顺序，与 Flutter 版 `ToolCategory.values` 一致。
    pub const ALL: [Self; 9] = [
        Self::Runtime,
        Self::BuildTool,
        Self::Framework,
        Self::Database,
        Self::GameEngine,
        Self::Mobile,
        Self::Editor,
        Self::AiAgent,
        Self::Utility,
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "runtime" => Some(Self::Runtime),
            "buildTool" => Some(Self::BuildTool),
            "framework" => Some(Self::Framework),
            "database" => Some(Self::Database),
            "gameEngine" => Some(Self::GameEngine),
            "mobile" => Some(Self::Mobile),
            "editor" => Some(Self::Editor),
            "aiAgent" => Some(Self::AiAgent),
            "utility" => Some(Self::Utility),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::BuildTool => "buildTool",
            Self::Framework => "framework",
            Self::Database => "database",
            Self::GameEngine => "gameEngine",
            Self::Mobile => "mobile",
            Self::Editor => "editor",
            Self::AiAgent => "aiAgent",
            Self::Utility => "utility",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Runtime => "语言运行时",
            Self::BuildTool => "构建工具",
            Self::Framework => "开发框架",
            Self::Database => "数据库与中间件",
            Self::GameEngine => "游戏引擎",
            Self::Mobile => "移动与小程序",
            Self::Editor => "编辑器与 IDE",
            Self::AiAgent => "AI Agent",
            Self::Utility => "效率工具",
        }
    }
}

/// 安装范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstallScope {
    User,
    System,
}

impl InstallScope {
    /// 固定顺序，与 Flutter 版 `InstallScope.values` 一致。
    pub const ALL: [Self; 2] = [Self::User, Self::System];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::System => "system",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::User => "User",
            Self::System => "System",
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            Self::User => "安装到当前用户目录，无需管理员权限",
            Self::System => "安装到系统目录，需要管理员权限（UAC）",
        }
    }
}

/// 版本筛选运算符。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterOp {
    Equals,
    NotEquals,
    Exists,
    Matches,
}

impl FilterOp {
    pub const ALL: [Self; 4] = [Self::Equals, Self::NotEquals, Self::Exists, Self::Matches];

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "equals" => Some(Self::Equals),
            "notEquals" => Some(Self::NotEquals),
            "exists" => Some(Self::Exists),
            "matches" => Some(Self::Matches),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Equals => "equals",
            Self::NotEquals => "notEquals",
            Self::Exists => "exists",
            Self::Matches => "matches",
        }
    }
}

/// 版本筛选条件。
#[derive(Debug, Clone)]
pub struct VersionFilter {
    pub path: String,
    pub op: FilterOp,
    pub value: Option<Value>,
}

/// 版本探测接口（如 Python 需额外确认安装器存在）。
#[derive(Debug, Clone)]
pub struct ProbeSpec {
    pub url: String,
    pub limit: i64,
}

/// 版本来源类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceType {
    Json,
    Listing,
    TextRegex,
    GithubRelease,
    JsonIndex,
    Constant,
}

impl SourceType {
    pub const NAMES: [&'static str; 6] = [
        "json",
        "listing",
        "textRegex",
        "githubRelease",
        "jsonIndex",
        "constant",
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "json" => Some(Self::Json),
            "listing" => Some(Self::Listing),
            "textRegex" => Some(Self::TextRegex),
            "githubRelease" => Some(Self::GithubRelease),
            "jsonIndex" => Some(Self::JsonIndex),
            "constant" => Some(Self::Constant),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Listing => "listing",
            Self::TextRegex => "textRegex",
            Self::GithubRelease => "githubRelease",
            Self::JsonIndex => "jsonIndex",
            Self::Constant => "constant",
        }
    }
}

/// 版本取值顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceOrder {
    Max,
    Min,
    First,
}

impl SourceOrder {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "max" => Some(Self::Max),
            "min" => Some(Self::Min),
            "first" => Some(Self::First),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Max => "max",
            Self::Min => "min",
            Self::First => "first",
        }
    }
}

/// 单个版本来源。
#[derive(Debug, Clone)]
pub struct VersionSource {
    pub kind: SourceType,
    pub mirror_ids: Vec<String>,
    pub urls: Vec<String>,
    /// list / values / JSON 路径。
    pub root: Option<String>,
    pub filters: Vec<VersionFilter>,
    pub sort_by: Option<String>,
    pub output: Option<String>,
    pub strip_prefix: Option<String>,
    pub strip_suffix: Option<String>,
    pub order: SourceOrder,
    /// 文本或资源名匹配正则（第一个捕获组为版本/字段值）。
    pub pattern: Option<String>,
    pub first_token: bool,
    pub probe: Option<ProbeSpec>,
    pub listing: Option<String>,
    pub api: Option<String>,
    pub asset_pattern: Option<String>,
    /// 下载地址模板，支持 `{{mirror}}`、`{{asset}}`、`{{tag}}`。
    pub download_url: Option<String>,
    /// json 类型中下载地址所在的字段路径。
    pub download_field: Option<String>,
    /// `download_field` 指向数组时用于挑选下载地址的正则。
    pub download_match: Option<String>,
    /// constant 类型直接返回的版本。
    pub value: Option<String>,
    /// jsonIndex 类型逐项获取的子清单字段。
    pub child_url: Option<String>,
    /// jsonIndex 类型子清单中版本列表的根字段。
    pub child_root: Option<String>,
}

/// 从完整版本号中提取的命名片段（如 JDK 的 baseVersion/build）。
#[derive(Debug, Clone)]
pub struct VersionPart {
    pub pattern: String,
    pub default_value: Option<String>,
}

/// 版本解析规则。
#[derive(Debug, Clone, Default)]
pub struct VersionSpec {
    pub fallback: Option<String>,
    pub sources: Vec<VersionSource>,
    /// 可安装版本列表来源；为空表示不支持历史版本选择。
    pub list_sources: Vec<VersionSource>,
    pub parts: Vec<(String, VersionPart)>,
}

/// 校验文件配置（如 `SHASUMS256.txt`）。
#[derive(Debug, Clone, Default)]
pub struct ChecksumConfig {
    /// 校验文件地址（模板）。
    pub url: String,
    /// 校验文件中对应的文件名（模板）；为空时使用安装包文件名。
    pub file: Option<String>,
}

/// 安装包模板。
#[derive(Debug, Clone, Default)]
pub struct ArtifactConfig {
    pub file_name: Option<String>,
    pub url: Option<String>,
    /// 直接给出期望的 SHA-256（模板），适用于固定版本或自定义工具。
    pub sha256: Option<String>,
    /// 从校验文件读取 SHA-256。
    pub checksums: Option<ChecksumConfig>,
}

/// 安装方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    Portable,
    Installer,
    Manager,
}

impl InstallMode {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "portable" => Some(Self::Portable),
            "installer" => Some(Self::Installer),
            "manager" => Some(Self::Manager),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Portable => "portable",
            Self::Installer => "installer",
            Self::Manager => "manager",
        }
    }
}

/// 受支持的包管理器名称，用于校验与错误提示。
pub const MANAGER_NAMES: [&str; 7] = ["rustup", "npm", "pnpm", "uv", "pipx", "winget", "scoop"];

/// 包管理器类型（`install.<scope>.manager`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagerKind {
    Rustup,
    Npm,
    Pnpm,
    Uv,
    Pipx,
    Winget,
    Scoop,
}

impl ManagerKind {
    pub const ALL: [Self; 7] = [
        Self::Rustup,
        Self::Npm,
        Self::Pnpm,
        Self::Uv,
        Self::Pipx,
        Self::Winget,
        Self::Scoop,
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_lowercase().as_str() {
            "rustup" => Some(Self::Rustup),
            "npm" => Some(Self::Npm),
            "pnpm" => Some(Self::Pnpm),
            "uv" => Some(Self::Uv),
            "pipx" => Some(Self::Pipx),
            "winget" => Some(Self::Winget),
            "scoop" => Some(Self::Scoop),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rustup => "rustup",
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Uv => "uv",
            Self::Pipx => "pipx",
            Self::Winget => "winget",
            Self::Scoop => "scoop",
        }
    }

    /// 是否需要先下载安装包（仅 rustup 依赖 rustup-init）。
    pub fn uses_installer(&self) -> bool {
        matches!(self, Self::Rustup)
    }

    /// 是否由包管理器自身完成安装与卸载（无需下载安装包）。
    pub fn is_package_manager(&self) -> bool {
        !self.uses_installer()
    }
}

/// 安装器类工具的卸载配置。
#[derive(Debug, Clone, Default)]
pub struct UninstallSpec {
    /// 注册表 DisplayName 前缀匹配。
    pub display_name: Option<String>,
    /// installer 模式下追加的静默卸载参数；manager 模式下作为包管理器卸载命令的参数。
    pub args: Vec<String>,
    /// 自定义卸载脚本（PowerShell）。
    pub script: Option<String>,
    /// 卸载时需要删除的用户环境变量。
    pub env_keys: Vec<String>,
}

/// 安装后把示例配置复制为正式配置（如 php.ini）。
#[derive(Debug, Clone)]
pub struct ConfigFileSpec {
    pub from: String,
    pub to: String,
}

/// 单个安装范围的动作配置。
#[derive(Debug, Clone)]
pub struct InstallActionConfig {
    pub mode: InstallMode,
    /// manager 模式下的管理器类型（见 [`ManagerKind`]）。
    pub manager: Option<String>,
    /// installer 模式下的可执行文件；`installer` 表示使用下载的安装包。
    pub executable: Option<String>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub config_file: Option<ConfigFileSpec>,
    /// Directory added to PATH after a user-scope install in manager mode.
    pub path: Option<String>,
    /// Root directory for a system-scope install in manager mode.
    pub base_dir: Option<String>,
    /// installer 模式失败时是否备份并恢复安装目录。
    pub backup: bool,
    /// 需要备份的安装目录（模板）；设置后自动启用目录级备份。
    pub backup_dir: Option<String>,
}

impl InstallActionConfig {
    /// 解析 `manager` 字段；未配置或不受支持时返回 `None`。
    pub fn manager_kind(&self) -> Option<ManagerKind> {
        self.manager.as_deref().and_then(ManagerKind::from_name)
    }
}

/// 安装完成后可选安装的编辑器扩展。
#[derive(Debug, Clone)]
pub struct ToolExtension {
    pub id: String,
    pub name: String,
    pub default_enabled: bool,
    /// 扩展生效后写入的显示语言（如 zh-cn）。
    pub locale: Option<String>,
    /// 适用的工具链 id；为空表示通用扩展。
    pub languages: Vec<String>,
}

impl ToolExtension {
    /// 语言包类扩展（声明了生效后的显示语言）。
    pub fn is_language_pack(&self) -> bool {
        self.locale
            .as_deref()
            .map(|locale| !locale.is_empty())
            .unwrap_or(false)
    }
}

/// 包管理器软件源（如 npm registry、pip index）。
#[derive(Debug, Clone)]
pub struct PackageSource {
    pub id: String,
    pub name: String,
    pub default_enabled: bool,
    pub env: Vec<(String, String)>,
}

/// 安装时可选的附加组件。
#[derive(Debug, Clone)]
pub struct ToolAddon {
    pub id: String,
    pub name: String,
    pub default_enabled: bool,
    pub url: Option<String>,
    pub file_name: Option<String>,
    pub target: Option<String>,
    pub strip_root: Option<String>,
    pub script: Option<String>,
    /// 直接给出期望的 SHA-256（模板）。
    pub sha256: Option<String>,
    /// 从校验文件读取 SHA-256。
    pub checksums: Option<ChecksumConfig>,
}

impl ToolAddon {
    /// 是否为脚本型附加组件。
    pub fn is_script(&self) -> bool {
        self.script
            .as_deref()
            .map(|script| !script.trim().is_empty())
            .unwrap_or(false)
    }
}

/// 桌面快捷方式配置；声明后该工具视为桌面程序。
#[derive(Debug, Clone)]
pub struct ShortcutConfig {
    /// 目标可执行文件：绝对路径，或相对已安装程序目录的文件名。
    pub target: String,
    pub name: Option<String>,
    pub args: Vec<String>,
    pub desktop: bool,
}

/// 下载源。
#[derive(Debug, Clone)]
pub struct MirrorOption {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub note: Option<String>,
    pub artifacts: Vec<(InstallScope, ArtifactConfig)>,
}

/// 工具链定义。
#[derive(Debug, Clone)]
pub struct ToolDefinition {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: Category,
    /// 工具品牌图标（SVG 资源路径或网络 URL）。
    pub icon_asset: String,
    /// 可执行文件名（不含 .exe 也可）。
    pub executable: String,
    pub version_args: Vec<String>,
    /// 从版本命令输出中提取版本号的正则。
    pub version_regex: Option<String>,
    /// 是否执行可执行文件探测版本。
    pub detect_version: bool,
    /// 常见安装位置，支持 `%ENV%` 与通配符 `*`。
    pub known_paths: Vec<String>,
    /// 受管安装目录下可执行文件相对路径（如 bin），空表示根目录。
    pub managed_bin_relative: String,
    pub homepage: String,
    pub mirrors: Vec<MirrorOption>,
    /// 默认下载源 id，为空时使用 `mirrors` 第一项。
    pub default_mirror_id: Option<String>,
    pub version: VersionSpec,
    pub artifacts: Vec<(InstallScope, ArtifactConfig)>,
    pub install: Vec<(InstallScope, InstallActionConfig)>,
    pub uninstall: Option<UninstallSpec>,
    pub package_sources: Vec<PackageSource>,
    pub extensions: Vec<ToolExtension>,
    pub addons: Vec<ToolAddon>,
    /// 扩展安装命令参数模板（`{{id}}` 为扩展标识）。
    pub extension_args: Vec<String>,
    /// 保存显示语言的配置文件（支持 `%ENV%`）。
    pub locale_file: Option<String>,
    pub install_warnings: Vec<String>,
    pub shortcut: Option<ShortcutConfig>,
    pub supports_version_input: bool,
    /// 配置中声明的通用模板变量。
    pub variables: Vec<(String, String)>,
    /// 依赖的工具链 id。
    pub requires: Vec<String>,
    /// 展示顺序，数值越小越靠前。
    pub order: i64,
    /// 配置来源（资源路径或用户文件路径）。
    pub source_path: Option<String>,
}

impl ToolDefinition {
    /// 推荐版本（来自 YAML 的 `version.fallback`）。
    pub fn fallback_version(&self) -> Option<&str> {
        self.version.fallback.as_deref()
    }

    pub fn default_mirror(&self) -> MirrorOption {
        if let Some(id) = &self.default_mirror_id {
            if let Some(mirror) = self.mirrors.iter().find(|mirror| &mirror.id == id) {
                return mirror.clone();
            }
        }
        self.mirrors.first().cloned().unwrap_or(MirrorOption {
            id: "official".to_string(),
            name: "官方源".to_string(),
            base_url: String::new(),
            note: None,
            artifacts: Vec::new(),
        })
    }

    /// 是否有可切换的下载源；仅配置单一官方源时不展示选择。
    pub fn has_mirror_choice(&self) -> bool {
        self.mirrors.len() > 1
    }

    /// 默认包管理器软件源；未标记 default 时取第一项。
    pub fn default_package_source(&self) -> Option<&PackageSource> {
        self.package_sources
            .iter()
            .find(|source| source.default_enabled)
            .or_else(|| self.package_sources.first())
    }

    pub fn is_editor(&self) -> bool {
        self.category == Category::Editor
    }

    /// 是否为桌面程序（安装后创建快捷方式）。
    pub fn is_desktop_app(&self) -> bool {
        self.shortcut.is_some()
    }

    /// 适用于指定工具的扩展（未声明 languages 的扩展视为通用扩展）。
    pub fn extensions_for(&self, tool_id: &str) -> Vec<&ToolExtension> {
        self.extensions
            .iter()
            .filter(|extension| {
                extension.languages.is_empty()
                    || extension.languages.iter().any(|item| item == tool_id)
            })
            .collect()
    }

    /// 是否为指定工具配置了专属扩展。
    pub fn has_extensions_for(&self, tool_id: &str) -> bool {
        self.extensions
            .iter()
            .any(|extension| extension.languages.iter().any(|item| item == tool_id))
    }

    /// 安装该工具时可选的扩展：编辑器只提供语言包。
    pub fn install_extensions(&self) -> Vec<&ToolExtension> {
        if self.is_editor() {
            self.extensions
                .iter()
                .filter(|extension| extension.is_language_pack())
                .collect()
        } else {
            self.extensions.iter().collect()
        }
    }

    /// 指定工具对应的编辑器扩展（不含语言包）；为空表示不提供编辑器联动。
    pub fn editor_extensions_for(&self, tool_id: &str) -> Vec<&ToolExtension> {
        self.extensions
            .iter()
            .filter(|extension| {
                !extension.is_language_pack()
                    && extension.languages.iter().any(|item| item == tool_id)
            })
            .collect()
    }

    /// 默认勾选的扩展标识。
    pub fn default_extension_ids(&self) -> Vec<String> {
        self.install_extensions()
            .into_iter()
            .filter(|extension| extension.default_enabled)
            .map(|extension| extension.id.clone())
            .collect()
    }

    /// 是否声明了可安装版本列表来源。
    pub fn has_version_list(&self) -> bool {
        !self.version.list_sources.is_empty()
    }

    pub fn artifact_for(&self, scope: InstallScope) -> Option<&ArtifactConfig> {
        self.artifacts
            .iter()
            .find(|(item, _)| *item == scope)
            .map(|(_, artifact)| artifact)
    }

    /// 工具支持的安装范围（未配置的范围不展示）。
    pub fn install_scopes(&self) -> Vec<InstallScope> {
        InstallScope::ALL
            .into_iter()
            .filter(|scope| self.install_for(*scope).is_some())
            .collect()
    }

    pub fn install_for(&self, scope: InstallScope) -> Option<&InstallActionConfig> {
        self.install
            .iter()
            .find(|(item, _)| *item == scope)
            .map(|(_, action)| action)
    }

    /// 所有安装模板都可用的基础变量（配置变量 + 系统信息）。
    pub fn builtin_variables(&self) -> Vec<(String, String)> {
        let mut variables = self.variables.clone();
        variables.push((
            "os".to_string(),
            (if cfg!(windows) {
                "windows"
            } else if cfg!(target_os = "macos") {
                "macos"
            } else {
                "linux"
            })
            .to_string(),
        ));
        variables.push(("arch".to_string(), arch_name()));
        variables
    }
}

/// 读取处理器架构，与 Flutter 版保持一致。
pub fn arch_name() -> String {
    let value = std::env::var("PROCESSOR_ARCHITECTURE")
        .unwrap_or_default()
        .to_lowercase();
    if value.contains("arm64") {
        "arm64".to_string()
    } else if value.contains("x86") {
        "x86".to_string()
    } else {
        "x64".to_string()
    }
}

/// 渲染 `{{name}}` 模板；未定义的变量报错。
pub fn render_template(template: &str, variables: &[(String, String)]) -> Result<String, String> {
    use std::sync::OnceLock;

    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        regex::Regex::new(r"\{\{([A-Za-z_][A-Za-z0-9_]*)\}\}").expect("模板正则无效")
    });

    let mut error: Option<String> = None;
    let rendered = pattern.replace_all(template, |captures: &regex::Captures<'_>| {
        let key = &captures[1];
        match variables
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
        {
            Some(value) => value,
            None => {
                error = Some(format!("未定义的模板变量：{key}"));
                String::new()
            }
        }
    });

    match error {
        Some(error) => Err(error),
        None => Ok(rendered.into_owned()),
    }
}

/// 版本号可直接使用的模板变量。
pub fn version_variables(tool: &ToolDefinition, raw_version: &str) -> Vec<(String, String)> {
    let mut variables = vec![
        ("version".to_string(), raw_version.to_string()),
        (
            "toolchain".to_string(),
            if raw_version.is_empty() {
                "stable".to_string()
            } else {
                raw_version.to_string()
            },
        ),
    ];

    for (name, part) in &tool.version.parts {
        let captured = match regex::RegexBuilder::new(&part.pattern)
            .multi_line(true)
            .build()
        {
            Ok(regex) => match regex.captures(raw_version) {
                Some(captures) => {
                    let value = if captures.len() > 1 {
                        captures
                            .get(1)
                            .map(|item| item.as_str().to_string())
                            .unwrap_or_default()
                    } else {
                        captures
                            .get(0)
                            .map(|item| item.as_str().to_string())
                            .unwrap_or_default()
                    };
                    value.trim().to_string()
                }
                None => String::new(),
            },
            Err(_) => String::new(),
        };

        let value = if captured.is_empty() {
            part.default_value.clone().unwrap_or_default()
        } else {
            captured
        };
        variables.push((name.clone(), value));
    }
    variables
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supported_manager_names() {
        for name in MANAGER_NAMES {
            let kind = ManagerKind::from_name(name).expect("应支持该包管理器");
            assert_eq!(kind.as_str(), name);
        }
        assert_eq!(ManagerKind::from_name(" NPM "), Some(ManagerKind::Npm));
        assert_eq!(ManagerKind::from_name("yarn"), None);
        assert_eq!(ManagerKind::from_name(""), None);
    }

    #[test]
    fn only_rustup_requires_downloaded_installer() {
        for kind in ManagerKind::ALL {
            assert_eq!(kind.uses_installer(), kind == ManagerKind::Rustup);
            assert_eq!(kind.is_package_manager(), kind != ManagerKind::Rustup);
        }
    }
}
