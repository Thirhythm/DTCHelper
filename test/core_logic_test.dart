import 'dart:convert';

import 'package:dtchelper/core/flow/flow_config.dart';
import 'package:dtchelper/core/installer/version_resolver.dart';
import 'package:dtchelper/core/models/tool_definition.dart';
import 'package:dtchelper/core/registry/tool_registry.dart';
import 'package:dtchelper/core/system/download_client.dart';
import 'package:dtchelper/providers/flows_provider.dart';
import 'package:dtchelper/providers/settings_provider.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  setUpAll(() async {
    TestWidgetsFlutterBinding.ensureInitialized();
    await ToolRegistry.load();
  });

  group('VersionUtils', () {
    test('比较版本号', () {
      expect(VersionUtils.compare('22.18.0', '22.17.9'), greaterThan(0));
      expect(VersionUtils.compare('3.13.7', '3.13.7'), 0);
      expect(VersionUtils.compare('21.0.8+9', '21.0.9'), lessThan(0));
      expect(VersionUtils.compare('21.0.12.1+1', '21.0.12+8'), greaterThan(0));
      expect(VersionUtils.compare('21.0.9+10', '21.0.9+9'), greaterThan(0));
      expect(VersionUtils.compare('2026.3.0.1', '2026.3'), greaterThan(0));
    });

    test('比较主次版本', () {
      expect(VersionUtils.sameMajorMinor('21.0.8+9', '21.0.2'), isTrue);
      expect(VersionUtils.sameMajorMinor('22.18.0', '24.1.0'), isFalse);
    });
  });

  group('FlowParser / FlowValidator', () {
    test('合法流程通过校验', () {
      const yaml = r'''
schema: 1
name: 示例流程
variables:
  target: ${TEMP}/demo
steps:
  - name: 创建目录
    type: mkdir
    path: ${target}
  - name: 执行命令
    type: run
    command: cmd
    args: [/c, echo, hello]
    allowFailure: true
''';
      final flow = FlowParser.parse(yaml, id: 'test');
      expect(
        flow.hasErrors,
        isFalse,
        reason: flow.issues.map((issue) => issue.message).join('\n'),
      );
      expect(flow.steps.length, 2);
      expect(flow.steps.first.type, 'mkdir');
    });

    test('未定义变量被识别', () {
      const yaml = r'''
schema: 1
name: 错误流程
steps:
  - type: mkdir
    path: ${NOT_DEFINED_VAR}
''';
      final flow = FlowParser.parse(yaml, id: 'test');
      expect(flow.hasErrors, isTrue);
      expect(
        flow.issues.any((issue) => issue.message.contains('NOT_DEFINED_VAR')),
        isTrue,
      );
    });

    test('缺少必填字段与非法类型被识别', () {
      const yaml = '''
schema: 1
name: 错误流程
steps:
  - type: download
    url: https://example.com/file.zip
  - type: shell
    command: whoami
''';
      final flow = FlowParser.parse(yaml, id: 'test');
      expect(flow.hasErrors, isTrue);
      expect(
        flow.issues.any((issue) => issue.message.contains('dest')),
        isTrue,
      );
      expect(
        flow.issues.any((issue) => issue.message.contains('不受支持')),
        isTrue,
      );
    });
  });

  test('内置示例流程全部通过校验', () async {
    final container = ProviderContainer.test();
    await container.read(flowsProvider.notifier).load();
    final builtins = container
        .read(flowsProvider)
        .where((flow) => flow.builtin)
        .toList();
    expect(builtins, isNotEmpty);
    for (final flow in builtins) {
      expect(
        flow.isValid,
        isTrue,
        reason: flow.issues.map((issue) => issue.message).join('; '),
      );
    }
  });

  test('工具链 YAML 配置全部加载成功', () {
    expect(
      ToolRegistry.issues,
      isEmpty,
      reason: ToolRegistry.issues.map((issue) => issue.toString()).join('\n'),
    );
    expect(ToolRegistry.tools.length, 48);
    expect(ToolRegistry.byId('ruby'), isNotNull);
    expect(ToolRegistry.byId('godot'), isNotNull);
    expect(ToolRegistry.byId('android-studio'), isNotNull);
    expect(ToolRegistry.byId('visualstudio'), isNotNull);
    expect(ToolRegistry.byId('visualstudio-2022'), isNotNull);
    expect(ToolRegistry.byId('flutter'), isNotNull);
    expect(ToolRegistry.byId('node'), isNotNull);
    expect(ToolRegistry.byId('idea'), isNotNull);
    expect(ToolRegistry.byId('pycharm'), isNotNull);
    expect(ToolRegistry.byId('sublime'), isNotNull);
    expect(ToolRegistry.byId('neovim'), isNotNull);
    expect(ToolRegistry.byId('eclipse'), isNotNull);
    expect(ToolRegistry.byId('trae-cn'), isNotNull);
    expect(ToolRegistry.byId('dev-cpp'), isNotNull);
  });

  test('Ruby 采用便携解压安装并提供 MSYS2 附加组件', () {
    final ruby = ToolRegistry.byId('ruby')!;
    expect(ruby.installFor(InstallScope.user)?.mode, InstallMode.portable);
    expect(ruby.managedBinRelative, 'bin');
    expect(ruby.hasVersionList, isTrue);
    final devkit = ruby.addons.firstWhere((addon) => addon.id == 'devkit');
    expect(devkit.isScript, isTrue);
    expect(devkit.target, isNull);
  });

  test('Godot 提供导出模板附加项', () {
    final godot = ToolRegistry.byId('godot')!;
    expect(godot.category, ToolCategory.gameEngine);
    expect(godot.addons.map((addon) => addon.id), contains('export-templates'));
    expect(godot.addons.first.defaultEnabled, isTrue);
    expect(godot.addons.first.target, contains('export_templates'));
  });

  test('开发环境声明可一并安装的运行依赖', () {
    expect(ToolRegistry.byId('maven')!.requires, contains('jdk'));
    expect(ToolRegistry.byId('gradle')!.requires, contains('jdk'));
    expect(ToolRegistry.byId('spring-boot')!.requires, contains('jdk'));
    expect(ToolRegistry.byId('electron')!.requires, contains('node'));
    expect(
      ToolRegistry.byId('tauri')!.requires,
      containsAll(<String>['node', 'rust']),
    );
    for (final tool in ToolRegistry.tools) {
      for (final id in tool.requires) {
        expect(ToolRegistry.byId(id), isNotNull, reason: '${tool.id} -> $id');
      }
    }
  });

  test('Flutter 仅支持用户级安装', () {
    final flutter = ToolRegistry.byId('flutter')!;
    expect(flutter.installScopes, [InstallScope.user]);
    expect(flutter.installFor(InstallScope.system), isNull);
  });

  test('工具配置均包含可用的下载源', () {
    for (final tool in ToolRegistry.tools) {
      expect(tool.mirrors, isNotEmpty, reason: tool.id);
      expect(
        tool.defaultMirror.baseUrl.startsWith('https://'),
        isTrue,
        reason: tool.id,
      );
      expect(
        tool.mirrors.any((option) => option.isCustom),
        isFalse,
        reason: tool.id,
      );
    }
  });

  test('仅单一官方源的工具不展示镜像源选择', () {
    final vscode = ToolRegistry.byId('vscode');
    expect(vscode, isNotNull);
    expect(vscode!.hasMirrorChoice, isFalse);
    expect(vscode.mirrorOptions.length, 1);
    expect(ToolRegistry.byId('node')!.hasMirrorChoice, isTrue);
  });

  test('TRAE CN 版本源可解析下载地址字段', () {
    final trae = ToolRegistry.byId('trae-cn');
    expect(trae, isNotNull);
    expect(trae!.version.sources.first.downloadField, 'url');
    expect(trae.supportsVersionInput, isFalse);
  });

  test('工具版本列表配置', () {
    expect(ToolRegistry.byId('node')!.hasVersionList, isTrue);
    expect(ToolRegistry.byId('vscode')!.supportsVersionInput, isTrue);
    expect(ToolRegistry.byId('mingw')!.supportsVersionInput, isTrue);
    expect(ToolRegistry.byId('sublime')!.supportsVersionInput, isFalse);
  });

  group('编辑器扩展按语言配置', () {
    test('本地化扩展与语言扩展合并', () {
      final vscode = ToolRegistry.byId('vscode')!;
      final pythonExtensions = vscode.extensionsFor('python').map((e) => e.id);
      expect(pythonExtensions, contains('ms-python.python'));
      expect(
        pythonExtensions,
        contains('ms-ceintl.vscode-language-pack-zh-hans'),
      );
      expect(vscode.hasExtensionsFor('python'), isTrue);
      expect(vscode.hasExtensionsFor('docker'), isFalse);
    });

    test('仅列出配置了该语言扩展的编辑器', () {
      final pythonEditors = [
        for (final tool in ToolRegistry.tools)
          if (tool.isEditor && tool.hasExtensionsFor('python')) tool.id,
      ];
      expect(pythonEditors, containsAll(['vscode', 'pycharm']));
      expect(pythonEditors, isNot(contains('idea')));
      expect(pythonEditors, isNot(contains('neovim')));

      final javaEditors = [
        for (final tool in ToolRegistry.tools)
          if (tool.isEditor && tool.hasExtensionsFor('jdk')) tool.id,
      ];
      expect(javaEditors, containsAll(['vscode', 'idea']));
      expect(javaEditors, isNot(contains('pycharm')));
    });

    test('未声明 languages 的扩展对所有语言生效', () {
      final vscode = ToolRegistry.byId('vscode')!;
      expect(
        vscode.extensionsFor('node').map((e) => e.id),
        contains('ms-ceintl.vscode-language-pack-zh-hans'),
      );
      expect(vscode.hasExtensionsFor('docker'), isFalse);
    });

    test('JetBrains IDE 使用 installPlugins 安装扩展', () {
      final pycharm = ToolRegistry.byId('pycharm')!;
      expect(pycharm.extensionArgs, ['installPlugins', '{{id}}']);
      expect(
        pycharm.extensionsFor('python').map((e) => e.id),
        contains('com.intellij.zh'),
      );

      final idea = ToolRegistry.byId('idea')!;
      expect(idea.extensionArgs, ['installPlugins', '{{id}}']);
      expect(
        idea.extensionsFor('jdk').map((e) => e.id),
        contains('com.intellij.zh'),
      );

      // VS Code 未声明参数时回退到 --install-extension。
      expect(ToolRegistry.byId('vscode')!.extensionArgs, isEmpty);
    });
  });

  group('VersionResolver 版本列表', () {
    test('Node 过滤预发布版本并按版本倒序', () async {
      final tool = ToolRegistry.byId('node')!;
      final resolver = VersionResolver(
        _FakeDownloads({
          'https://npmmirror.com/mirrors/node/index.json': jsonEncode([
            {'version': 'v22.18.0', 'lts': 'Jod'},
            {'version': 'v23.1.0', 'lts': false},
            {'version': 'v24.0.0-rc.1', 'lts': false},
            {'version': 'v20.0.0', 'lts': 'Iron'},
          ]),
        }),
      );
      final entries = await resolver.listVersions(tool, tool.defaultMirror);
      expect(entries.map((entry) => entry.version), ['23.1.0', '22.18.0', '20.0.0']);
    });

    test('XML 前缀列表（Dart）', () async {
      final tool = ToolRegistry.byId('dart')!;
      final resolver = VersionResolver(
        _FakeDownloads({
          'https://storage.googleapis.com/dart-archive?prefix=channels/stable/release/&delimiter=/':
              '<ListBucketResult><CommonPrefixes><Prefix>channels/stable/release/3.13.7/</Prefix></CommonPrefixes>'
                  '<CommonPrefixes><Prefix>channels/stable/release/3.14.0/</Prefix></CommonPrefixes>'
                  '<CommonPrefixes><Prefix>channels/stable/release/latest/</Prefix></CommonPrefixes></ListBucketResult>',
        }),
      );
      final entries = await resolver.listVersions(tool, tool.defaultMirror);
      expect(entries.map((entry) => entry.version), ['3.14.0', '3.13.7']);
    });

    test('JSON 索引子清单（.NET SDK）', () async {
      final tool = ToolRegistry.byId('dotnet')!;
      final resolver = VersionResolver(
        _FakeDownloads({
          'https://dotnetcli.blob.core.windows.net/dotnet/release-metadata/releases-index.json':
              jsonEncode({
            'releases-index': [
              {
                'support-phase': 'active',
                'releases.json': 'https://example.com/10.0/releases.json',
              },
            ],
          }),
          'https://example.com/10.0/releases.json': jsonEncode({
            'releases': [
              {
                'sdk': {'version': '10.0.404'},
              },
              {
                'sdk': {'version': '10.0.403'},
              },
            ],
          }),
        }),
      );
      final entries = await resolver.listVersions(tool, tool.defaultMirror);
      expect(entries.map((entry) => entry.version), ['10.0.404', '10.0.403']);
    });

    test('GitHub Release 资源（MinGW）包含精确下载地址', () async {
      final tool = ToolRegistry.byId('mingw')!;
      final resolver = VersionResolver(
        _FakeDownloads({
          'https://api.github.com/repos/brechtsanders/winlibs_mingw/releases?per_page=100':
              jsonEncode([
            {
              'tag_name': '16.2.0posix-r3',
              'prerelease': false,
              'draft': false,
              'assets': [
                {
                  'name':
                      'winlibs-x86_64-posix-seh-gcc-16.2.0-mingw-w64ucrt-14.0.0-r3.zip',
                },
              ],
            },
            {
              'tag_name': '15.1.0posix-r2',
              'prerelease': false,
              'draft': false,
              'assets': [
                {
                  'name':
                      'winlibs-x86_64-posix-seh-gcc-15.1.0-mingw-w64ucrt-13.0.0-r2.zip',
                },
              ],
            },
          ]),
        }),
      );
      final entries = await resolver.listVersions(tool, tool.defaultMirror);
      expect(entries.map((entry) => entry.version), ['16.2.0', '15.1.0']);
      expect(entries.first.downloadUrl, contains('/16.2.0posix-r3/'));
    });

    test('多页 JSON 版本合并（JDK）', () async {
      final tool = ToolRegistry.byId('jdk')!;
      final resolver = VersionResolver(
        _FakeDownloads({
          'https://api.adoptium.net/v3/assets/feature_releases/21/ga?architecture=x64&image_type=jdk&os=windows&vendor=eclipse&page=0&page_size=10':
              jsonEncode([
            {'release_name': 'jdk-21.0.9+10'},
            {'release_name': 'jdk-21.0.8+9'},
          ]),
          'https://api.adoptium.net/v3/assets/feature_releases/21/ga?architecture=x64&image_type=jdk&os=windows&vendor=eclipse&page=1&page_size=10':
              jsonEncode([
            {'release_name': 'jdk-21.0.7+6'},
          ]),
        }),
      );
      final entries = await resolver.listVersions(tool, tool.defaultMirror);
      expect(
        entries.map((entry) => entry.version),
        ['21.0.9+10', '21.0.8+9', '21.0.7+6'],
      );
    });

    test('目录列表可携带下载地址（PHP 归档）', () async {
      final tool = ToolRegistry.byId('php')!;
      final official =
          tool.mirrors.firstWhere((mirror) => mirror.id == 'official');
      final resolver = VersionResolver(
        _FakeDownloads({
          'https://windows.php.net/downloads/releases/releases.json': jsonEncode({
            '8.4': {
              'version': '8.4.28',
              'ts-vs17-x64': {
                'zip': {'path': 'x'},
              },
            },
          }),
          'https://windows.php.net/downloads/releases/archives/':
              '<a href="php-8.4.0-Win32-vs17-x64.zip">download</a>',
        }),
      );
      final entries = await resolver.listVersions(tool, official);
      expect(entries.map((entry) => entry.version), ['8.4.28', '8.4.0']);
      final archived = entries.firstWhere((entry) => entry.version == '8.4.0');
      expect(
        archived.downloadUrl,
        contains('/archives/php-8.4.0-Win32-vs17-x64.zip'),
      );
    });

    test('JSON 字符串数组（VS Code）', () async {
      final tool = ToolRegistry.byId('vscode')!;
      final resolver = VersionResolver(
        _FakeDownloads({
          'https://update.code.visualstudio.com/api/releases/stable':
              jsonEncode(['1.105.0', '1.104.1']),
        }),
      );
      final entries = await resolver.listVersions(tool, tool.defaultMirror);
      expect(entries.map((entry) => entry.version), ['1.105.0', '1.104.1']);
    });
  });

  test('安装器类工具提供卸载定位信息', () {
    for (final id in ['node', 'python', 'jdk', 'go', 'dotnet', 'vscode']) {
      final tool = ToolRegistry.byId(id);
      expect(tool, isNotNull, reason: id);
      expect(tool!.uninstall?.displayName, isNotEmpty, reason: id);
    }
    expect(ToolRegistry.byId('rust')!.uninstall, isNull);
  });

  test('设置序列化往返', () {
    final settings = AppSettings(
      installs: {
        'node': InstallRecord(
          scope: InstallScope.user,
          version: '22.18.0',
          installedAt: DateTime.utc(2026, 1, 2),
        ),
      },
      defaultScope: InstallScope.system,
      configureMirrorEnv: false,
    );
    final restored = AppSettings.fromJson(settings.toJson());
    expect(restored.installs['node']?.version, '22.18.0');
    expect(restored.installs['node']?.scope, InstallScope.user);
    expect(restored.defaultScope, InstallScope.system);
    expect(restored.configureMirrorEnv, isFalse);
  });

  group('SystemProxy', () {
    test('未启用时一律直连', () {
      expect(
        const SystemProxy().findProxy(Uri.parse('https://example.com')),
        'DIRECT',
      );
    });

    test('按协议选择代理并遵循例外列表', () {
      const proxy = SystemProxy(
        enabled: true,
        servers: {'http': '127.0.0.1:10808', 'https': '127.0.0.1:10809'},
        bypass: ['<local>', '127.*', '*.local'],
      );
      expect(
        proxy.findProxy(Uri.parse('https://download.jetbrains.com/x.zip')),
        'PROXY 127.0.0.1:10809',
      );
      expect(
        proxy.findProxy(Uri.parse('http://example.com')),
        'PROXY 127.0.0.1:10808',
      );
      expect(proxy.findProxy(Uri.parse('https://localhost')), 'DIRECT');
      expect(proxy.findProxy(Uri.parse('https://127.0.0.1')), 'DIRECT');
      expect(proxy.findProxy(Uri.parse('https://printer.local')), 'DIRECT');
    });

    test('仅配置 http 代理时 https 复用该代理', () {
      const proxy = SystemProxy(
        enabled: true,
        servers: {'http': '127.0.0.1:7890'},
      );
      expect(
        proxy.findProxy(Uri.parse('https://example.com')),
        'PROXY 127.0.0.1:7890',
      );
    });
  });
}

class _FakeDownloads extends DownloadClient {
  const _FakeDownloads(this.responses);

  final Map<String, String> responses;

  @override
  Future<String> getString(
    String url, {
    Duration timeout = const Duration(seconds: 60),
  }) async {
    final value = responses[url];
    if (value == null) throw Exception('未预期的地址：$url');
    return value;
  }
}
