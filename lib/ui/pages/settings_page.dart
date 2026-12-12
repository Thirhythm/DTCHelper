import 'package:fluent_ui/fluent_ui.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../core/models/tool_definition.dart';
import '../../core/system/data_paths.dart';
import '../../core/system/format.dart';
import '../../providers/app_providers.dart';
import '../../providers/settings_provider.dart';
import '../../providers/task_queue_provider.dart';
import '../../providers/toolchains_provider.dart';

class SettingsPage extends ConsumerStatefulWidget {
  const SettingsPage({super.key});

  @override
  ConsumerState<SettingsPage> createState() => _SettingsPageState();
}

class _SettingsPageState extends ConsumerState<SettingsPage> {
  int? _cacheSize;

  @override
  void initState() {
    super.initState();
    _loadCacheSize();
  }

  @override
  Widget build(BuildContext context) {
    final settings = ref.watch(settingsProvider);
    final openDirectory = ref.read(openDirectoryProvider);
    final busy = ref.watch(taskQueueProvider.select((state) => state.isBusy));
    ref.listen<TaskQueueState>(taskQueueProvider, (previous, next) {
      if (previous?.isBusy == true && !next.isBusy) _loadCacheSize();
    });
    return ScaffoldPage(
      padding: const EdgeInsets.fromLTRB(24, 12, 24, 0),
      header: const PageHeader(title: Text('设置')),
      content: SingleChildScrollView(
        padding: const EdgeInsets.only(top: 8, bottom: 24),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            _Section(
              title: '安装偏好',
              children: [
                RadioGroup<InstallScope>(
                  groupValue: settings.defaultScope,
                  onChanged: (value) {
                    if (value != null) {
                      _update((settings) => settings.copyWith(defaultScope: value));
                    }
                  },
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      RadioButton(
                        value: InstallScope.user,
                        content: Text(InstallScope.user.label),
                      ),
                      const SizedBox(height: 4),
                      RadioButton(
                        value: InstallScope.system,
                        content: Text(InstallScope.system.label),
                      ),
                    ],
                  ),
                ),
                const SizedBox(height: 8),
                Checkbox(
                  checked: settings.configureMirrorEnv,
                  onChanged: (value) => _update(
                    (settings) => settings.copyWith(configureMirrorEnv: value ?? false),
                  ),
                  content: const Text('默认配置包管理器软件源'),
                ),
              ],
            ),
            const SizedBox(height: 12),
            _Section(
              title: '工具链配置',
              children: [
                Row(
                  children: [
                    Button(
                      onPressed: _reloadTools,
                      child: const Text('重新加载配置'),
                    ),
                    const SizedBox(width: 8),
                    Button(
                      onPressed: () => openDirectory(DataPaths.toolConfigsDir),
                      child: const Text('打开配置目录'),
                    ),
                  ],
                ),
              ],
            ),
            const SizedBox(height: 12),
            _Section(
              title: '下载缓存',
              children: [
                Row(
                  children: [
                    Expanded(
                      child: Text(
                        _cacheSize == null
                            ? '统计中…'
                            : _cacheSize == 0
                                ? '缓存为空'
                                : '已占用 ${formatBytes(_cacheSize!)}',
                        style: const TextStyle(fontSize: 12),
                      ),
                    ),
                    Button(
                      onPressed: busy ? null : _clearCache,
                      child: const Text('清除缓存'),
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                ToggleSwitch(
                  checked: settings.autoClearDownloadCache,
                  onChanged: (value) => _update(
                    (settings) => settings.copyWith(autoClearDownloadCache: value),
                  ),
                  content: const Text('任务结束后自动清除缓存'),
                ),
              ],
            ),
            const SizedBox(height: 12),
            _Section(
              title: '本地目录',
              children: [
                _PathRow(
                  label: '配置目录',
                  path: DataPaths.root,
                  onOpen: () => openDirectory(DataPaths.root),
                ),
                _PathRow(
                  label: '工具链配置',
                  path: DataPaths.toolConfigsDir,
                  onOpen: () => openDirectory(DataPaths.toolConfigsDir),
                ),
                _PathRow(
                  label: '流程目录',
                  path: DataPaths.flowsDir,
                  onOpen: () => openDirectory(DataPaths.flowsDir),
                ),
                _PathRow(
                  label: '下载缓存',
                  path: DataPaths.downloadsDir,
                  onOpen: () => openDirectory(DataPaths.downloadsDir),
                ),
                _PathRow(
                  label: '受管工具链',
                  path: DataPaths.toolchainsDir,
                  onOpen: () => openDirectory(DataPaths.toolchainsDir),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }

  void _update(AppSettings Function(AppSettings settings) change) {
    ref.read(settingsProvider.notifier).update(change);
  }

  Future<void> _loadCacheSize() async {
    final size = await DataPaths.downloadsCacheSize();
    if (!mounted) return;
    setState(() => _cacheSize = size);
  }

  Future<void> _clearCache() async {
    await DataPaths.clearDownloadsCache();
    if (!mounted) return;
    setState(() => _cacheSize = 0);
  }

  Future<void> _reloadTools() async {
    final result = await ref.read(toolchainsProvider.notifier).reloadConfig();
    if (!mounted) return;
    final content = result.issues.isEmpty
        ? '已加载 ${result.toolCount} 个工具链配置。'
        : '已加载 ${result.toolCount} 个工具链，'
            '${result.issues.length} 个配置被跳过：\n\n${result.issues.join('\n')}';
    await showDialog<void>(
      context: context,
      builder: (context) => ContentDialog(
        title: const Text('工具链配置'),
        content: SizedBox(
          width: 560,
          child: SingleChildScrollView(child: SelectableText(content)),
        ),
        actions: [
          Button(
            onPressed: () => Navigator.of(context).pop(),
            child: const Text('关闭'),
          ),
        ],
      ),
    );
  }
}

class _Section extends StatelessWidget {
  const _Section({required this.title, required this.children});

  final String title;
  final List<Widget> children;

  @override
  Widget build(BuildContext context) {
    return Card(
      padding: const EdgeInsets.fromLTRB(16, 14, 16, 14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(title, style: const TextStyle(fontWeight: FontWeight.w600)),
          const SizedBox(height: 8),
          const Divider(),
          ...children,
        ],
      ),
    );
  }
}

class _PathRow extends StatelessWidget {
  const _PathRow({required this.label, required this.path, required this.onOpen});

  final String label;
  final String path;
  final VoidCallback onOpen;

  @override
  Widget build(BuildContext context) {
    final secondary = FluentTheme.of(context).resources.textFillColorSecondary;
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 5),
      child: Row(
        children: [
          SizedBox(width: 90, child: Text(label, style: TextStyle(fontSize: 12, color: secondary))),
          Expanded(
            child: SelectableText(path, maxLines: 1, style: const TextStyle(fontSize: 12)),
          ),
          Tooltip(
            message: '打开目录',
            child: IconButton(
              onPressed: onOpen,
              icon: const Icon(FluentIcons.folder, size: 14),
            ),
          ),
        ],
      ),
    );
  }
}
