import 'dart:io';

import 'package:path/path.dart' as p;

import '../installer/version_resolver.dart';
import '../models/tool_definition.dart';
import '../models/toolchain_info.dart';
import '../registry/tool_registry.dart';
import '../system/data_paths.dart';
import '../system/file_pattern.dart';
import '../system/path_utils.dart';
import '../system/process_runner.dart';

/// 检测本机工具链：受管目录 → 常见安装目录 → PATH。
class ToolDetector {
  const ToolDetector();

  /// 单次版本命令的最长等待时间。
  static const Duration _versionTimeout = Duration(seconds: 8);

  /// 并行探测版本的并发上限。
  static const int _probeConcurrency = 6;

  /// 分两阶段检测：先只做文件系统定位并立即返回结果，
  /// 再并发执行版本命令逐个回调，避免界面等待所有子进程。
  Future<List<ToolchainInfo>> detectAll({
    void Function(ToolchainInfo info)? onResult,
  }) async {
    final tools = ToolRegistry.tools;
    if (tools.isEmpty) return const [];

    final locations = <List<String>>[];
    final results = <ToolchainInfo>[];
    for (final tool in tools) {
      final candidates = _locate(tool);
      locations.add(candidates);
      final info = _infoFromLocation(tool, candidates);
      results.add(info);
      onResult?.call(info);
    }

    var next = 0;
    Future<void> worker() async {
      while (true) {
        final index = next++;
        if (index >= tools.length) return;
        final tool = tools[index];
        final info = results[index];
        // 未安装、无需版本命令或已有受管版本记录的工具直接使用定位结果。
        if (!info.isInstalled || !tool.detectVersion || info.version != null) {
          continue;
        }

        final errors = <String>[];
        final probed = await _probe(tool, locations[index], errors);
        results[index] = probed ??
            ToolchainInfo(
              definition: tool,
              state: ToolchainState.missing,
              message: errors.isEmpty ? '未检测到安装' : errors.first,
            );
        onResult?.call(results[index]);
      }
    }

    await Future.wait([
      for (var i = 0; i < _probeConcurrency && i < tools.length; i++) worker(),
    ]);
    return results;
  }

  /// 单个工具的完整检测（定位 + 版本探测），供安装、卸载流程复用。
  Future<ToolchainInfo> detect(ToolDefinition tool) async {
    final candidates = _locate(tool);
    final info = _infoFromLocation(tool, candidates);
    if (!info.isInstalled || !tool.detectVersion || info.version != null) {
      return info;
    }

    final errors = <String>[];
    final probed = await _probe(tool, candidates, errors);
    return probed ??
        ToolchainInfo(
          definition: tool,
          state: ToolchainState.missing,
          message: errors.isEmpty ? '未检测到安装' : errors.first,
        );
  }

  /// 收集所有存在的候选可执行文件，顺序即优先级。
  List<String> _locate(ToolDefinition tool) {
    final candidates = <String>[];
    final managed = _managedExecutable(tool);
    if (managed != null) candidates.add(managed);
    for (final known in tool.knownPaths) {
      candidates.addAll(expandFilePattern(_expandEnv(known)));
    }
    candidates.addAll(_pathCandidates(tool));

    final seen = <String>{};
    final result = <String>[];
    for (final candidate in candidates) {
      final normalized = p.normalize(candidate);
      if (seen.add(normalized.toLowerCase())) result.add(normalized);
    }
    return result;
  }

  ToolchainInfo _infoFromLocation(
    ToolDefinition tool,
    List<String> candidates,
  ) {
    if (candidates.isEmpty) {
      return ToolchainInfo(
        definition: tool,
        state: ToolchainState.missing,
        message: '未检测到安装',
      );
    }

    final path = candidates.first;
    final managed = path.toLowerCase().startsWith(
      DataPaths.toolchainsDir.toLowerCase(),
    );
    // 受管安装的版本记录可信，直接据此判断是否需要升级，无需执行版本命令。
    final version = managed ? managedVersion(tool.id) : null;
    final outdated = version != null && _isOutdated(tool, version);
    return ToolchainInfo(
      definition: tool,
      state: outdated ? ToolchainState.outdated : ToolchainState.installed,
      version: version,
      executablePath: path,
      source: _sourceLabel(path),
      message: outdated ? '可升级到 ${tool.fallbackVersion}' : null,
    );
  }

  Future<ToolchainInfo?> _probe(
    ToolDefinition tool,
    Iterable<String> candidates,
    List<String> errors,
  ) async {
    for (final candidate in candidates) {
      if (!File(candidate).existsSync()) continue;

      final output = await ProcessRunner.run(
        candidate,
        tool.versionArgs,
        timeout: _versionTimeout,
        runInShell:
            candidate.toLowerCase().endsWith('.cmd') ||
            candidate.toLowerCase().endsWith('.bat'),
      );
      final version = _parseVersion(tool, output.combined);
      if (version == null || version.isEmpty) {
        if (errors.isEmpty) errors.add('无法读取版本输出');
        continue;
      }

      final outdated = _isOutdated(tool, version);
      return ToolchainInfo(
        definition: tool,
        state: outdated ? ToolchainState.outdated : ToolchainState.installed,
        version: version,
        executablePath: candidate,
        source: _sourceLabel(candidate),
        message: outdated ? '可升级到 ${tool.fallbackVersion}' : null,
      );
    }
    return null;
  }

  String? _managedExecutable(ToolDefinition tool) {
    final programFiles =
        Platform.environment['ProgramFiles'] ?? r'C:\Program Files';
    final currentDirs = [
      DataPaths.toolCurrentDir(tool.id),
      p.join(programFiles, 'dtcHelper', 'toolchains', tool.id, 'current'),
    ];
    for (final dir in currentDirs) {
      final executable = p.join(dir, tool.managedBinRelative, tool.executable);
      final matches = expandFilePattern(executable);
      if (matches.isNotEmpty) return matches.first;
    }
    return null;
  }

  /// 受管安装的版本号（current.txt），用于 UI 展示。
  static String? managedVersion(String toolId) {
    final file = File(DataPaths.toolCurrentFile(toolId));
    if (!file.existsSync()) return null;
    final value = file.readAsStringSync().trim();
    return value.isEmpty ? null : value;
  }

  /// 直接扫描 PATH 目录定位可执行文件，避免为每个工具启动 where.exe。
  List<String> _pathCandidates(ToolDefinition tool) {
    final executable = tool.executable;
    if (executable.contains('*')) return const [];
    // 同时匹配同名的 .exe/.cmd/.bat，兼容 npm/scoop 等生成的包装脚本。
    final base = p.extension(executable).isEmpty
        ? executable
        : p.basenameWithoutExtension(executable);
    final names = <String>{
      executable,
      '$base.exe',
      '$base.cmd',
      '$base.bat',
    }.toList();

    final pathValue =
        Platform.environment['Path'] ?? Platform.environment['PATH'] ?? '';
    final results = <String>[];
    for (final entry in PathUtils.splitPath(pathValue)) {
      var dir = entry;
      if (dir.length >= 2 && dir.startsWith('"') && dir.endsWith('"')) {
        dir = dir.substring(1, dir.length - 1);
      }
      // 跳过应用商店别名，避免探测时误启动商店。
      if (dir.toLowerCase().contains('windowsapps')) continue;
      for (final name in names) {
        final candidate = p.join(dir, name);
        if (File(candidate).existsSync()) results.add(candidate);
      }
    }
    return results;
  }

  String? _parseVersion(ToolDefinition tool, String output) {
    if (output.trim().isEmpty) return null;
    final pattern = tool.versionRegex ?? r'(\d+\.\d+(?:\.\d+)?)';
    final match = RegExp(pattern, multiLine: true).firstMatch(output);
    if (match == null) return null;
    return (match.groupCount >= 1 ? match.group(1) : match.group(0))?.trim();
  }

  bool _isOutdated(ToolDefinition tool, String version) {
    final recommended = tool.fallbackVersion;
    if (recommended == null) return false;
    // 仅当本机版本低于推荐版本时提示升级，避免把更新的版本误判为过期。
    return VersionUtils.compare(version, recommended) < 0;
  }

  String _sourceLabel(String executablePath) {
    final lower = executablePath.toLowerCase();
    if (lower.startsWith(DataPaths.toolchainsDir.toLowerCase())) {
      return '受管安装（${InstallScope.user.label}）';
    }
    if (lower.contains(r'\program files') || lower.contains(r'\programdata')) {
      return '系统安装';
    }
    if (lower.contains(r'\appdata\local')) {
      return '用户安装';
    }
    return 'PATH 安装';
  }

  static String _expandEnv(String value) {
    return value.replaceAllMapped(RegExp(r'%([^%]+)%'), (match) {
      final key = match.group(1)!;
      final env = Platform.environment;
      for (final entry in env.entries) {
        if (entry.key.toLowerCase() == key.toLowerCase()) return entry.value;
      }
      return match.group(0)!;
    });
  }
}
