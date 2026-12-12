import 'dart:ui' show Size;

import 'package:dtchelper/app.dart';
import 'package:dtchelper/core/installer/version_resolver.dart';
import 'package:dtchelper/core/models/mirror.dart';
import 'package:dtchelper/core/models/tool_definition.dart';
import 'package:dtchelper/core/models/toolchain_info.dart';
import 'package:dtchelper/core/registry/tool_registry.dart';
import 'package:dtchelper/core/system/download_client.dart';
import 'package:dtchelper/providers/app_providers.dart';
import 'package:dtchelper/providers/settings_provider.dart';
import 'package:dtchelper/providers/toolchains_provider.dart';
import 'package:dtchelper/ui/widgets/tool_card.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('首页仅展示本应用安装的工具链，安装页与设置页可渲染', (tester) async {
    tester.view.physicalSize = const Size(1360, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final loadResult = await tester.runAsync(ToolRegistry.load);
    expect(
      loadResult!.issues,
      isEmpty,
      reason: loadResult.issues.map((issue) => issue.toString()).join('\n'),
    );
    expect(loadResult.toolCount, 48);

    // 模拟检测结果：Node.js 已安装、Flutter 可升级，其余未安装。
    final installs = <String, InstallRecord>{};
    final infos = <ToolchainInfo>[];
    for (final tool in ToolRegistry.tools) {
      final installed = tool.id == 'node' || tool.id == 'flutter';
      infos.add(
        ToolchainInfo(
          definition: tool,
          state: tool.id == 'node'
              ? ToolchainState.installed
              : (tool.id == 'flutter'
                  ? ToolchainState.outdated
                  : ToolchainState.missing),
          version: installed ? '1.2.3' : null,
          executablePath: installed ? r'C:\Program Files\Fake\bin\tool.exe' : null,
          source: installed ? '受管安装（用户级）' : null,
        ),
      );
      if (installed) {
        installs[tool.id] = InstallRecord(
          scope: InstallScope.user,
          version: '1.2.3',
          installedAt: DateTime(2026, 1, 1),
        );
      }
    }

    await tester.pumpWidget(
      ProviderScope(
        overrides: [
          settingsProvider.overrideWith(
            () => _FakeSettingsNotifier(AppSettings(installs: installs)),
          ),
          toolchainsProvider.overrideWith(
            () => _FakeToolchainsNotifier(ToolchainsState(toolchains: infos)),
          ),
          versionResolverProvider.overrideWithValue(_FakeVersionResolver()),
        ],
        child: const DtcHelperApp(),
      ),
    );
    await tester.pump(const Duration(milliseconds: 120));

    expect(find.text('已配置工具链'), findsOneWidget);
    expect(find.text('Node.js'), findsOneWidget);
    expect(find.text('Flutter'), findsOneWidget);
    expect(find.text('Visual Studio Code'), findsNothing);
    expect(find.text('升级'), findsOneWidget);
    expect(find.text('后台任务：空闲'), findsOneWidget);

    await tester.tap(find.text('工具链安装'));
    await tester.pumpAndSettle();
    expect(find.text('Node.js'), findsOneWidget);
    expect(find.text('Visual Studio Code'), findsOneWidget);
    expect(find.text('自定义流程'), findsOneWidget);

    final pythonCard = find.ancestor(
      of: find.text('Python'),
      matching: find.byType(ToolCard),
    );
    final installButton = find.descendant(
      of: pythonCard,
      matching: find.text('安装'),
    );
    await tester.ensureVisible(installButton);
    await tester.pumpAndSettle();
    await tester.tap(installButton);
    await tester.pumpAndSettle();
    expect(find.text('安装配置'), findsOneWidget);
    expect(find.text('安装方式'), findsOneWidget);
    expect(find.text('下一步'), findsOneWidget);
    await tester.tap(find.text('下一步'));
    await tester.pumpAndSettle();
    expect(find.text('镜像配置'), findsOneWidget);
    expect(find.text('下载源'), findsOneWidget);
    expect(find.text('包管理器软件源'), findsOneWidget);
    await tester.tap(find.text('下一步'));
    await tester.pumpAndSettle();
    expect(find.text('扩展选项'), findsOneWidget);
    expect(find.text('不使用编辑器'), findsOneWidget);
    expect(find.text('开始安装'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();

    final gradleCard = find.ancestor(
      of: find.text('Gradle'),
      matching: find.byType(ToolCard),
    );
    final gradleInstall = find.descendant(
      of: gradleCard,
      matching: find.text('安装'),
    );
    await tester.ensureVisible(gradleInstall);
    await tester.pumpAndSettle();
    await tester.tap(gradleInstall);
    await tester.pumpAndSettle();
    await tester.tap(find.text('下一步'));
    await tester.pumpAndSettle();
    expect(find.text('下载源'), findsOneWidget);
    await tester.tap(find.text('下一步'));
    await tester.pumpAndSettle();
    expect(find.text('依赖'), findsOneWidget);
    expect(find.text('同时安装 JDK'), findsOneWidget);
    await tester.tap(find.text('取消'));
    await tester.pumpAndSettle();

    await tester.ensureVisible(find.text('自定义流程'));
    await tester.tap(find.text('自定义流程'));
    await tester.pumpAndSettle();
    expect(find.text('导入 YAML'), findsOneWidget);

    await tester.tap(find.text('设置'));
    await tester.pumpAndSettle();
    expect(find.text('镜像源'), findsNothing);
    expect(find.text('安装偏好'), findsOneWidget);
    expect(find.text('本地目录'), findsOneWidget);

    expect(tester.takeException(), isNull);
  });
}

class _FakeSettingsNotifier extends SettingsNotifier {
  _FakeSettingsNotifier(this._initial);

  final AppSettings _initial;

  @override
  AppSettings build() => _initial;

  @override
  Future<void> save() async {}
}

class _FakeToolchainsNotifier extends ToolchainsNotifier {
  _FakeToolchainsNotifier(this._initial);

  final ToolchainsState _initial;

  @override
  ToolchainsState build() => _initial;

  @override
  Future<void> refresh() async {}
}

class _FakeVersionResolver extends VersionResolver {
  _FakeVersionResolver() : super(const DownloadClient());

  @override
  Future<List<VersionEntry>> listVersions(
    ToolDefinition tool,
    MirrorOption mirror,
  ) async =>
      const [];
}
