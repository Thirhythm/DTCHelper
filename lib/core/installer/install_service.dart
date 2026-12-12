import 'dart:io';

import 'package:path/path.dart' as p;

import '../detection/tool_detector.dart';
import '../models/mirror.dart';
import '../models/tool_definition.dart';
import '../system/archive_extractor.dart';
import '../system/data_paths.dart';
import '../system/download_client.dart';
import '../system/elevation.dart';
import '../system/environment_service.dart';
import '../system/file_pattern.dart';
import '../system/format.dart';
import '../system/path_link.dart';
import '../system/path_utils.dart';
import '../system/process_runner.dart';
import '../tasks/task.dart';
import 'addon_installer.dart';
import 'extension_installer.dart';
import 'shortcut_manager.dart';
import 'version_resolver.dart';

class _Artifact {
  const _Artifact({required this.url, required this.fileName});

  final String url;
  final String fileName;
}

class InstallRequest {
  const InstallRequest({
    required this.tool,
    required this.scope,
    required this.mirror,
    this.packageSource,
    this.version,
    this.downloadUrl,
    this.extensions = const [],
    this.addons = const {},
    this.editor,
    this.editorExtensions = const [],
    this.createDesktopShortcut = false,
  });

  final ToolDefinition tool;
  final InstallScope scope;
  final MirrorOption mirror;

  /// 安装后需要写入的包管理器软件源；为空表示不配置。
  final PackageSource? packageSource;
  final String? version;

  /// 版本目录中携带的精确下载地址（无模板工具使用）。
  final String? downloadUrl;

  /// 安装完成后需要额外安装的扩展标识。
  final List<String> extensions;

  /// 需要一并安装的附加组件标识（如导出模板）。
  final Set<String> addons;

  /// 安装完成后承接扩展的编辑器（选择编辑器时提供）。
  final ToolDefinition? editor;

  /// 需要在编辑器中安装的扩展标识。
  final List<String> editorExtensions;

  /// 是否在桌面创建快捷方式（开始菜单快捷方式始终创建）。
  final bool createDesktopShortcut;
}

/// 按工具 YAML 声明执行下载、安装、PATH 与环境变量配置。
class InstallService {
  InstallService({
    required this.downloads,
    required this.extractor,
    required this.environment,
    required this.resolver,
  })  : extensions = ExtensionInstaller(environment: environment),
        addons = AddonInstaller(downloads: downloads, extractor: extractor);

  final DownloadClient downloads;
  final ArchiveExtractor extractor;
  final EnvironmentService environment;
  final VersionResolver resolver;
  final ExtensionInstaller extensions;
  final AddonInstaller addons;

  Future<String> install(InstallRequest request, TaskContext context) async {
    final tool = request.tool;
    final scope = request.scope;

    context.log('开始安装 ${tool.name}（${scope.label}）');
    context.progress(0, '解析版本');

    final action = tool.installFor(scope);
    if (action == null) {
      throw Exception('${tool.name} 未配置${scope.label}安装方式');
    }
    // npm 全局安装没有独立安装包，直接跳过下载阶段。
    final packageInstall =
        action.mode == InstallMode.manager && action.manager == 'npm';

    String version;
    String? resolvedUrl = request.downloadUrl;
    final requested = request.version?.trim();
    if (requested != null && requested.isNotEmpty) {
      version = requested;
      context.log('使用指定版本 $version');
    } else {
      final resolved = await resolver.resolve(tool, request.mirror);
      version = resolved.version;
      resolvedUrl ??= resolved.downloadUrl;
      if (resolved.fromFallback) {
        context.warning('${resolved.note ?? '无法获取在线版本'}，使用内置版本 $version');
      } else {
        context.log('镜像解析到版本 $version');
      }
    }

    File? destination;
    if (packageInstall) {
      context.log('使用 npm 全局安装，跳过下载');
    } else {
      _Artifact artifact;
      if (resolvedUrl != null) {
        artifact = _artifactFromUrl(resolvedUrl);
      } else {
        try {
          artifact = _buildArtifact(tool, scope, request.mirror, version);
        } catch (_) {
          // 无下载地址模板的工具（如 MinGW）从版本目录中取精确地址。
          resolvedUrl = await _lookupDownloadUrl(tool, request.mirror, version);
          if (resolvedUrl == null) rethrow;
          artifact = _artifactFromUrl(resolvedUrl);
        }
      }
      context.log('下载地址：${artifact.url}');
      context.log('镜像源：${request.mirror.name}');

      destination = File(p.join(DataPaths.downloadsDir, artifact.fileName));
      context.progress(0.02, '下载 ${artifact.fileName}');
      await downloads.download(
        artifact.url,
        destination,
        isCanceled: () => context.isCanceled,
        onProgress: (received, total) {
          if (total != null && total > 0) {
            context.progress(
              0.05 + 0.7 * (received / total),
              '下载中 ${formatBytes(received)} / ${formatBytes(total)}',
            );
          } else {
            context.progress(null, '下载中 ${formatBytes(received)}');
          }
        },
      );
      context.success('下载完成：${destination.path}');
      context.checkCanceled();
    }

    switch (action.mode) {
      case InstallMode.portable:
        await _installPortable(request, version, destination!, action, context);
        break;
      case InstallMode.installer:
        await _runInstaller(request, version, destination!, action, context);
        break;
      case InstallMode.manager:
        await _installWithManager(
          request,
          version,
          destination,
          action,
          context,
        );
        break;
    }

    if (request.addons.isNotEmpty) {
      await addons.install(
        tool: tool,
        mirror: request.mirror,
        version: version,
        installDir: scope == InstallScope.user
            ? DataPaths.toolCurrentDir(tool.id)
            : _systemToolCurrentDir(tool.id),
        selectedIds: request.addons,
        context: context,
      );
    }

    if (request.extensions.isNotEmpty) {
      await extensions.install(tool, request.extensions, context);
    }

    final editor = request.editor;
    if (editor != null && request.editorExtensions.isNotEmpty) {
      await extensions.install(editor, request.editorExtensions, context);
    }

    final packageSource = request.packageSource;
    if (packageSource != null) {
      await _configurePackageSource(
        tool,
        request.mirror,
        packageSource,
        version,
        context,
      );
    }

    for (final warning in tool.installWarnings) {
      context.warning(warning);
    }

    if (tool.shortcut != null) {
      await _createShortcuts(
        tool,
        scope,
        request.createDesktopShortcut,
        context,
      );
    }

    var installedVersion = version;
    if (action.mode == InstallMode.installer ||
        action.mode == InstallMode.manager) {
      final info = await ToolDetector().detect(tool);
      if (info.isInstalled && (info.version?.isNotEmpty ?? false)) {
        installedVersion = info.version!;
      }
    }

    context.progress(1, '安装完成');
    context.success('${tool.name} 安装流程结束');
    return installedVersion;
  }

  /// 为桌面程序创建开始菜单快捷方式，并按需创建桌面快捷方式。
  Future<void> _createShortcuts(
    ToolDefinition tool,
    InstallScope scope,
    bool createDesktop,
    TaskContext context,
  ) async {
    final shortcut = tool.shortcut;
    if (shortcut == null) return;
    final name = (shortcut.name ?? tool.name).trim();
    if (name.isEmpty) return;

    context.progress(0.97, '创建快捷方式');
    final target = await _resolveShortcutTarget(tool, scope);
    if (target == null) {
      context.warning('未找到快捷方式目标程序，跳过创建快捷方式');
      return;
    }

    await ShortcutManager.create(
      name: name,
      target: target,
      args: shortcut.args,
      createDesktop: createDesktop,
      context: context,
    );
  }

  /// 解析快捷方式目标：绝对路径，或已安装程序目录中的文件名。
  Future<String?> _resolveShortcutTarget(
    ToolDefinition tool,
    InstallScope scope,
  ) async {
    final shortcut = tool.shortcut;
    if (shortcut == null) return null;
    final raw = expandEnvironment(shortcut.target.trim());
    if (raw.isEmpty) return null;

    final candidates = <String>[];
    if (p.isAbsolute(raw)) candidates.add(raw);
    final installDir = scope == InstallScope.user
        ? DataPaths.toolCurrentDir(tool.id)
        : _systemToolCurrentDir(tool.id);
    final baseDirs = <String>[p.join(installDir, tool.managedBinRelative)];
    final detected = (await ToolDetector().detect(tool)).executablePath;
    if (detected != null) baseDirs.add(p.dirname(detected));
    if (!p.isAbsolute(raw)) {
      for (final dir in baseDirs) {
        candidates.add(p.join(dir, raw));
      }
    }
    for (final candidate in candidates) {
      if (candidate.contains('*')) {
        final matches = expandFilePattern(candidate);
        if (matches.isNotEmpty) return p.normalize(matches.first);
        continue;
      }
      if (File(candidate).existsSync()) return p.normalize(candidate);
    }
    return null;
  }

  Future<String?> _lookupDownloadUrl(
    ToolDefinition tool,
    MirrorOption mirror,
    String version,
  ) async {
    if (!tool.hasVersionList) return null;
    try {
      final entries = await resolver.listVersions(tool, mirror);
      for (final entry in entries) {
        if (entry.version == version && entry.downloadUrl != null) {
          return entry.downloadUrl;
        }
      }
    } catch (_) {
      return null;
    }
    return null;
  }

  _Artifact _artifactFromUrl(String url) {
    final name = p.basename(Uri.parse(url).path);
    return _Artifact(url: url, fileName: name);
  }

  _Artifact _buildArtifact(
    ToolDefinition tool,
    InstallScope scope,
    MirrorOption mirror,
    String version,
  ) {
    final base = tool.artifactFor(scope);
    final override = mirror.artifacts[scope];
    if (base == null && override == null) {
      throw Exception('${tool.name} 未配置${scope.label}安装包');
    }

    final fileNameTemplate = override?.fileName ?? base?.fileName;
    final urlTemplate = override?.url ?? base?.url;
    if (urlTemplate == null || urlTemplate.isEmpty) {
      throw Exception('${tool.name} 未配置${scope.label}下载地址');
    }

    final variables = <String, String>{
      ...tool.builtinVariables,
      'mirror': PathUtils.trimUrl(mirror.baseUrl),
      ...tool.versionVariables(version),
    };
    final fileName = fileNameTemplate != null && fileNameTemplate.isNotEmpty
        ? renderTemplate(fileNameTemplate, variables)
        : p.basename(Uri.parse(renderTemplate(urlTemplate, variables)).path);
    variables['fileName'] = fileName;
    final url = renderTemplate(urlTemplate, variables);
    return _Artifact(url: url, fileName: fileName);
  }

  Future<void> _installPortable(
    InstallRequest request,
    String version,
    File archive,
    InstallActionConfig action,
    TaskContext context,
  ) async {
    final tool = request.tool;
    final toolDir = Directory(p.join(DataPaths.toolchainsDir, tool.id));
    await toolDir.create(recursive: true);

    final staging = Directory(
      p.join(toolDir.path, '.staging_${DateTime.now().millisecondsSinceEpoch}'),
    );
    if (await staging.exists()) {
      await staging.delete(recursive: true);
    }

    context.progress(0.8, '解压安装包');
    context.log('解压到 ${staging.path}');
    final root = await extractor.extract(archive, staging);
    context.checkCanceled();

    final currentPath = DataPaths.toolCurrentDir(tool.id);
    final versionDir = Directory(
      DataPaths.toolVersionDir(tool.id, _versionDirName(version)),
    );

    context.log('移除旧版本入口 $currentPath');
    await PathLink.remove(currentPath);

    try {
      if (await versionDir.exists()) {
        await versionDir.delete(recursive: true);
      }
      if (p.equals(root, staging.path)) {
        await staging.rename(versionDir.path);
      } else {
        await Directory(root).rename(versionDir.path);
        if (await staging.exists()) {
          await staging.delete(recursive: true);
        }
      }
    } on FileSystemException catch (error) {
      throw Exception('整理安装目录失败：$error');
    }

    await _pruneVersions(toolDir, versionDir, context);
    await PathLink.createJunction(currentPath, versionDir.path);

    await File(DataPaths.toolCurrentFile(tool.id)).writeAsString(version);

    final binDir = p.join(currentPath, tool.managedBinRelative);
    context.log('配置用户 PATH：$binDir');
    await environment.removeFromPath(
      (entry) => PathUtils.isInside(entry, toolDir.path),
    );
    await environment.addToPath([binDir], scope: InstallScope.user);

    final variables = _installVariables(
      tool,
      request.mirror,
      version,
      currentPath,
    );
    for (final entry in action.env.entries) {
      final value = renderTemplate(entry.value, variables);
      await environment.setVariable(entry.key, value, InstallScope.user);
      context.success('已设置 ${entry.key}=$value');
    }
    await _applyConfigFile(
      action.configFile,
      versionDir.path,
      variables,
      context,
    );

    await _verify(tool, p.join(binDir, tool.executable), binDir, context);
    context.success('${tool.name} $version 已安装到 ${versionDir.path}');
  }

  Future<void> _runInstaller(
    InstallRequest request,
    String version,
    File installer,
    InstallActionConfig action,
    TaskContext context,
  ) async {
    final tool = request.tool;
    final scope = request.scope;
    final variables = _installVariables(
      tool,
      request.mirror,
      version,
      '',
      installer: installer.path,
    );
    final args = [
      for (final arg in action.args) renderTemplate(arg, variables),
    ];
    var executable = renderTemplate(
      action.executable ?? 'installer',
      variables,
    );
    if (executable == 'installer') {
      executable = installer.path;
    } else if (executable.toLowerCase() == 'msiexec') {
      executable = 'msiexec.exe';
    }
    final env = {
      for (final entry in action.env.entries)
        entry.key: renderTemplate(entry.value, variables),
    };

    context.progress(0.85, scope == InstallScope.system ? '等待管理员授权' : '运行安装程序');

    if (scope == InstallScope.user) {
      final result = await ProcessRunner.run(
        executable,
        args,
        environment: env.isEmpty ? null : env,
        timeout: const Duration(minutes: 30),
      );
      if (result.exitCode == 3010 || result.exitCode == 1641) {
        context.warning('安装完成，需要重启系统生效');
      } else if (!result.ok) {
        throw Exception(
          '安装程序退出码 ${result.exitCode}${result.combined.isEmpty ? '' : '：${result.combined}'}',
        );
      }
      context.success('安装程序执行完成');
    } else {
      context.log('将请求管理员权限，请在弹出的 UAC 窗口确认');
      final code = await Elevation.run(
        executable,
        _joinArgs(args),
        timeout: const Duration(minutes: 30),
      );
      if (code == 3010 || code == 1641) {
        context.warning('安装完成，需要重启系统生效');
      } else if (code != 0) {
        throw Exception(
          '${InstallScope.system.label} 安装失败，安装程序退出码 $code',
        );
      }
      context.success('${InstallScope.system.label} 安装程序执行完成');
    }

    await _verifyAfterInstaller(tool, context);
  }

  Future<void> _installWithManager(
    InstallRequest request,
    String version,
    File? installer,
    InstallActionConfig action,
    TaskContext context,
  ) async {
    final manager = action.manager;
    final tool = request.tool;
    final variables = _installVariables(
      tool,
      request.mirror,
      version,
      '',
      installer: installer?.path,
    );
    final args = [
      for (final arg in action.args) renderTemplate(arg, variables),
    ];
    final env = {
      for (final entry in action.env.entries)
        entry.key: renderTemplate(entry.value, variables),
    };

    if (manager == 'npm') {
      await _installWithNpm(request, version, action, args, env, context);
      return;
    }
    if (manager != 'rustup') {
      throw Exception('不支持的安装管理器：${manager ?? '未指定'}');
    }
    final rustupInstaller = installer;
    if (rustupInstaller == null) {
      throw Exception('缺少 rustup 安装程序');
    }

    if (request.scope == InstallScope.user) {
      context.progress(0.85, '下载 ${tool.name} 工具链');
      final result = await ProcessRunner.run(
        rustupInstaller.path,
        args,
        environment: env,
        timeout: const Duration(minutes: 40),
      );
      if (!result.ok) {
        throw Exception(
          '$manager 安装失败，退出码 ${result.exitCode}${result.combined.isEmpty ? '' : '：${result.combined}'}',
        );
      }

      final pathTemplate = action.path;
      if (pathTemplate != null && pathTemplate.isNotEmpty) {
        final binDir = expandEnvironment(
          renderTemplate(pathTemplate, variables),
        );
        context.log('配置用户 PATH：$binDir');
        await environment.addToPath([binDir], scope: InstallScope.user);
        await _verify(
          tool,
          p.join(binDir, tool.executable),
          binDir,
          context,
          extraEnvironment: env,
        );
      }
    } else {
      final baseDir = expandEnvironment(
        renderTemplate(
          action.baseDir ?? r'%ProgramData%\dtcHelper\rust',
          variables,
        ),
      );
      final rustupHome = p.join(baseDir, 'rustup');
      final cargoHome = p.join(baseDir, 'cargo');
      final binDir = p.join(cargoHome, 'bin');
      final argList = args.map((arg) => ProcessRunner.psQuote(arg)).join(',');
      final script =
          '''
\$ErrorActionPreference = 'Stop'
\$env:RUSTUP_HOME = ${ProcessRunner.psQuote(rustupHome)}
\$env:CARGO_HOME = ${ProcessRunner.psQuote(cargoHome)}
\$env:RUSTUP_DIST_SERVER = ${ProcessRunner.psQuote(env['RUSTUP_DIST_SERVER'] ?? '')}
\$env:RUSTUP_UPDATE_ROOT = ${ProcessRunner.psQuote(env['RUSTUP_UPDATE_ROOT'] ?? '')}
New-Item -ItemType Directory -Force -Path \$env:RUSTUP_HOME, \$env:CARGO_HOME | Out-Null
\$p = Start-Process -FilePath ${ProcessRunner.psQuote(rustupInstaller.path)} -ArgumentList @($argList) -Wait -PassThru -NoNewWindow
if (\$p.ExitCode -ne 0) { exit \$p.ExitCode }
[Environment]::SetEnvironmentVariable('RUSTUP_HOME', \$env:RUSTUP_HOME, 'Machine')
[Environment]::SetEnvironmentVariable('CARGO_HOME', \$env:CARGO_HOME, 'Machine')
\$binDir = ${ProcessRunner.psQuote(binDir)}
\$entries = @([Environment]::GetEnvironmentVariable('Path', 'Machine') -split ';' | Where-Object { \$_ -and \$_.Trim() -ne '' -and \$_.Trim().ToLower() -ne \$binDir.ToLower() })
\$newPath = (@(\$binDir) + \$entries) -join ';'
[Environment]::SetEnvironmentVariable('Path', \$newPath, 'Machine')
''';

      context.progress(0.85, '下载 ${tool.name} 工具链（需要管理员权限）');
      final code = await Elevation.runPowerShell(
        script,
        timeout: const Duration(minutes: 45),
      );
      if (code != 0) {
        throw Exception(
          '${InstallScope.system.label} ${tool.name} 安装失败，退出码 $code',
        );
      }
      await _verify(
        tool,
        p.join(binDir, tool.executable),
        binDir,
        context,
        extraEnvironment: {
          'RUSTUP_HOME': rustupHome,
          'CARGO_HOME': cargoHome,
          ...env,
        },
      );
    }

    context.success('${tool.name} $version 安装完成');
  }

  /// 通过 npm 全局安装 CLI 类框架（Electron、Tauri CLI 等）。
  Future<void> _installWithNpm(
    InstallRequest request,
    String version,
    InstallActionConfig action,
    List<String> args,
    Map<String, String> env,
    TaskContext context,
  ) async {
    final tool = request.tool;
    final npm = _findNpm();
    if (npm == null) {
      throw Exception('未找到 npm，请先安装 Node.js（含 npm）');
    }
    final variables = _installVariables(tool, request.mirror, version, '');

    context.progress(0.85, 'npm 全局安装 ${tool.name}');
    context.log('执行：$npm ${args.join(' ')}');
    final result = await ProcessRunner.run(
      npm,
      args,
      environment: env.isEmpty ? null : env,
      timeout: const Duration(minutes: 20),
      runInShell: true,
    );
    if (!result.ok) {
      throw Exception(
        'npm 安装失败，退出码 ${result.exitCode}${result.combined.isEmpty ? '' : '：${result.combined}'}',
      );
    }

    final pathTemplate = action.path;
    if (pathTemplate != null && pathTemplate.isNotEmpty) {
      final binDir = expandEnvironment(renderTemplate(pathTemplate, variables));
      context.log('配置用户 PATH：$binDir');
      await environment.addToPath([binDir], scope: InstallScope.user);
      await _verify(
        tool,
        p.join(binDir, tool.executable),
        binDir,
        context,
        extraEnvironment: env,
      );
    }
    context.success('${tool.name} $version 安装完成');
  }

  /// 定位 npm.cmd：优先当前 PATH，其次本应用安装的 Node 与常见安装目录。
  String? _findNpm() {
    final pathValue =
        Platform.environment['Path'] ?? Platform.environment['PATH'] ?? '';
    final candidates = <String>[
      for (final entry in PathUtils.splitPath(pathValue))
        p.join(entry.replaceAll('"', ''), 'npm.cmd'),
      p.join(DataPaths.toolCurrentDir('node'), 'npm.cmd'),
      p.join(
        _programFiles,
        'dtcHelper',
        'toolchains',
        'node',
        'current',
        'npm.cmd',
      ),
      r'%ProgramFiles%\nodejs\npm.cmd',
      r'%LOCALAPPDATA%\Programs\nodejs\npm.cmd',
    ];
    for (final candidate in candidates) {
      final expanded = expandEnvironment(candidate);
      if (File(expanded).existsSync()) return expanded;
    }
    return null;
  }

  static String _versionDirName(String version) {
    final safe = version.trim().replaceAll(RegExp(r'[\\/:*?"<>|]'), '_');
    return safe.isEmpty ? 'unknown' : safe;
  }

  Future<void> _pruneVersions(
    Directory toolDir,
    Directory keep,
    TaskContext context,
  ) async {
    await for (final entity in toolDir.list()) {
      if (entity is! Directory) continue;
      final name = p.basename(entity.path);
      // current、临时目录及 .shared 等共享目录不是版本目录，保留。
      if (name == 'current' || name.startsWith('.')) continue;
      if (p.equals(entity.path, keep.path)) continue;
      try {
        await entity.delete(recursive: true);
        context.log('已删除旧版本目录 ${entity.path}');
      } catch (_) {
        context.warning('无法删除旧版本目录 ${entity.path}');
      }
    }
  }

  Future<void> _applyConfigFile(
    ConfigFileSpec? spec,
    String directory,
    Map<String, String> variables,
    TaskContext context,
  ) async {
    if (spec == null) return;
    final from = renderTemplate(spec.from, variables);
    final to = renderTemplate(spec.to, variables);
    final target = File(p.join(directory, to));
    if (await target.exists()) return;
    final source = File(p.join(directory, from));
    if (await source.exists()) {
      await source.copy(target.path);
      context.log('已根据 $from 生成 $to');
    }
  }

  Map<String, String> _installVariables(
    ToolDefinition tool,
    MirrorOption mirror,
    String version,
    String installDir, {
    String? installer,
  }) {
    final variables = <String, String>{
      ...tool.builtinVariables,
      'mirror': PathUtils.trimUrl(mirror.baseUrl),
      'installDir': installDir,
      ...tool.versionVariables(version),
    };
    if (installer != null) variables['installer'] = installer;
    return variables;
  }

  String get _programFiles =>
      Platform.environment['ProgramFiles'] ?? r'C:\Program Files';

  String _systemToolchainsDir(String toolId) =>
      p.join(_programFiles, 'dtcHelper', 'toolchains', toolId);

  String _systemToolCurrentDir(String toolId) =>
      p.join(_systemToolchainsDir(toolId), 'current');

  Future<void> _configurePackageSource(
    ToolDefinition tool,
    MirrorOption mirror,
    PackageSource source,
    String version,
    TaskContext context,
  ) async {
    context.log('配置 ${tool.name} 软件源：${source.name}');
    final variables = {
      ...tool.builtinVariables,
      'mirror': PathUtils.trimUrl(mirror.baseUrl),
      ...tool.versionVariables(version),
    };
    for (final entry in source.env.entries) {
      final value = renderTemplate(entry.value, variables);
      await environment.setVariable(entry.key, value, InstallScope.user);
      context.log('${entry.key}=$value');
    }
  }

  Future<void> _verify(
    ToolDefinition tool,
    String executable,
    String binDir,
    TaskContext context, {
    Map<String, String> extraEnvironment = const {},
  }) async {
    String? resolved;
    if (executable.contains('*')) {
      final matches = expandFilePattern(executable);
      if (matches.isNotEmpty) resolved = matches.first;
    } else if (File(executable).existsSync()) {
      resolved = executable;
    }
    if (resolved == null) {
      context.warning('未找到安装后的可执行文件：$executable');
      return;
    }
    final env = await environment.buildEnvironment(extraPathDirs: [binDir]);
    env.addAll(extraEnvironment);
    final result = await ProcessRunner.run(
      resolved,
      tool.versionArgs,
      environment: env,
      timeout: const Duration(seconds: 20),
      runInShell:
          resolved.toLowerCase().endsWith('.cmd') ||
          resolved.toLowerCase().endsWith('.bat'),
    );
    if (result.ok || result.combined.isNotEmpty) {
      final firstLine = result.combined.split(RegExp(r'\r?\n')).first;
      context.success('验证：$firstLine');
    } else {
      context.warning('安装完成，但版本验证失败（退出码 ${result.exitCode}）');
    }
  }

  Future<void> _verifyAfterInstaller(
    ToolDefinition tool,
    TaskContext context,
  ) async {
    context.log('等待安装结果生效…');
    await Future<void>.delayed(const Duration(seconds: 2));
    final info = await ToolDetector().detect(tool);
    if (info.isInstalled) {
      final version = info.version;
      context.success(
        version == null
            ? '验证：已安装（${info.executablePath}）'
            : '验证：$version（${info.executablePath}）',
      );
    } else {
      context.warning('安装程序已结束，但未检测到 ${tool.name}，请点击刷新检测确认');
    }
  }

  static String _joinArgs(List<String> args) {
    return args
        .map((arg) {
          if (arg.isEmpty || arg.contains(' ') || arg.contains('\t')) {
            return '"${arg.replaceAll('"', r'\"')}"';
          }
          return arg;
        })
        .join(' ');
  }

}
