import 'dart:io';

import 'mirror.dart';
import 'tool_config.dart';

export 'tool_config.dart';

/// 工具链定义。
class ToolDefinition {
  const ToolDefinition({
    required this.id,
    required this.name,
    required this.description,
    required this.category,
    required this.iconAsset,
    required this.executable,
    required this.versionArgs,
    required this.knownPaths,
    required this.managedBinRelative,
    required this.homepage,
    required this.mirrors,
    required this.version,
    required this.artifacts,
    required this.install,
    this.uninstall,
    this.versionRegex,
    this.detectVersion = true,
    this.defaultMirrorId,
    this.packageSources = const [],
    this.extensions = const [],
    this.addons = const [],
    this.extensionArgs = const [],
    this.localeFile,
    this.installWarnings = const [],
    this.shortcut,
    this.supportsVersionInput = true,
    this.variables = const {},
    this.requires = const [],
    this.order = 0,
    this.sourcePath,
  });

  /// 稳定标识，用于设置、目录和流程变量。
  final String id;
  final String name;
  final String description;
  final ToolCategory category;

  /// 工具品牌图标（SVG 资源路径或网络 URL）。
  final String iconAsset;

  /// 可执行文件名（不含 .exe 也可）。
  final String executable;
  final List<String> versionArgs;

  /// 从版本命令输出中提取版本号的正则（第一个捕获组优先）。
  final String? versionRegex;

  /// 是否执行可执行文件探测版本；无法通过命令行输出版本的编辑器应关闭。
  final bool detectVersion;

  /// 常见安装位置，支持 %ENV% 与通配符 *。
  final List<String> knownPaths;

  /// 受管安装目录下可执行文件相对路径（如 bin），空表示根目录。
  final String managedBinRelative;
  final String homepage;

  /// 该工具配置的下载源，首个/指定项为默认源。
  final List<MirrorOption> mirrors;

  /// 默认下载源 id，空时使用 [mirrors] 第一项。
  final String? defaultMirrorId;

  /// 版本解析规则。
  final VersionSpec version;

  /// 各安装范围的安装包模板。
  final Map<InstallScope, ArtifactConfig> artifacts;

  /// 各安装范围的安装动作。
  final Map<InstallScope, InstallActionConfig> install;

  /// 安装器类工具的卸载配置。
  final UninstallSpec? uninstall;

  /// 安装后可选的包管理器软件源。
  final List<PackageSource> packageSources;

  /// 安装完成后可选安装的编辑器扩展。
  final List<ToolExtension> extensions;

  /// 安装时可选一并安装的附加组件（如下载导出模板）。
  final List<ToolAddon> addons;

  /// 扩展安装命令参数模板（{{id}} 为扩展标识）；为空时使用 VS Code 风格参数。
  final List<String> extensionArgs;

  /// 保存显示语言的配置文件（支持 %ENV% 变量）。
  final String? localeFile;

  /// 安装完成后需要提示的额外信息。
  final List<String> installWarnings;

  /// 桌面程序快捷方式配置；为空表示非桌面程序。
  final ShortcutConfig? shortcut;

  /// 是否允许在安装对话框手动指定版本。
  final bool supportsVersionInput;

  /// 配置中声明的通用模板变量，可用于下载地址、环境变量与附加组件。
  final Map<String, String> variables;

  /// 依赖的工具链 id；未安装时安装对话框会提供一并安装。
  final List<String> requires;

  /// 展示顺序，数值越小越靠前。
  final int order;

  /// 配置来源（资源路径或用户文件路径）。
  final String? sourcePath;

  /// 推荐版本（来自 YAML 的 version.fallback）。
  String? get fallbackVersion => version.fallback;

  MirrorOption get defaultMirror {
    for (final mirror in mirrors) {
      if (mirror.id == defaultMirrorId) return mirror;
    }
    if (mirrors.isEmpty) {
      return const MirrorOption(id: 'official', name: '官方源', baseUrl: '');
    }
    return mirrors.first;
  }

  /// 是否有可切换的镜像源；仅配置单一官方源时安装时不展示选择。
  bool get hasMirrorChoice => mirrors.length > 1;

  /// 默认包管理器软件源；未标记 default 时取第一项。
  PackageSource? get defaultPackageSource {
    for (final source in packageSources) {
      if (source.defaultEnabled) return source;
    }
    return packageSources.isEmpty ? null : packageSources.first;
  }

  /// 是否为编辑器。
  bool get isEditor => category == ToolCategory.editor;

  /// 是否为桌面程序（安装后创建快捷方式）。
  bool get isDesktopApp => shortcut != null;

  /// 适用于指定工具的扩展（未声明 languages 的扩展视为通用扩展）。
  List<ToolExtension> extensionsFor(String toolId) => [
        for (final extension in extensions)
          if (extension.languages.isEmpty ||
              extension.languages.contains(toolId))
            extension,
      ];

  /// 是否为指定工具配置了专属扩展（用于筛选可搭配的编辑器）。
  bool hasExtensionsFor(String toolId) =>
      extensions.any((extension) => extension.languages.contains(toolId));

  /// 是否声明了可安装版本列表来源。
  bool get hasVersionList => version.listSources.isNotEmpty;

  /// 安装时可选的下载源，有多个源时追加自定义入口。
  List<MirrorOption> get mirrorOptions =>
      hasMirrorChoice ? [...mirrors, MirrorOption.custom] : mirrors;

  ArtifactConfig? artifactFor(InstallScope scope) => artifacts[scope];

  /// 工具支持的安装范围（未配置的范围不展示）。
  List<InstallScope> get installScopes => [
        for (final scope in InstallScope.values)
          if (install.containsKey(scope)) scope,
      ];

  InstallActionConfig? installFor(InstallScope scope) => install[scope];

  /// 所有安装模板都可用的基础变量（含配置中声明的变量与系统信息）。
  Map<String, String> get builtinVariables => {
        ...variables,
        'os': _osName,
        'arch': _archName,
      };

  static final String _osName = Platform.isWindows
      ? 'windows'
      : (Platform.isMacOS ? 'macos' : 'linux');

  static final String _archName = () {
    final value =
        (Platform.environment['PROCESSOR_ARCHITECTURE'] ?? '').toLowerCase();
    if (value.contains('arm64')) return 'arm64';
    if (value.contains('x86')) return 'x86';
    return 'x64';
  }();

  /// 版本号可直接使用的模板变量。
  Map<String, String> versionVariables(String rawVersion) {
    final variables = <String, String>{
      'version': rawVersion,
      'toolchain': rawVersion.isEmpty ? 'stable' : rawVersion,
    };
    version.parts.forEach((name, part) {
      final match = RegExp(part.pattern, multiLine: true).firstMatch(rawVersion);
      final captured = match == null
          ? ''
          : (match.groupCount >= 1 ? (match.group(1) ?? '') : match.group(0) ?? '');
      final value = captured.trim();
      variables[name] = value.isEmpty ? (part.defaultValue ?? '') : value;
    });
    return variables;
  }
}
