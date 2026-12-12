import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../core/installer/install_service.dart';
import '../core/installer/uninstall_service.dart';
import '../core/models/mirror.dart';
import '../core/models/tool_definition.dart';
import '../core/models/toolchain_info.dart';
import '../core/registry/tool_registry.dart';
import '../core/tasks/task.dart';
import 'app_providers.dart';
import 'settings_provider.dart';
import 'task_queue_provider.dart';

/// 工具链检测结果快照。
class ToolchainsState {
  const ToolchainsState({this.toolchains = const [], this.detecting = false});

  final List<ToolchainInfo> toolchains;
  final bool detecting;

  ToolchainInfo? infoFor(String toolId) {
    for (final info in toolchains) {
      if (info.definition.id == toolId) return info;
    }
    return null;
  }

  /// 按注册表顺序补齐所有工具，未检测的显示为“检测中”。
  List<ToolchainInfo> get sortedInfos => [
        for (final tool in ToolRegistry.tools)
          infoFor(tool.id) ??
              ToolchainInfo(
                definition: tool,
                state: ToolchainState.checking,
                message: '检测中…',
              ),
      ];
}

/// 工具链检测状态与安装入口。
class ToolchainsNotifier extends Notifier<ToolchainsState> {
  Future<void>? _refreshing;

  @override
  ToolchainsState build() => const ToolchainsState();

  Future<void> refresh() {
    final existing = _refreshing;
    if (existing != null) return existing;
    final future = _doRefresh().whenComplete(() => _refreshing = null);
    _refreshing = future;
    return future;
  }

  Future<void> _doRefresh() async {
    state = ToolchainsState(toolchains: state.toolchains, detecting: true);
    List<ToolchainInfo>? results;
    try {
      // 定位与版本探测分阶段回调，先展示可执行文件位置，再逐步补全版本。
      results = await ref.read(toolDetectorProvider).detectAll(
            onResult: (info) {
              if (!ref.mounted) return;
              state = ToolchainsState(
                toolchains: [
                  for (final existing in state.toolchains)
                    if (existing.definition.id != info.definition.id) existing,
                  info,
                ],
                detecting: true,
              );
            },
          );
    } catch (_) {
      // 检测失败时保留上一次结果，避免未处理异常中断界面。
    } finally {
      if (ref.mounted) {
        state = ToolchainsState(
          toolchains: results ?? state.toolchains,
          detecting: false,
        );
      }
    }
  }

  /// 重新加载工具链 YAML 配置并刷新检测。
  Future<ToolConfigLoadResult> reloadConfig() async {
    final result = await ToolRegistry.load();
    state = const ToolchainsState();
    await refresh();
    return result;
  }

  BackgroundTask install({
    required ToolDefinition tool,
    required InstallScope scope,
    required MirrorOption mirror,
    PackageSource? packageSource,
    String? version,
    String? downloadUrl,
    List<String> extensions = const [],
    Set<String> addons = const {},
    ToolDefinition? editor,
    List<String> editorExtensions = const [],
    bool createDesktopShortcut = false,
  }) {
    return ref.read(taskQueueProvider.notifier).enqueue(
      title: '安装 ${tool.name}（${scope.label}）',
      meta: {'toolId': tool.id},
      action: (context) async {
        final installedVersion = await ref.read(installServiceProvider).install(
              InstallRequest(
                tool: tool,
                scope: scope,
                mirror: mirror,
                packageSource: packageSource,
                version: version,
                downloadUrl: downloadUrl,
                extensions: extensions,
                addons: addons,
                editor: editor,
                editorExtensions: editorExtensions,
                createDesktopShortcut: createDesktopShortcut,
              ),
              context,
            );
        context.progress(0.98, '刷新检测结果');
        await refresh();

        try {
          await ref.read(settingsProvider.notifier).update(
                (settings) => settings.copyWith(
                  installs: {
                    ...settings.installs,
                    tool.id: InstallRecord(
                      scope: scope,
                      version: installedVersion,
                      installedAt: DateTime.now(),
                    ),
                  },
                ),
              );
        } catch (error) {
          context.warning('保存安装记录失败：$error');
        }
      },
    );
  }

  /// 卸载本应用安装的工具，成功后移除安装记录。
  BackgroundTask uninstall({
    required ToolDefinition tool,
    required InstallScope scope,
    String? version,
  }) {
    return ref.read(taskQueueProvider.notifier).enqueue(
      title: '卸载 ${tool.name}（${scope.label}）',
      meta: {'toolId': tool.id},
      action: (context) async {
        await ref.read(uninstallServiceProvider).uninstall(
              UninstallRequest(tool: tool, scope: scope, version: version),
              context,
            );
        context.progress(0.98, '刷新检测结果');
        await refresh();

        try {
          await ref.read(settingsProvider.notifier).update(
                (settings) => settings.copyWith(
                  installs: {...settings.installs}..remove(tool.id),
                ),
              );
        } catch (error) {
          context.warning('清除安装记录失败：$error');
        }
      },
    );
  }
}

final toolchainsProvider = NotifierProvider<ToolchainsNotifier, ToolchainsState>(
  ToolchainsNotifier.new,
);
