import 'package:fluent_ui/fluent_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../core/installer/version_resolver.dart';
import '../../core/models/mirror.dart';
import '../../core/models/tool_definition.dart';
import '../../core/models/toolchain_info.dart';
import '../../core/registry/tool_registry.dart';
import '../../providers/app_providers.dart';
import '../../providers/settings_provider.dart';
import '../../providers/toolchains_provider.dart';

/// 安装引导步骤；无对应内容的步骤会自动跳过。
enum _InstallStep { install, mirror, extras }

class InstallToolDialog extends ConsumerStatefulWidget {
  const InstallToolDialog({super.key, required this.info});

  final ToolchainInfo info;

  @override
  ConsumerState<InstallToolDialog> createState() => _InstallToolDialogState();
}

class _InstallToolDialogState extends ConsumerState<InstallToolDialog> {
  /// 软件源“不配置”选项的哨兵值。
  static const String _noPackageSource = 'none';

  late InstallScope _scope;
  late String _mirrorId;
  late TextEditingController _customUrl;
  late String _packageSourceId;
  late bool _createDesktopShortcut;
  late Set<String> _extensions;
  late Set<String> _addons;
  String? _urlError;

  /// 可搭配的编辑器（配置了该语言扩展的编辑器）。
  late List<ToolDefinition> _editorCandidates;
  ToolDefinition? _editor;
  Set<String> _editorExtensions = {};

  String _versionValue = '';
  List<VersionEntry> _versions = const [];
  bool _loadingVersions = false;
  String? _versionError;
  int _versionRequest = 0;

  /// 未安装的依赖工具，随主工具一并安装。
  List<_DependencyOption> _dependencies = const [];

  int _step = 0;

  ToolDefinition get _tool => widget.info.definition;

  /// 安装方式展示名：按实际安装模式命名，多种范围同模式时追加范围以便区分。
  String _methodLabel(InstallScope scope) {
    final mode = _tool.installFor(scope)?.mode;
    final label = switch (mode) {
      InstallMode.portable => '便携式',
      InstallMode.installer => '安装器',
      InstallMode.manager => '包管理器',
      null => scope.label,
    };
    final sameMode = _tool.installScopes
        .where((item) => _tool.installFor(item)?.mode == mode)
        .length;
    return sameMode > 1 ? '$label（${scope.label}）' : label;
  }

  @override
  void initState() {
    super.initState();
    final settings = ref.read(settingsProvider);
    final scopes = _tool.installScopes;
    // 默认安装方式不可用时回退到该工具支持的第一个范围。
    _scope = scopes.contains(settings.defaultScope) || scopes.isEmpty
        ? settings.defaultScope
        : scopes.first;
    _mirrorId = _tool.defaultMirror.id;
    _customUrl = TextEditingController();
    _createDesktopShortcut = _tool.shortcut?.desktop ?? false;
    _packageSourceId = settings.configureMirrorEnv
        ? (_tool.defaultPackageSource?.id ?? _noPackageSource)
        : _noPackageSource;
    _extensions = {
      for (final extension in _extensionsForInstall(_tool))
        if (extension.defaultEnabled) extension.id,
    };
    _addons = {
      for (final addon in _tool.addons)
        if (addon.defaultEnabled) addon.id,
    };
    _editorCandidates = [
      for (final info in ref.read(toolchainsProvider).sortedInfos)
        if (info.definition.isEditor &&
            info.definition.hasExtensionsFor(_tool.id))
          info.definition,
    ];
    _editor = _defaultEditor();
    if (_editor != null) {
      _editorExtensions = _defaultEditorExtensions(_editor!);
    }
    final installed = <String>{
      for (final info in ref.read(toolchainsProvider).sortedInfos)
        if (info.isInstalled) info.definition.id,
    };
    _dependencies = [
      for (final id in _tool.requires)
        if (!installed.contains(id) && ToolRegistry.byId(id) != null)
          _DependencyOption(ToolRegistry.byId(id)!)
            ..extensions = {
              for (final extension
                  in _extensionsForInstall(ToolRegistry.byId(id)!))
                if (extension.defaultEnabled) extension.id,
            },
    ];
    for (final dependency in _dependencies) {
      if (dependency.tool.supportsVersionInput) {
        dependency.loading = true;
        _loadDependencyVersions(dependency);
      }
    }
    if (_tool.supportsVersionInput) {
      _loadingVersions = true;
      _loadVersions();
    }
  }

  /// 默认选中第一个已安装的编辑器。
  ToolDefinition? _defaultEditor() {
    final state = ref.read(toolchainsProvider);
    for (final editor in _editorCandidates) {
      if (state.infoFor(editor.id)?.isInstalled ?? false) return editor;
    }
    return null;
  }

  /// 语言包类扩展（声明了 locale 的扩展）。
  bool _isLanguagePack(ToolExtension extension) =>
      extension.locale?.isNotEmpty ?? false;

  /// 安装编辑器时只提供语言包；安装其他工具时提供该工具对应的扩展。
  List<ToolExtension> _extensionsForInstall(ToolDefinition tool) {
    if (!tool.isEditor) return tool.extensions;
    return [
      for (final extension in tool.extensions)
        if (_isLanguagePack(extension)) extension,
    ];
  }

  Set<String> _defaultEditorExtensions(ToolDefinition editor) => {
        for (final extension in _editorExtensionOptions(editor))
          if (extension.defaultEnabled) extension.id,
      };

  /// 当前工具对应的编辑器扩展（不含语言包）。
  List<ToolExtension> _editorExtensionOptions(ToolDefinition editor) => [
        for (final extension in editor.extensions)
          if (!_isLanguagePack(extension) &&
              extension.languages.contains(_tool.id))
            extension,
      ];

  bool _editorInstalled(List<ToolchainInfo> infos, ToolDefinition editor) {
    for (final info in infos) {
      if (info.definition.id == editor.id) return info.isInstalled;
    }
    return false;
  }

  void _selectEditor(String id) {
    ToolDefinition? editor;
    for (final candidate in _editorCandidates) {
      if (candidate.id == id) {
        editor = candidate;
        break;
      }
    }
    setState(() {
      _editor = editor;
      _editorExtensions =
          editor == null ? <String>{} : _defaultEditorExtensions(editor);
    });
  }

  @override
  void dispose() {
    _customUrl.dispose();
    super.dispose();
  }

  MirrorOption get _mirror {
    if (_tool.hasMirrorChoice && _mirrorId == 'custom') {
      return MirrorOption(
        id: 'custom',
        name: '自定义',
        baseUrl: _customUrl.text.trim(),
      );
    }
    return _tool.mirrors.firstWhere(
      (option) => option.id == _mirrorId,
      orElse: () => _tool.defaultMirror,
    );
  }

  /// 当前选中的包管理器软件源；null 表示不配置。
  PackageSource? get _selectedPackageSource {
    if (_packageSourceId == _noPackageSource) return null;
    for (final source in _tool.packageSources) {
      if (source.id == _packageSourceId) return source;
    }
    return null;
  }

  /// 需要展示的步骤，无内容的步骤自动跳过。
  List<_InstallStep> get _steps => [
        _InstallStep.install,
        if (_tool.hasMirrorChoice || _tool.packageSources.isNotEmpty)
          _InstallStep.mirror,
        if (_hasExtras) _InstallStep.extras,
      ];

  bool get _hasExtras =>
      _dependencies.isNotEmpty ||
      _editorCandidates.isNotEmpty ||
      _tool.addons.isNotEmpty ||
      _extensionsForInstall(_tool).isNotEmpty;

  String _stepLabel(_InstallStep step) {
    switch (step) {
      case _InstallStep.install:
        return '安装配置';
      case _InstallStep.mirror:
        return '镜像配置';
      case _InstallStep.extras:
        return '扩展选项';
    }
  }

  Future<void> _loadVersions() async {
    final requestId = ++_versionRequest;
    try {
      final entries = await ref
          .read(versionResolverProvider)
          .listVersions(_tool, _mirror);
      if (!mounted || requestId != _versionRequest) return;
      setState(() {
        _versions = entries;
        // 切换下载源后保留仍存在的版本选择。
        if (!entries.any((entry) => entry.version == _versionValue)) {
          _versionValue = '';
        }
        _loadingVersions = false;
        _versionError = null;
      });
    } catch (_) {
      if (!mounted || requestId != _versionRequest) return;
      setState(() {
        _versions = const [];
        _loadingVersions = false;
        _versionError = '无法获取版本列表，可直接输入版本号';
      });
    }
  }

  void _reloadVersions() {
    if (!_tool.supportsVersionInput) return;
    setState(() {
      _loadingVersions = true;
      _versionError = null;
    });
    _loadVersions();
  }

  Future<void> _loadDependencyVersions(_DependencyOption dependency) async {
    try {
      final entries = await ref
          .read(versionResolverProvider)
          .listVersions(dependency.tool, dependency.tool.defaultMirror);
      if (!mounted) return;
      setState(() {
        dependency.versions = entries;
        dependency.loading = false;
        dependency.error = null;
      });
    } catch (_) {
      if (!mounted) return;
      setState(() {
        dependency.versions = const [];
        dependency.loading = false;
        dependency.error = '无法获取版本列表';
      });
    }
  }

  VersionEntry? _findVersion(String text) {
    for (final entry in _versions) {
      if (entry.version == text) return entry;
    }
    return null;
  }

  bool _validateCustomUrl() {
    final needsUrl = _tool.hasMirrorChoice && _mirrorId == 'custom';
    if (!needsUrl) return true;
    final url = _customUrl.text.trim();
    final uri = Uri.tryParse(url);
    final valid = url.isNotEmpty &&
        uri != null &&
        (uri.scheme == 'http' || uri.scheme == 'https');
    setState(() {
      _urlError = valid ? null : '请输入合法的 http(s) 镜像地址';
    });
    return valid;
  }

  void _nextStep() {
    if (_steps[_step] == _InstallStep.mirror && !_validateCustomUrl()) return;
    setState(() => _step++);
  }

  void _previousStep() {
    if (_step == 0) return;
    setState(() => _step--);
  }

  @override
  Widget build(BuildContext context) {
    final theme = FluentTheme.of(context);
    final infos = ref.watch(toolchainsProvider).sortedInfos;
    final steps = _steps;
    final current = steps[_step];
    final isLast = _step == steps.length - 1;

    return ContentDialog(
      title: Text('安装 ${_tool.name}'),
      constraints: const BoxConstraints(maxWidth: 600),
      content: SizedBox(
        width: 500,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            _WizardHeader(
              labels: [for (final step in steps) _stepLabel(step)],
              currentIndex: _step,
            ),
            const SizedBox(height: 16),
            SizedBox(
              height: 300,
              child: SingleChildScrollView(
                child: _buildStep(current, theme, infos),
              ),
            ),
          ],
        ),
      ),
      actions: [
        Row(
          children: [
            Button(
              onPressed: () => Navigator.of(context).pop(),
              child: const Text('取消'),
            ),
            const Spacer(),
            if (_step > 0) ...[
              Button(onPressed: _previousStep, child: const Text('上一步')),
              const SizedBox(width: 8),
            ],
            FilledButton(
              onPressed: isLast ? _submit : _nextStep,
              child: Text(isLast ? '开始安装' : '下一步'),
            ),
          ],
        ),
      ],
    );
  }

  Widget _buildStep(
    _InstallStep step,
    FluentThemeData theme,
    List<ToolchainInfo> infos,
  ) {
    switch (step) {
      case _InstallStep.install:
        return _buildInstallStep(theme);
      case _InstallStep.mirror:
        return _buildMirrorStep(theme);
      case _InstallStep.extras:
        return _buildExtrasStep(theme, infos);
    }
  }

  /// 第一步：安装方式、版本与快捷方式。
  Widget _buildInstallStep(FluentThemeData theme) {
    final fixedVersion = !_tool.supportsVersionInput;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (_tool.installScopes.length > 1) ...[
          const Text('安装方式'),
          const SizedBox(height: 6),
          RadioGroup<InstallScope>(
            groupValue: _scope,
            onChanged: (value) {
              if (value != null) setState(() => _scope = value);
            },
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                for (final scope in _tool.installScopes)
                  Padding(
                    padding: const EdgeInsets.only(bottom: 4),
                    child: RadioButton(
                      value: scope,
                      content: Text(_methodLabel(scope)),
                    ),
                  ),
              ],
            ),
          ),
          const SizedBox(height: 16),
        ],
        Row(
          children: [
            const Text('版本'),
            if (!fixedVersion && _loadingVersions) ...[
              const SizedBox(width: 8),
              const SizedBox(
                width: 12,
                height: 12,
                child: ProgressRing(strokeWidth: 1.5),
              ),
            ],
            const Spacer(),
            if (!fixedVersion)
              Tooltip(
                message: '刷新版本列表',
                child: IconButton(
                  onPressed: _loadingVersions ? null : _reloadVersions,
                  icon: const Icon(FluentIcons.refresh, size: 14),
                ),
              ),
          ],
        ),
        const SizedBox(height: 6),
        if (fixedVersion)
          Text(
            '最新稳定版',
            style: TextStyle(color: theme.resources.textFillColorSecondary),
          )
        else ...[
          ComboBox<String>(
            value: _versionValue,
            isExpanded: true,
            items: [
              const ComboBoxItem<String>(
                value: '',
                child: Text('最新版本'),
              ),
              for (final entry in _versions)
                ComboBoxItem<String>(
                  value: entry.version,
                  child: Text(entry.version),
                ),
            ],
            onChanged: (value) {
              if (value == null) return;
              setState(() => _versionValue = value);
            },
          ),
          if (_versionError != null) ...[
            const SizedBox(height: 4),
            Text(
              _versionError!,
              style: TextStyle(fontSize: 12, color: Colors.orange),
            ),
          ] else if (!_loadingVersions && _versions.isNotEmpty) ...[
            const SizedBox(height: 4),
            Text(
              '共 ${_versions.length} 个版本',
              style: TextStyle(
                fontSize: 12,
                color: theme.resources.textFillColorSecondary,
              ),
            ),
          ],
        ],
        if (_tool.shortcut != null && _tool.shortcut!.desktop) ...[
          const SizedBox(height: 16),
          Checkbox(
            checked: _createDesktopShortcut,
            onChanged: (value) =>
                setState(() => _createDesktopShortcut = value ?? false),
            content: const Text('创建桌面快捷方式'),
          ),
        ],
      ],
    );
  }

  /// 第二步：下载源与包管理器软件源。
  Widget _buildMirrorStep(FluentThemeData theme) {
    final options = _tool.mirrorOptions;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (_tool.hasMirrorChoice) ...[
          const Text('下载源'),
          const SizedBox(height: 6),
          ComboBox<String>(
            value: _mirrorId,
            isExpanded: true,
            items: [
              for (final option in options)
                ComboBoxItem<String>(
                  value: option.id,
                  child: Text(option.isCustom ? '自定义镜像' : option.name),
                ),
            ],
            onChanged: (value) {
              if (value == null) return;
              _versionRequest++;
              setState(() {
                _mirrorId = value;
                _urlError = null;
              });
              if (value != 'custom' || _customUrl.text.trim().isNotEmpty) {
                _reloadVersions();
              }
            },
          ),
          if (_mirrorId == 'custom') ...[
            const SizedBox(height: 8),
            TextBox(
              controller: _customUrl,
              placeholder: 'https://mirror.example.com/${_tool.id}',
              onChanged: (_) {
                setState(() => _urlError = null);
                if (!_tool.supportsVersionInput) return;
                _versionRequest++;
                setState(() {
                  _versions = const [];
                  _versionValue = '';
                  _loadingVersions = false;
                  _versionError = null;
                });
              },
            ),
            if (_urlError != null) ...[
              const SizedBox(height: 4),
              Text(
                _urlError!,
                style: TextStyle(fontSize: 12, color: Colors.red),
              ),
            ],
          ],
        ],
        if (_tool.packageSources.isNotEmpty) ...[
          if (_tool.hasMirrorChoice) const SizedBox(height: 16),
          const Text('包管理器软件源'),
          const SizedBox(height: 6),
          ComboBox<String>(
            value: _packageSourceId,
            isExpanded: true,
            items: [
              const ComboBoxItem<String>(
                value: _noPackageSource,
                child: Text('不配置'),
              ),
              for (final source in _tool.packageSources)
                ComboBoxItem<String>(
                  value: source.id,
                  child: Text(source.name),
                ),
            ],
            onChanged: (value) {
              if (value == null) return;
              setState(() => _packageSourceId = value);
            },
          ),
        ],
      ],
    );
  }

  /// 第三步：依赖、可选组件、编辑器及其扩展。
  Widget _buildExtrasStep(FluentThemeData theme, List<ToolchainInfo> infos) {
    final toolExtensions = _extensionsForInstall(_tool);
    final editorExtensions = _editor == null
        ? const <ToolExtension>[]
        : _editorExtensionOptions(_editor!);
    final sections = <Widget>[
      if (_dependencies.isNotEmpty) _buildDependencySection(theme),
      if (_tool.addons.isNotEmpty) _buildAddonSection(),
      if (_editorCandidates.isNotEmpty)
        _buildEditorSection(theme, infos, editorExtensions),
      if (toolExtensions.isNotEmpty)
        _buildExtensionSection(theme, toolExtensions),
    ];
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        for (var index = 0; index < sections.length; index++) ...[
          if (index > 0) const SizedBox(height: 16),
          sections[index],
        ],
      ],
    );
  }

  Widget _buildDependencySection(FluentThemeData theme) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const Text('依赖'),
        const SizedBox(height: 6),
        for (final dependency in _dependencies) ...[
          Checkbox(
            checked: dependency.enabled,
            onChanged: (value) =>
                setState(() => dependency.enabled = value ?? false),
            content: Text('同时安装 ${dependency.tool.name}'),
          ),
          if (dependency.enabled) ...[
            const SizedBox(height: 4),
            Padding(
              padding: const EdgeInsets.only(left: 28),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Row(
                    children: [
                      Text(
                        '${dependency.tool.name} 版本',
                        style: TextStyle(
                          fontSize: 12,
                          color: theme.resources.textFillColorSecondary,
                        ),
                      ),
                      if (dependency.loading) ...[
                        const SizedBox(width: 8),
                        const SizedBox(
                          width: 12,
                          height: 12,
                          child: ProgressRing(strokeWidth: 1.5),
                        ),
                      ],
                    ],
                  ),
                  const SizedBox(height: 4),
                  if (dependency.tool.supportsVersionInput)
                    ComboBox<String>(
                      value: dependency.version,
                      isExpanded: true,
                      items: [
                        const ComboBoxItem<String>(
                          value: '',
                          child: Text('最新版本'),
                        ),
                        for (final entry in dependency.versions)
                          ComboBoxItem<String>(
                            value: entry.version,
                            child: Text(entry.version),
                          ),
                      ],
                      onChanged: (value) {
                        if (value == null) return;
                        setState(() => dependency.version = value);
                      },
                    )
                  else
                    Text(
                      '最新稳定版',
                      style: TextStyle(
                        color: theme.resources.textFillColorSecondary,
                      ),
                    ),
                  if (dependency.error != null) ...[
                    const SizedBox(height: 4),
                    Text(
                      dependency.error!,
                      style: TextStyle(
                        fontSize: 12,
                        color: Colors.orange,
                      ),
                    ),
                  ],
                  if (_extensionsForInstall(dependency.tool).isNotEmpty) ...[
                    const SizedBox(height: 8),
                    Text(
                      '${dependency.tool.name} 扩展',
                      style: TextStyle(
                        fontSize: 12,
                        color: theme.resources.textFillColorSecondary,
                      ),
                    ),
                    const SizedBox(height: 4),
                    for (final extension
                        in _extensionsForInstall(dependency.tool))
                      Checkbox(
                        checked: dependency.extensions.contains(extension.id),
                        onChanged: (value) => setState(() {
                          if (value ?? false) {
                            dependency.extensions.add(extension.id);
                          } else {
                            dependency.extensions.remove(extension.id);
                          }
                        }),
                        content: Text(extension.name),
                      ),
                  ],
                ],
              ),
            ),
          ],
        ],
      ],
    );
  }

  Widget _buildAddonSection() {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const Text('可选组件'),
        const SizedBox(height: 6),
        for (final addon in _tool.addons)
          Checkbox(
            checked: _addons.contains(addon.id),
            onChanged: (value) => setState(() {
              if (value ?? false) {
                _addons.add(addon.id);
              } else {
                _addons.remove(addon.id);
              }
            }),
            content: Text(addon.name),
          ),
      ],
    );
  }

  Widget _buildEditorSection(
    FluentThemeData theme,
    List<ToolchainInfo> infos,
    List<ToolExtension> editorExtensions,
  ) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const Text('编辑器'),
        const SizedBox(height: 6),
        ComboBox<String>(
          value: _editor?.id ?? '',
          isExpanded: true,
          items: [
            const ComboBoxItem<String>(
              value: '',
              child: Text('不使用编辑器'),
            ),
            for (final editor in _editorCandidates)
              ComboBoxItem<String>(
                value: editor.id,
                child: Text(
                  _editorInstalled(infos, editor)
                      ? editor.name
                      : '${editor.name}（未安装）',
                ),
              ),
          ],
          onChanged: (value) => _selectEditor(value ?? ''),
        ),
        if (_editor != null) ...[
          if (!_editorInstalled(infos, _editor!)) ...[
            const SizedBox(height: 6),
            Text(
              '${_editor!.name} 未安装，将同时安装',
              style: TextStyle(fontSize: 12, color: Colors.orange),
            ),
          ],
          if (editorExtensions.isNotEmpty) ...[
            const SizedBox(height: 8),
            Text(
              '${_editor!.name} 扩展',
              style: TextStyle(
                fontSize: 12,
                color: theme.resources.textFillColorSecondary,
              ),
            ),
            const SizedBox(height: 4),
            for (final extension in editorExtensions)
              Checkbox(
                checked: _editorExtensions.contains(extension.id),
                onChanged: (value) => setState(() {
                  if (value ?? false) {
                    _editorExtensions.add(extension.id);
                  } else {
                    _editorExtensions.remove(extension.id);
                  }
                }),
                content: Text(extension.name),
              ),
          ],
        ],
      ],
    );
  }

  Widget _buildExtensionSection(
    FluentThemeData theme,
    List<ToolExtension> extensions,
  ) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(_tool.isEditor ? '语言包' : '扩展'),
        const SizedBox(height: 6),
        for (final extension in extensions)
          Checkbox(
            checked: _extensions.contains(extension.id),
            onChanged: (value) => setState(() {
              if (value ?? false) {
                _extensions.add(extension.id);
              } else {
                _extensions.remove(extension.id);
              }
            }),
            content: Text(extension.name),
          ),
      ],
    );
  }

  Future<void> _submit() async {
    final tool = _tool;
    if (!_validateCustomUrl()) {
      final mirrorIndex = _steps.indexOf(_InstallStep.mirror);
      if (mirrorIndex >= 0) setState(() => _step = mirrorIndex);
      return;
    }

    final navigator = Navigator.of(context);
    final mirror = _mirror;
    final packageSource = _selectedPackageSource;
    // 主工具无软件源时沿用全局开关，决定依赖与编辑器是否配置镜像。
    final configureSources = packageSource != null ||
        (tool.packageSources.isEmpty &&
            ref.read(settingsProvider).configureMirrorEnv);

    await ref.read(settingsProvider.notifier).update(
          (settings) => settings.copyWith(
            // 仅单一安装范围的工具不覆盖用户默认设置。
            defaultScope: tool.installScopes.length > 1 ? _scope : null,
            configureMirrorEnv:
                tool.packageSources.isEmpty ? null : packageSource != null,
          ),
        );

    final version = _versionValue.trim();
    final selected = _findVersion(version);
    final editor = _editor;
    final editorExtensions = _editorExtensions.toList();

    // 先入队依赖，保证主工具安装时依赖已就绪（任务队列按顺序执行）。
    for (final dependency in _dependencies) {
      if (!dependency.enabled) continue;
      final scopes = dependency.tool.installScopes;
      final scope =
          scopes.isEmpty || scopes.contains(_scope) ? _scope : scopes.first;
      ref.read(toolchainsProvider.notifier).install(
            tool: dependency.tool,
            scope: scope,
            mirror: dependency.tool.defaultMirror,
            packageSource:
                configureSources ? dependency.tool.defaultPackageSource : null,
            version: dependency.version.isEmpty ? null : dependency.version,
            downloadUrl: dependency.selectedVersion?.downloadUrl,
            extensions: dependency.extensions.toList(),
          );
    }

    if (editor != null &&
        !(ref.read(toolchainsProvider).infoFor(editor.id)?.isInstalled ??
            false)) {
      ref.read(toolchainsProvider.notifier).install(
            tool: editor,
            scope: _scope,
            mirror: editor.defaultMirror,
            packageSource: configureSources ? editor.defaultPackageSource : null,
            extensions: [
              for (final extension in editor.extensions)
                if (_isLanguagePack(extension) && extension.defaultEnabled)
                  extension.id,
            ],
            createDesktopShortcut: editor.shortcut?.desktop ?? false,
          );
    }

    ref.read(toolchainsProvider.notifier).install(
          tool: tool,
          scope: _scope,
          mirror: mirror,
          packageSource: packageSource,
          version: version.isEmpty ? null : version,
          downloadUrl: selected?.downloadUrl,
          extensions: _extensions.toList(),
          addons: _addons,
          editor: editor,
          editorExtensions: editorExtensions,
          createDesktopShortcut: tool.shortcut != null &&
              tool.shortcut!.desktop &&
              _createDesktopShortcut,
        );

    navigator.pop();
  }
}

/// 顶部步骤指示。
class _WizardHeader extends StatelessWidget {
  const _WizardHeader({required this.labels, required this.currentIndex});

  final List<String> labels;
  final int currentIndex;

  @override
  Widget build(BuildContext context) {
    final theme = FluentTheme.of(context);
    final activeColor = theme.accentColor.defaultBrushFor(theme.brightness);
    final inactiveColor = theme.resources.dividerStrokeColorDefault;
    final secondary = theme.resources.textFillColorSecondary;
    return Row(
      children: [
        for (var index = 0; index < labels.length; index++) ...[
          if (index > 0)
            Expanded(
              child: Container(
                height: 1,
                margin: const EdgeInsets.symmetric(horizontal: 8),
                color: index <= currentIndex ? activeColor : inactiveColor,
              ),
            ),
          Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Container(
                width: 20,
                height: 20,
                alignment: Alignment.center,
                decoration: BoxDecoration(
                  shape: BoxShape.circle,
                  color: index <= currentIndex ? activeColor : null,
                  border: Border.all(
                    color: index <= currentIndex ? activeColor : inactiveColor,
                  ),
                ),
                child: Text(
                  '${index + 1}',
                  style: TextStyle(
                    fontSize: 11,
                    color: index <= currentIndex ? Colors.white : secondary,
                  ),
                ),
              ),
              const SizedBox(width: 6),
              Text(
                labels[index],
                style: TextStyle(
                  fontSize: 12,
                  fontWeight:
                      index == currentIndex ? FontWeight.w600 : FontWeight.normal,
                  color: index == currentIndex ? null : secondary,
                ),
              ),
            ],
          ),
        ],
      ],
    );
  }
}

/// 安装对话框中可一并安装的依赖工具及其版本、扩展选择。
class _DependencyOption {
  _DependencyOption(this.tool);

  final ToolDefinition tool;
  bool enabled = true;
  String version = '';
  List<VersionEntry> versions = const [];
  bool loading = false;
  String? error;
  Set<String> extensions = {};

  VersionEntry? get selectedVersion {
    for (final entry in versions) {
      if (entry.version == version) return entry;
    }
    return null;
  }
}
