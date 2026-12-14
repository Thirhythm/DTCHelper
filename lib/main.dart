import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'app.dart';
import 'core/registry/tool_registry.dart';
import 'core/system/data_paths.dart';
import 'providers/flows_provider.dart';
import 'providers/settings_provider.dart';
import 'providers/toolchains_provider.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  final container = ProviderContainer();
  // 启动阶段任一步失败都不应阻止界面显示；三者互不依赖，并行执行以缩短首帧等待。
  await Future.wait<void>([
    _guard(DataPaths.ensure()),
    _guard(ToolRegistry.load()),
    _guard(container.read(settingsProvider.notifier).load()),
  ]);
  runApp(
    UncontrolledProviderScope(
      container: container,
      child: const DtcHelperApp(),
    ),
  );
  // 首帧绘制后再加载用户流程与开始检测，避免阻塞窗口显示。
  unawaited(_guard(container.read(flowsProvider.notifier).load()));
  unawaited(_guard(container.read(toolchainsProvider.notifier).refresh()));
}

Future<void> _guard(Future<void> future) async {
  try {
    await future;
  } catch (_) {}
}
