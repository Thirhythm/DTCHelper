import 'dart:convert';
import 'dart:io';

import 'package:path/path.dart' as p;

import '../detection/tool_detector.dart';
import '../models/tool_definition.dart';
import '../system/data_paths.dart';
import '../system/elevation.dart';
import '../system/environment_service.dart';
import '../system/path_link.dart';
import '../system/path_utils.dart';
import '../system/process_runner.dart';
import '../tasks/task.dart';
import 'shortcut_manager.dart';

class UninstallRequest {
  const UninstallRequest({
    required this.tool,
    required this.scope,
    this.version,
  });

  final ToolDefinition tool;
  final InstallScope scope;
  final String? version;
}

class _UninstallEntry {
  const _UninstallEntry({
    required this.displayName,
    required this.installLocation,
    required this.uninstallString,
    required this.quietUninstallString,
    required this.machineWide,
  });

  final String displayName;
  final String? installLocation;
  final String uninstallString;
  final String? quietUninstallString;
  final bool machineWide;
}

class _UninstallCommand {
  const _UninstallCommand(this.executable, this.arguments);

  final String executable;
  final String arguments;
}

/// 卸载本应用安装的工具：便携目录、安装器注册项与 rustup 管理器。
class UninstallService {
  UninstallService({required this.environment});

  final EnvironmentService environment;

  Future<void> uninstall(UninstallRequest request, TaskContext context) async {
    final tool = request.tool;
    final scope = request.scope;
    final action = tool.installFor(scope);
    if (action == null) {
      throw Exception('${tool.name} 未配置${scope.label}安装方式');
    }

    context.log('开始卸载 ${tool.name}（${scope.label}）');
    context.progress(0.05, '清理安装文件');

    switch (action.mode) {
      case InstallMode.portable:
        await _removePortable(tool, context);
        break;
      case InstallMode.installer:
        if ((tool.uninstall?.script ?? '').trim().isNotEmpty) {
          await _runCustomUninstall(request, context);
        } else {
          await _runRegisteredUninstaller(request, action, context);
        }
        break;
      case InstallMode.manager:
        if (action.manager == 'npm') {
          if ((tool.uninstall?.script ?? '').trim().isEmpty) {
            throw Exception('${tool.name} 未配置 npm 卸载脚本');
          }
          await _runCustomUninstall(request, context);
        } else {
          await _removeManagedInstall(request, action, context);
        }
        break;
    }

    context.progress(0.85, '清理环境配置');
    await _cleanUserEnvironment(request, action, context);
    await _removeShortcuts(tool, context);

    context.progress(0.95, '刷新检测结果');
    await Future<void>.delayed(const Duration(seconds: 1));
    final info = await const ToolDetector().detect(tool);
    if (info.isInstalled) {
      context.warning('卸载后仍检测到 ${info.version}：${info.executablePath}');
    } else {
      context.success('${tool.name} 已卸载');
    }
  }

  Future<void> _removePortable(ToolDefinition tool, TaskContext context) async {
    final base = p.join(DataPaths.toolchainsDir, tool.id);
    final current = DataPaths.toolCurrentDir(tool.id);
    if (FileSystemEntity.typeSync(current, followLinks: false) !=
        FileSystemEntityType.notFound) {
      context.log('移除版本链接 $current');
      await PathLink.remove(current);
    }

    final directory = Directory(base);
    if (await directory.exists()) {
      try {
        await directory.delete(recursive: true);
        context.success('已删除安装目录 $base');
      } catch (error) {
        throw Exception('删除安装目录失败：$error');
      }
    } else {
      context.log('未找到安装目录 $base');
    }
  }

  /// 执行 YAML 声明的自定义卸载脚本（适用于安装脚本安装、无注册表项的工具）。
  Future<void> _runCustomUninstall(
    UninstallRequest request,
    TaskContext context,
  ) async {
    final tool = request.tool;
    final spec = tool.uninstall;
    if (spec == null || spec.script!.trim().isEmpty) return;

    final variables = <String, String>{
      ...tool.builtinVariables,
      'toolDir': p.join(DataPaths.toolchainsDir, tool.id),
      'installDir': DataPaths.toolCurrentDir(tool.id),
    };
    final script = renderTemplate(spec.script!, variables);

    context.progress(0.3, '清理安装文件');
    context.log('执行自定义卸载脚本');
    final result = await ProcessRunner.powershell(
      "\$ErrorActionPreference = 'Stop'\n$script",
      timeout: const Duration(minutes: 10),
    );
    if (!result.ok) {
      throw Exception(
        '卸载脚本执行失败，退出码 ${result.exitCode}'
        '${result.combined.isEmpty ? '' : '：${result.combined}'}',
      );
    }
    context.success('已清理 ${tool.name} 安装文件');
  }

  Future<void> _runRegisteredUninstaller(
    UninstallRequest request,
    InstallActionConfig action,
    TaskContext context,
  ) async {
    final tool = request.tool;
    final entries = await _findUninstallEntries(tool, context);
    if (entries.isEmpty) {
      throw Exception('未找到 ${tool.name} 的卸载程序，请在系统“应用和功能”中手动卸载');
    }

    final entry = await _pickEntry(entries, request, context);
    final spec = tool.uninstall;
    final quiet = entry.quietUninstallString?.trim();
    var command = _parseCommand(
      quiet != null && quiet.isNotEmpty ? quiet : entry.uninstallString,
    );
    if (command == null) {
      throw Exception('无法解析卸载命令：${entry.uninstallString}');
    }

    context.log('卸载项：${entry.displayName}');
    if (quiet == null || quiet.isEmpty) {
      final extra = spec?.args ?? const <String>[];
      command = _withSilentArgs(command, extra);
    }

    context.progress(0.4, '运行卸载程序');
    final code = entry.machineWide
        ? await Elevation.run(
            command.executable,
            command.arguments,
            timeout: const Duration(minutes: 30),
          )
        : (await ProcessRunner.run(
            command.executable,
            _splitCommandLine(command.arguments),
            timeout: const Duration(minutes: 30),
          ))
            .exitCode;

    if (code == 3010 || code == 1641) {
      context.warning('卸载完成，需要重启系统生效');
    } else if (code == 1605) {
      context.log('卸载项已不存在');
    } else if (code != 0) {
      throw Exception('卸载程序退出码 $code');
    } else {
      context.success('卸载程序执行完成');
    }
    await Future<void>.delayed(const Duration(seconds: 2));
  }

  /// 查找注册表中的卸载项，按 DisplayName 前缀匹配。
  Future<List<_UninstallEntry>> _findUninstallEntries(
    ToolDefinition tool,
    TaskContext context,
  ) async {
    final needle = (tool.uninstall?.displayName ?? tool.name).trim().toLowerCase();
    final script =
        '''
\$keys = @(
  'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*',
  'HKLM:\\SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*',
  'HKCU:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*'
)
Get-ItemProperty -Path \$keys -ErrorAction SilentlyContinue |
  Where-Object { \$_.DisplayName -and -not \$_.SystemComponent -and \$_.UninstallString -and \$_.DisplayName.ToString().Trim().ToLower().StartsWith(${ProcessRunner.psQuote(needle)}) } |
  Select-Object DisplayName, InstallLocation, UninstallString, QuietUninstallString, PSPath |
  ConvertTo-Json -Compress -Depth 3
''';

    final result = await ProcessRunner.powershell(
      script,
      timeout: const Duration(seconds: 30),
    );
    final output = result.stdout.trim();
    if (!result.ok || output.isEmpty) {
      if (!result.ok) {
        context.warning('读取卸载项失败：${result.combined}');
      }
      return const [];
    }

    Object? data;
    try {
      data = jsonDecode(output);
    } catch (_) {
      context.warning('卸载项解析失败');
      return const [];
    }

    final items = data is List ? data : [data];
    final entries = <_UninstallEntry>[];
    for (final item in items) {
      if (item is! Map) continue;
      final displayName = '${item['DisplayName'] ?? ''}'.trim();
      final uninstallString = '${item['UninstallString'] ?? ''}'.trim();
      if (displayName.isEmpty || uninstallString.isEmpty) continue;
      final pspath = '${item['PSPath'] ?? ''}'.toLowerCase();
      entries.add(
        _UninstallEntry(
          displayName: displayName,
          installLocation: '${item['InstallLocation'] ?? ''}'.trim().isEmpty
              ? null
              : '${item['InstallLocation']}'.trim(),
          uninstallString: uninstallString,
          quietUninstallString: '${item['QuietUninstallString'] ?? ''}'.trim().isEmpty
              ? null
              : '${item['QuietUninstallString']}'.trim(),
          machineWide: pspath.contains('hkey_local_machine'),
        ),
      );
    }
    return entries;
  }

  /// 多个卸载项时，用本机安装路径与版本号挑选最匹配的一项。
  Future<_UninstallEntry> _pickEntry(
    List<_UninstallEntry> entries,
    UninstallRequest request,
    TaskContext context,
  ) async {
    if (entries.length == 1) return entries.first;

    final detected = await const ToolDetector().detect(request.tool);
    final executable = detected.executablePath?.toLowerCase();
    if (executable != null) {
      for (final entry in entries) {
        final location = entry.installLocation?.toLowerCase();
        if (location != null &&
            location.isNotEmpty &&
            executable.startsWith(location)) {
          return entry;
        }
      }
    }

    final version = request.version;
    if (version != null && version.isNotEmpty) {
      for (final entry in entries) {
        if (entry.displayName.contains(version)) return entry;
      }
    }

    context.log('多个匹配卸载项：${entries.map((entry) => entry.displayName).join('、')}');
    throw Exception('找到多个匹配的 ${request.tool.name} 卸载项，请在系统“应用和功能”中手动卸载');
  }

  Future<void> _removeManagedInstall(
    UninstallRequest request,
    InstallActionConfig action,
    TaskContext context,
  ) async {
    if (action.manager != 'rustup') {
      throw Exception('不支持的安装管理器：${action.manager ?? '未指定'}');
    }

    final tool = request.tool;
    if (request.scope == InstallScope.user) {
      final cargoBin = expandEnvironment(action.path ?? r'%USERPROFILE%\.cargo\bin');
      final rustup = p.join(cargoBin, 'rustup.exe');
      if (File(rustup).existsSync()) {
        context.progress(0.3, '运行 rustup self uninstall');
        final result = await ProcessRunner.run(
          rustup,
          ['self', 'uninstall', '-y'],
          timeout: const Duration(minutes: 10),
        );
        if (result.ok) {
          context.success('rustup 已卸载');
        } else {
          context.warning('rustup 卸载失败：${result.combined}');
        }
      } else {
        context.warning('未找到 rustup，可手动删除 ~/.rustup 与 ~/.cargo');
      }
    } else {
      final base = expandEnvironment(
        action.baseDir ?? r'%ProgramData%\dtcHelper\rust',
      );
      final script =
          '''
\$ErrorActionPreference = 'Stop'
\$base = ${ProcessRunner.psQuote(base)}
\$env:RUSTUP_HOME = Join-Path \$base 'rustup'
\$env:CARGO_HOME = Join-Path \$base 'cargo'
\$rustup = Join-Path \$env:CARGO_HOME 'bin\\rustup.exe'
if (Test-Path -LiteralPath \$rustup) {
  try { & \$rustup self uninstall -y | Out-Null } catch { }
}
if (Test-Path -LiteralPath \$base) { Remove-Item -LiteralPath \$base -Recurse -Force }
\$prefix = \$base.ToLower()
\$entries = @([Environment]::GetEnvironmentVariable('Path', 'Machine') -split ';' | Where-Object { \$_ -and \$_.Trim() -ne '' -and -not \$_.Trim().ToLower().StartsWith(\$prefix) })
[Environment]::SetEnvironmentVariable('Path', (\$entries -join ';'), 'Machine')
[Environment]::SetEnvironmentVariable('RUSTUP_HOME', \$null, 'Machine')
[Environment]::SetEnvironmentVariable('CARGO_HOME', \$null, 'Machine')
''';

      context.progress(0.3, '删除 Rust 工具链（需要管理员权限）');
      final code = await Elevation.runPowerShell(
        script,
        timeout: const Duration(minutes: 20),
      );
      if (code != 0) {
        throw Exception(
          '${InstallScope.system.label} ${tool.name} 卸载失败，退出码 $code',
        );
      }
      context.success('已删除 $base');
    }
  }

  /// 删除安装时创建的当前用户开始菜单与桌面快捷方式。
  Future<void> _removeShortcuts(ToolDefinition tool, TaskContext context) async {
    final shortcut = tool.shortcut;
    if (shortcut == null) return;
    final name = (shortcut.name ?? tool.name).trim();
    if (name.isEmpty) return;
    await ShortcutManager.remove(name: name, context: context);
  }

  /// 清理用户 PATH 与安装时写入的环境变量。
  Future<void> _cleanUserEnvironment(
    UninstallRequest request,
    InstallActionConfig action,
    TaskContext context,
  ) async {
    final tool = request.tool;
    final prefixes = <String>{};

    if (request.scope == InstallScope.user) {
      switch (action.mode) {
        case InstallMode.portable:
          prefixes.add(p.join(DataPaths.toolchainsDir, tool.id));
          break;
        case InstallMode.manager:
          // npm 全局目录为多个 CLI 共用，卸载时保留 PATH 条目。
          if (action.manager != 'npm' &&
              action.path != null &&
              action.path!.isNotEmpty) {
            prefixes.add(expandEnvironment(action.path!));
          }
          break;
        case InstallMode.installer:
          if ((tool.uninstall?.script ?? '').trim().isNotEmpty) {
            prefixes.add(p.join(DataPaths.toolchainsDir, tool.id));
          }
          break;
      }
    }

    if (prefixes.isNotEmpty) {
      final current = await environment.getPath(InstallScope.user);
      final remaining = PathUtils.splitPath(current)
          .where(
            (entry) => !prefixes.any((prefix) => PathUtils.isInside(entry, prefix)),
          )
          .toList();
      final value = remaining.join(';');
      if (value != current) {
        await environment.setPath(value, InstallScope.user);
        context.log('已从用户 PATH 移除 ${tool.name} 条目');
      }
    }

    if (action.mode == InstallMode.portable) {
      for (final key in action.env.keys) {
        final value = await environment.getVariable(key, InstallScope.user);
        if (value == null) continue;
        if (!PathUtils.isInside(value, DataPaths.toolchainsDir)) continue;
        await environment.removeVariable(key, InstallScope.user);
        context.log('已删除用户环境变量 $key');
      }
    }

    // 收集所有软件源声明的环境变量取值，兼容带 {{mirror}} 的模板。
    final envCandidates = <String, Set<String>>{};
    for (final source in tool.packageSources) {
      for (final entry in source.env.entries) {
        final candidates = envCandidates.putIfAbsent(entry.key, () => <String>{});
        candidates.add(entry.value.trim());
        for (final mirror in tool.mirrors) {
          try {
            candidates.add(
              renderTemplate(entry.value, {
                ...tool.builtinVariables,
                'mirror': PathUtils.trimUrl(mirror.baseUrl),
              }).trim(),
            );
          } catch (_) {
            // 模板变量无法渲染时忽略该候选值。
          }
        }
      }
    }
    for (final entry in envCandidates.entries) {
      final value = await environment.getVariable(entry.key, InstallScope.user);
      if (value == null || !entry.value.contains(value.trim())) continue;
      await environment.removeVariable(entry.key, InstallScope.user);
      context.log('已删除用户环境变量 ${entry.key}');
    }

    if (request.scope == InstallScope.user) {
      for (final key in tool.uninstall?.envKeys ?? const <String>[]) {
        final value = await environment.getVariable(key, InstallScope.user);
        if (value == null) continue;
        // 仅清理指向本应用工具目录的值，避免覆盖用户原有配置。
        if (!PathUtils.isInside(value, DataPaths.toolchainsDir)) continue;
        await environment.removeVariable(key, InstallScope.user);
        context.log('已删除用户环境变量 $key');
      }
    }
  }

  _UninstallCommand _withSilentArgs(
    _UninstallCommand command,
    List<String> args,
  ) {
    if (p.basename(command.executable).toLowerCase() == 'msiexec.exe') {
      final guid = RegExp(r'\{[A-Fa-f0-9-]+\}').firstMatch(command.arguments);
      if (guid != null) {
        return _UninstallCommand(
          command.executable,
          '/X${guid.group(0)} /qn /norestart',
        );
      }
    }
    if (args.isEmpty) return command;
    final joined = args.join(' ');
    return _UninstallCommand(
      command.executable,
      command.arguments.isEmpty ? joined : '${command.arguments} $joined',
    );
  }

  _UninstallCommand? _parseCommand(String raw) {
    final text = raw.trim();
    if (text.isEmpty) return null;
    if (text.startsWith('"')) {
      final end = text.indexOf('"', 1);
      if (end <= 1) return null;
      return _UninstallCommand(
        text.substring(1, end),
        text.substring(end + 1).trim(),
      );
    }
    final index = text.indexOf(' ');
    if (index < 0) return _UninstallCommand(text, '');
    return _UninstallCommand(
      text.substring(0, index),
      text.substring(index + 1).trim(),
    );
  }

  static List<String> _splitCommandLine(String raw) {
    final args = <String>[];
    final buffer = StringBuffer();
    var inQuotes = false;
    for (var index = 0; index < raw.length; index++) {
      final char = raw[index];
      if (char == '"') {
        inQuotes = !inQuotes;
        continue;
      }
      if (!inQuotes && (char == ' ' || char == '\t')) {
        if (buffer.isNotEmpty) {
          args.add(buffer.toString());
          buffer.clear();
        }
        continue;
      }
      buffer.write(char);
    }
    if (buffer.isNotEmpty) args.add(buffer.toString());
    return args;
  }
}
