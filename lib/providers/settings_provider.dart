import 'dart:convert';
import 'dart:io';

import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../core/models/tool_definition.dart';
import '../core/system/data_paths.dart';

/// 本应用执行过的安装记录，用于首页展示“已配置工具链”。
class InstallRecord {
  const InstallRecord({
    required this.scope,
    required this.version,
    required this.installedAt,
  });

  final InstallScope scope;
  final String? version;
  final DateTime installedAt;

  factory InstallRecord.fromJson(Map<String, dynamic> json) {
    return InstallRecord(
      scope: json['scope'] == 'system' ? InstallScope.system : InstallScope.user,
      version: json['version']?.toString(),
      installedAt: DateTime.tryParse('${json['installedAt']}') ?? DateTime.now(),
    );
  }

  Map<String, dynamic> toJson() => {
        'scope': scope.name,
        'version': version,
        'installedAt': installedAt.toIso8601String(),
      };

  @override
  bool operator ==(Object other) =>
      other is InstallRecord &&
      other.scope == scope &&
      other.version == version &&
      other.installedAt == installedAt;

  @override
  int get hashCode => Object.hash(scope, version, installedAt);
}

/// 应用设置（不可变）。
class AppSettings {
  const AppSettings({
    this.installs = const {},
    this.defaultScope = InstallScope.user,
    this.configureMirrorEnv = true,
    this.autoClearDownloadCache = false,
  });

  final Map<String, InstallRecord> installs;
  final InstallScope defaultScope;
  final bool configureMirrorEnv;

  /// 任务结束后自动清空下载缓存目录。
  final bool autoClearDownloadCache;

  AppSettings copyWith({
    Map<String, InstallRecord>? installs,
    InstallScope? defaultScope,
    bool? configureMirrorEnv,
    bool? autoClearDownloadCache,
  }) {
    return AppSettings(
      installs: installs ?? this.installs,
      defaultScope: defaultScope ?? this.defaultScope,
      configureMirrorEnv: configureMirrorEnv ?? this.configureMirrorEnv,
      autoClearDownloadCache: autoClearDownloadCache ?? this.autoClearDownloadCache,
    );
  }

  factory AppSettings.fromJson(Map<String, dynamic> json) {
    final installs = <String, InstallRecord>{};
    final rawInstalls = json['installs'];
    if (rawInstalls is Map) {
      rawInstalls.forEach((key, value) {
        if (value is Map) {
          installs['$key'] = InstallRecord.fromJson(Map<String, dynamic>.from(value));
        }
      });
    }
    return AppSettings(
      installs: installs,
      defaultScope: json['defaultScope'] == 'system' ? InstallScope.system : InstallScope.user,
      configureMirrorEnv: json['configureMirrorEnv'] != false,
      autoClearDownloadCache: json['autoClearDownloadCache'] == true,
    );
  }

  Map<String, dynamic> toJson() => {
        'installs': installs.map((key, value) => MapEntry(key, value.toJson())),
        'defaultScope': defaultScope.name,
        'configureMirrorEnv': configureMirrorEnv,
        'autoClearDownloadCache': autoClearDownloadCache,
      };
}

/// 设置状态：读取与持久化 settings.json。
class SettingsNotifier extends Notifier<AppSettings> {
  final File _file = File(DataPaths.settingsFile);

  /// 串行化写入，避免连续修改时并发写坏 settings.json。
  Future<void> _lastWrite = Future<void>.value();

  @override
  AppSettings build() => const AppSettings();

  Future<void> load() async {
    var settings = const AppSettings();
    try {
      if (await _file.exists()) {
        final data = jsonDecode(await _file.readAsString());
        if (data is Map<String, dynamic>) {
          settings = AppSettings.fromJson(data);
        }
      }
    } catch (_) {
      settings = const AppSettings();
    }
    state = settings;
  }

  Future<void> save() {
    final content = const JsonEncoder.withIndent('  ').convert(state.toJson());
    final write = _lastWrite.then((_) async {
      await _file.parent.create(recursive: true);
      await _file.writeAsString(content);
    });
    _lastWrite = write.catchError((_) {});
    return write;
  }

  Future<void> update(AppSettings Function(AppSettings settings) change) async {
    state = change(state);
    await save();
  }
}

final settingsProvider = NotifierProvider<SettingsNotifier, AppSettings>(SettingsNotifier.new);
