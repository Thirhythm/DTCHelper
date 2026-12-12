import 'dart:io';

import 'package:path/path.dart' as p;

import '../models/tool_definition.dart';
import '../registry/tool_registry.dart';
import '../system/archive_extractor.dart';
import '../system/data_paths.dart';
import '../system/download_client.dart';
import '../system/environment_service.dart';
import '../system/format.dart';
import '../system/process_runner.dart';
import '../tasks/task.dart';
import 'flow_config.dart';

/// 执行 YAML 配置流程。
class FlowEngine {
  FlowEngine({
    required this.downloads,
    required this.extractor,
    required this.environment,
  });

  final DownloadClient downloads;
  final ArchiveExtractor extractor;
  final EnvironmentService environment;

  Future<void> run(FlowConfig flow, TaskContext context) async {
    if (flow.hasErrors) {
      final errors = flow.issues.where((issue) => issue.isError).map((issue) => issue.message).join('；');
      throw Exception('流程校验失败：$errors');
    }

    final variables = <String, String>{...FlowBuiltins.values(), ...flow.variables};
    final runtimeEnvironment = await environment.buildEnvironment(
      extraPathDirs: _managedBinDirs(),
    );

    context.log('运行流程「${flow.name}」，共 ${flow.steps.length} 个步骤');
    for (var index = 0; index < flow.steps.length; index++) {
      context.checkCanceled();
      final step = flow.steps[index];
      final base = index / flow.steps.length;
      final span = 1 / flow.steps.length;
      context.progress(base, '步骤 ${index + 1}/${flow.steps.length}：${step.name}');
      context.log('▶ [${index + 1}] ${step.name}（${step.type}）');

      try {
        await _runStep(
          step,
          variables,
          runtimeEnvironment,
          context,
          base,
          span,
        );
      } catch (error) {
        context.error('步骤「${step.name}」失败：$error');
        rethrow;
      }
    }

    context.progress(1, '流程执行完成');
    context.success('流程「${flow.name}」执行完成');
  }

  Future<void> _runStep(
    FlowStep step,
    Map<String, String> variables,
    Map<String, String> runtimeEnvironment,
    TaskContext context,
    double base,
    double span,
  ) async {
    switch (step.type) {
      case 'download':
        final url = _resolve(step.getString('url') ?? '', variables);
        final dest = p.normalize(_resolve(step.getString('dest') ?? '', variables));
        final file = File(dest);
        await file.parent.create(recursive: true);
        context.log('下载 $url → $dest');
        await downloads.download(
          url,
          file,
          isCanceled: () => context.isCanceled,
          onProgress: (received, total) {
            final fraction = total != null && total > 0 ? received / total : 0.0;
            context.progress(base + span * fraction, '下载中 ${formatBytes(received)}');
          },
        );
        context.success('已下载 $dest');
        break;

      case 'extract':
        final archive = p.normalize(_resolve(step.getString('archive') ?? '', variables));
        final dest = p.normalize(_resolve(step.getString('dest') ?? '', variables));
        context.log('解压 $archive → $dest');
        final root = await extractor.extract(File(archive), Directory(dest));
        context.success('解压完成：$root');
        break;

      case 'run':
        final command = _resolve(step.getString('command') ?? '', variables);
        final args = step.getStringList('args').map((arg) => _resolve(arg, variables)).toList();
        final cwd = step.getString('cwd');
        final timeout = Duration(seconds: step.getNumber('timeout')?.toInt() ?? 600);
        final allowFailure = step.getBool('allowFailure');
        context.log('执行：$command ${args.join(' ')}');
        final result = await ProcessRunner.run(
          command,
          args,
          workingDirectory: cwd == null ? null : p.normalize(_resolve(cwd, variables)),
          environment: runtimeEnvironment,
          runInShell: true,
          timeout: timeout,
        );
        final output = result.combined;
        if (output.isNotEmpty) {
          context.log(output.length > 1600 ? '${output.substring(0, 1600)}\n…' : output);
        }
        if (!result.ok) {
          final message = '命令退出码 ${result.exitCode}';
          if (allowFailure) {
            context.warning('$message（allowFailure=true，继续执行）');
          } else {
            throw Exception(message);
          }
        } else {
          context.success('命令执行成功');
        }
        break;

      case 'path':
        final action = step.getString('action') ?? 'add';
        final target = p.normalize(_resolve(step.getString('path') ?? '', variables));
        final scope = _scope(step.getString('scope'));
        if (scope == InstallScope.system) {
          context.log('${scope.label} PATH 修改将请求管理员权限');
        }
        if (action == 'add') {
          await environment.addToPath([target], scope: scope);
          context.success('已加入 ${scope.label} PATH：$target');
        } else {
          await environment.removeFromPath(
            (entry) => p.equals(entry, target) || entry.toLowerCase() == target.toLowerCase(),
            scope: scope,
          );
          context.success('已从 ${scope.label} PATH 移除：$target');
        }
        break;

      case 'env':
        final name = _resolve(step.getString('key') ?? '', variables);
        final scope = _scope(step.getString('scope'));
        if (step.args.containsKey('value')) {
          final value = _resolve(step.getString('value') ?? '', variables);
          await environment.setVariable(name, value, scope);
          context.success('已设置 ${scope.label} 环境变量 $name=$value');
        } else {
          await environment.removeVariable(name, scope);
          context.success('已删除 ${scope.label} 环境变量 $name');
        }
        break;

      case 'mkdir':
        final target = p.normalize(_resolve(step.getString('path') ?? '', variables));
        await Directory(target).create(recursive: true);
        context.success('已创建目录 $target');
        break;

      case 'copy':
        final from = p.normalize(_resolve(step.getString('from') ?? '', variables));
        final to = p.normalize(_resolve(step.getString('to') ?? '', variables));
        await _copyEntity(from, to);
        context.success('已复制 $from → $to');
        break;

      case 'delete':
        final target = p.normalize(_resolve(step.getString('path') ?? '', variables));
        if (await Directory(target).exists()) {
          await Directory(target).delete(recursive: true);
          context.success('已删除目录 $target');
        } else if (await File(target).exists()) {
          await File(target).delete();
          context.success('已删除文件 $target');
        } else {
          context.warning('路径不存在，跳过删除：$target');
        }
        break;

      default:
        throw Exception('不支持的步骤类型：${step.type}');
    }
  }

  InstallScope _scope(String? value) =>
      value == 'system' ? InstallScope.system : InstallScope.user;

  String _resolve(String input, Map<String, String> variables) {
    var current = input;
    for (var depth = 0; depth < 10; depth++) {
      var replaced = false;
      final next = current.replaceAllMapped(RegExp(r'\$\{([^}]+)\}'), (match) {
        final name = match.group(1)!.trim();
        final value = variables[name];
        if (value == null) {
          throw Exception('未定义的变量：$name');
        }
        replaced = true;
        return value;
      });
      if (!replaced) return next;
      current = next;
    }
    throw Exception('变量展开层级过深，可能存在循环引用：$input');
  }

  List<String> _managedBinDirs() {
    final result = <String>[];
    final seen = <String>{};
    for (final tool in ToolRegistry.tools) {
      final current = Directory(DataPaths.toolCurrentDir(tool.id));
      if (!current.existsSync()) continue;
      final bin = p.normalize(p.join(current.path, tool.managedBinRelative));
      if (seen.add(bin.toLowerCase())) result.add(bin);
    }
    return result;
  }

  Future<void> _copyEntity(String from, String to) async {
    final type = FileSystemEntity.typeSync(from);
    if (type == FileSystemEntityType.directory) {
      await Directory(to).create(recursive: true);
      await for (final entity in Directory(from).list()) {
        await _copyEntity(entity.path, p.join(to, p.basename(entity.path)));
      }
      return;
    }
    if (type == FileSystemEntityType.file) {
      await File(to).parent.create(recursive: true);
      await File(from).copy(to);
      return;
    }
    throw Exception('源路径不存在：$from');
  }

}
