import 'package:yaml/yaml.dart';

import '../models/mirror.dart';
import '../models/tool_definition.dart';
import 'yaml_utils.dart';

/// 工具链配置校验失败。
class ToolConfigException implements Exception {
  const ToolConfigException(this.source, this.errors);

  final String source;
  final List<String> errors;

  @override
  String toString() => errors.map((error) => '$source：$error').join('；');
}

/// 将单个工具链 YAML 解析为定义；收集全部错误后一次性抛出。
class ToolConfigParser {
  ToolConfigParser._();

  static const Set<String> _sourceTypes = {
    'json',
    'listing',
    'textRegex',
    'githubRelease',
    'jsonIndex',
    'constant',
  };

  static ToolDefinition parse(String content, {required String source}) {
    Object? raw;
    try {
      raw = loadYaml(content);
    } catch (error) {
      throw ToolConfigException(source, ['YAML 解析失败：$error']);
    }

    final map = YamlValue.asMap(raw);
    if (map == null) {
      throw ToolConfigException(source, ['顶层必须是键值映射']);
    }

    final errors = <String>[];
    final schema = map['schema'];
    if (schema != 1 && schema != '1') {
      errors.add('缺少或不受支持的 schema，应为 schema: 1');
    }

    final id = YamlValue.text(map['id']) ?? '';
    if (id.isEmpty) {
      errors.add('缺少 id');
    } else if (!RegExp(r'^[a-z0-9][a-z0-9_-]*$').hasMatch(id)) {
      errors.add('id 只能包含小写字母、数字、- 和 _');
    }

    final name = YamlValue.text(map['name']) ?? '';
    if (name.isEmpty) errors.add('缺少 name');

    final description = YamlValue.text(map['description']) ?? '';
    final categoryText = YamlValue.text(map['category']) ?? 'runtime';
    final category = _category(categoryText);
    if (category == null) {
      errors.add(
        'category 不受支持：$categoryText（可选 runtime/buildTool/framework/database/gameEngine/mobile/editor/aiAgent/utility）',
      );
    }

    final iconText = YamlValue.text(map['icon']);
    final iconAsset = iconText == null || iconText.isEmpty
        ? ''
        : (iconText.startsWith('assets/') ||
                  iconText.startsWith('http://') ||
                  iconText.startsWith('https://')
              ? iconText
              : 'assets/icons/$iconText');
    final homepage = YamlValue.text(map['homepage']) ?? '';

    final detectMap = YamlValue.asMap(map['detect']) ?? const {};
    final executable = YamlValue.text(detectMap['executable']) ?? '';
    if (executable.isEmpty) errors.add('缺少 detect.executable');
    final versionArgs = YamlValue.stringList(detectMap['versionArgs']);
    final versionRegex = YamlValue.text(detectMap['versionRegex']);
    final detectVersion = !(YamlValue.boolValue(detectMap['skipVersion']) ?? false);
    final knownPaths = YamlValue.stringList(detectMap['knownPaths']);
    final managedBin = YamlValue.text(detectMap['managedBin']) ?? '';

    final version = _parseVersion(map['version'], errors);

    final artifacts = _parseArtifacts(map['artifacts'], errors, 'artifacts');
    final install = _parseInstall(map['install'], errors);
    final uninstall = _parseUninstall(map['uninstall']);
    final shortcut = _parseShortcut(map['shortcut'], errors);
    final packageSources = _parsePackageSources(
      map['packageSources'],
      map['mirrorEnv'],
      errors,
    );
    final extensions = _parseExtensions(map['extensions'], errors);
    final addons = _parseAddons(map['addons'], errors);
    final extensionArgs = YamlValue.stringList(map['extensionArgs']);
    final localeFile = YamlValue.text(map['localeFile']);
    final warnings = YamlValue.stringList(map['warnings']);
    final supportsVersionInput = YamlValue.boolValue(map['allowVersionInput']) ?? true;
    final variables = YamlValue.stringMap(
      map['variables'],
      onInvalid: (key) => errors.add('variables.$key 必须是字符串'),
    );
    final requires = YamlValue.stringList(map['requires']);

    final mirrors = <MirrorOption>[];
    final mirrorEntries = <Object?>[];
    final mirrorsRaw = map['mirrors'];
    if (mirrorsRaw is Map) {
      for (final entry in mirrorsRaw.entries) {
        final item = YamlValue.asMap(entry.value);
        if (item == null) {
          errors.add('mirrors.${entry.key} 必须是键值映射');
          continue;
        }
        mirrorEntries.add({
          if (!item.containsKey('id')) 'id': '${entry.key}',
          ...item,
        });
      }
    } else {
      mirrorEntries.addAll(YamlValue.asList(mirrorsRaw));
    }
    if (mirrorEntries.isEmpty) {
      errors.add('mirrors 不能为空');
    } else {
      for (var index = 0; index < mirrorEntries.length; index++) {
        final mirror = _parseMirror(mirrorEntries[index], errors, index);
        if (mirror != null) mirrors.add(mirror);
      }
    }

    final defaultMirrorId = YamlValue.text(map['defaultMirror']);
    if (defaultMirrorId != null &&
        !mirrors.any((mirror) => mirror.id == defaultMirrorId)) {
      errors.add('defaultMirror 未在 mirrors 中定义：$defaultMirrorId');
    }

    if (errors.isNotEmpty) {
      throw ToolConfigException(source, errors);
    }

    return ToolDefinition(
      id: id,
      name: name,
      description: description,
      category: category!,
      iconAsset: iconAsset,
      executable: executable,
      versionArgs: versionArgs,
      versionRegex: versionRegex,
      detectVersion: detectVersion,
      knownPaths: knownPaths,
      managedBinRelative: managedBin,
      homepage: homepage,
      mirrors: mirrors,
      defaultMirrorId: defaultMirrorId,
      version: version,
      artifacts: artifacts,
      install: install,
      uninstall: uninstall,
      packageSources: packageSources,
      extensions: extensions,
      addons: addons,
      extensionArgs: extensionArgs,
      localeFile: localeFile,
      installWarnings: warnings,
      shortcut: shortcut,
      supportsVersionInput: supportsVersionInput,
      variables: variables,
      requires: requires,
      order: YamlValue.intValue(map['order']) ?? 0,
      sourcePath: source,
    );
  }

  static ToolCategory? _category(String value) {
    for (final category in ToolCategory.values) {
      if (category.name == value) return category;
    }
    return null;
  }

  static VersionSpec _parseVersion(Object? raw, List<String> errors) {
    final map = YamlValue.asMap(raw);
    if (map == null) {
      errors.add('缺少 version');
      return const VersionSpec();
    }

    final fallback = YamlValue.text(map['fallback']);
    final parts = <String, VersionPart>{};
    final partsRaw = YamlValue.asMap(map['parts']);
    partsRaw?.forEach((name, value) {
      final partMap = YamlValue.asMap(value);
      final pattern = YamlValue.text(partMap?['pattern']);
      if (pattern == null || pattern.isEmpty) {
        errors.add('version.parts.$name 缺少 pattern');
        return;
      }
      parts[name] = VersionPart(
        pattern: pattern,
        defaultValue: YamlValue.text(partMap?['default']),
      );
    });

    final sources = <VersionSource>[];
    final sourcesRaw = YamlValue.asList(map['sources']);
    if (sourcesRaw.isEmpty) {
      errors.add('version.sources 不能为空');
    } else {
      for (var index = 0; index < sourcesRaw.length; index++) {
        final source = _parseSource(sourcesRaw[index], errors, index);
        if (source != null) sources.add(source);
      }
    }

    final listSources = <VersionSource>[];
    if (map['list'] != null) {
      final listRaw = YamlValue.asList(map['list']);
      if (listRaw.isEmpty) {
        errors.add('version.list 必须是非空列表');
      } else {
        for (var index = 0; index < listRaw.length; index++) {
          final source = _parseSource(
            listRaw[index],
            errors,
            index,
            prefix: 'version.list',
          );
          if (source != null) listSources.add(source);
        }
      }
    }

    return VersionSpec(
      fallback: fallback,
      sources: sources,
      listSources: listSources,
      parts: parts,
    );
  }

  static VersionSource? _parseSource(
    Object? raw,
    List<String> errors,
    int index, {
    String prefix = 'version.sources',
  }) {
    final context = '$prefix[$index]';
    final map = YamlValue.asMap(raw);
    if (map == null) {
      errors.add('$context 必须是键值映射');
      return null;
    }

    final type = YamlValue.text(map['type']) ?? '';
    if (!_sourceTypes.contains(type)) {
      errors.add('$context.type 不受支持：$type');
      return null;
    }

    final urls = YamlValue.stringList(map['urls']);
    if (urls.isEmpty) {
      final single = YamlValue.text(map['url']);
      if (single != null && single.isNotEmpty) urls.add(single);
    }

    final filters = <VersionFilter>[];
    final filtersRaw = YamlValue.asList(map['filters']);
    if (filtersRaw.isNotEmpty) {
      for (final entry in filtersRaw) {
        final filterMap = YamlValue.asMap(entry);
        final path = YamlValue.text(filterMap?['path']);
        if (filterMap == null || path == null || path.isEmpty) {
          errors.add('$context.filters 项缺少 path');
          continue;
        }
        var matched = false;
        for (final op in const ['equals', 'notEquals', 'exists', 'matches']) {
          if (filterMap.containsKey(op)) {
            filters.add(
              VersionFilter(path: path, op: op, value: filterMap[op]),
            );
            matched = true;
          }
        }
        if (!matched) {
          errors.add(
            '$context.filters（$path）需要 equals/notEquals/exists/matches',
          );
        }
      }
    }

    final order = YamlValue.text(map['order']) ?? 'first';
    if (order != 'max' && order != 'min' && order != 'first') {
      errors.add('$context.order 只能是 max/min/first');
    }

    ProbeSpec? probe;
    final probeMap = YamlValue.asMap(map['probe']);
    if (probeMap != null) {
      final url = YamlValue.text(probeMap['url']);
      if (url == null || url.isEmpty) {
        errors.add('$context.probe 缺少 url');
      } else {
        probe = ProbeSpec(url: url, limit: YamlValue.intValue(probeMap['limit']) ?? 6);
      }
    }

    final pattern = YamlValue.text(map['pattern']);
    final listing = YamlValue.text(map['listing']);
    final api = YamlValue.text(map['api']);
    final assetPattern = YamlValue.text(map['assetPattern']);
    final downloadUrl = YamlValue.text(map['downloadUrl']);
    final constant = YamlValue.text(map['value']);
    final childUrl = YamlValue.text(map['childUrl']);
    final childRoot = YamlValue.text(map['childRoot']);

    switch (type) {
      case 'json':
      case 'listing':
      case 'textRegex':
        if (urls.isEmpty) errors.add('$context.urls 不能为空');
        if (type == 'listing' && (pattern == null || pattern.isEmpty)) {
          errors.add('$context 缺少 pattern');
        }
        if (type == 'textRegex' && (pattern == null || pattern.isEmpty)) {
          errors.add('$context 缺少 pattern');
        }
        break;
      case 'githubRelease':
        if (assetPattern == null || assetPattern.isEmpty) {
          errors.add('$context 缺少 assetPattern');
        }
        if (downloadUrl == null || downloadUrl.isEmpty) {
          errors.add('$context 缺少 downloadUrl');
        }
        if ((listing == null || listing.isEmpty) &&
            (api == null || api.isEmpty)) {
          errors.add('$context 需要 listing 或 api');
        }
        break;
      case 'jsonIndex':
        if (urls.isEmpty) errors.add('$context.urls 不能为空');
        if (childUrl == null || childUrl.isEmpty) {
          errors.add('$context 缺少 childUrl');
        }
        if (childRoot == null || childRoot.isEmpty) {
          errors.add('$context 缺少 childRoot');
        }
        if (YamlValue.text(map['output']) == null || YamlValue.text(map['output'])!.isEmpty) {
          errors.add('$context 缺少 output');
        }
        break;
      case 'constant':
        if (constant == null || constant.isEmpty) {
          errors.add('$context 缺少 value');
        }
        break;
    }

    return VersionSource(
      type: type,
      mirrorIds: YamlValue.stringList(map['mirrorIds']),
      urls: urls,
      root: YamlValue.text(map['root']),
      filters: filters,
      sortBy: YamlValue.text(map['sortBy']),
      output: YamlValue.text(map['output']),
      stripPrefix: YamlValue.text(map['stripPrefix']),
      stripSuffix: YamlValue.text(map['stripSuffix']),
      order: order,
      pattern: pattern,
      firstToken: YamlValue.boolValue(map['firstToken']) ?? false,
      probe: probe,
      listing: listing,
      api: api,
      assetPattern: assetPattern,
      downloadUrl: downloadUrl,
      downloadField: YamlValue.text(map['download']),
      downloadMatch: YamlValue.text(map['downloadMatch']),
      value: constant,
      childUrl: childUrl,
      childRoot: childRoot,
    );
  }

  static Map<InstallScope, ArtifactConfig> _parseArtifacts(
    Object? raw,
    List<String> errors,
    String context,
  ) {
    final result = <InstallScope, ArtifactConfig>{};
    final map = YamlValue.asMap(raw);
    if (map == null) return result;

    for (final scope in InstallScope.values) {
      final scopeMap = YamlValue.asMap(map[scope.name]);
      if (scopeMap == null) continue;
      final fileName = YamlValue.text(scopeMap['fileName']);
      final url = YamlValue.text(scopeMap['url']);
      if ((fileName == null || fileName.isEmpty) &&
          (url == null || url.isEmpty)) {
        errors.add('$context.${scope.name} 至少需要 fileName 或 url');
        continue;
      }
      result[scope] = ArtifactConfig(fileName: fileName, url: url);
    }
    return result;
  }

  static Map<InstallScope, InstallActionConfig> _parseInstall(
    Object? raw,
    List<String> errors,
  ) {
    final result = <InstallScope, InstallActionConfig>{};
    final map = YamlValue.asMap(raw);
    if (map == null) {
      errors.add('缺少 install');
      return result;
    }

    for (final scope in InstallScope.values) {
      final context = 'install.${scope.name}';
      final actionMap = YamlValue.asMap(map[scope.name]);
      // 允许工具只支持部分安装范围（如 Flutter 仅支持用户级）。
      if (actionMap == null) continue;

      final modeText = YamlValue.text(actionMap['mode']) ?? '';
      final mode = _installMode(modeText);
      if (mode == null) {
        errors.add(
          '$context.mode 不受支持：$modeText（可选 portable/installer/manager）',
        );
        continue;
      }

      final manager = YamlValue.text(actionMap['manager']);
      if (mode == InstallMode.manager && (manager == null || manager.isEmpty)) {
        errors.add('$context 缺少 manager');
      }

      final executable = YamlValue.text(actionMap['executable']);
      final args = YamlValue.stringList(actionMap['args']);
      final env = _parseStringMap(actionMap['env'], errors, '$context.env');

      ConfigFileSpec? configFile;
      final configMap = YamlValue.asMap(actionMap['configFile']);
      if (configMap != null) {
        final from = YamlValue.text(configMap['from']);
        final to = YamlValue.text(configMap['to']);
        if (from == null || from.isEmpty || to == null || to.isEmpty) {
          errors.add('$context.configFile 需要 from 和 to');
        } else {
          configFile = ConfigFileSpec(from: from, to: to);
        }
      }

      result[scope] = InstallActionConfig(
        mode: mode,
        manager: manager,
        executable: executable,
        args: args,
        env: env,
        configFile: configFile,
        path: YamlValue.text(actionMap['path']),
        baseDir: YamlValue.text(actionMap['baseDir']),
      );
    }
    if (result.isEmpty) {
      errors.add('install 需要至少声明 user 或 system 之一');
    }
    return result;
  }

  static UninstallSpec? _parseUninstall(Object? raw) {
    final map = YamlValue.asMap(raw);
    if (map == null) return null;
    return UninstallSpec(
      displayName: YamlValue.text(map['displayName']),
      args: YamlValue.stringList(map['args']),
      script: YamlValue.text(map['script']),
      envKeys: YamlValue.stringList(map['envKeys']),
    );
  }

  static ShortcutConfig? _parseShortcut(Object? raw, List<String> errors) {
    final map = YamlValue.asMap(raw);
    if (map == null) return null;
    final target = YamlValue.text(map['target']);
    if (target == null || target.isEmpty) {
      errors.add('shortcut 缺少 target');
      return null;
    }
    final name = YamlValue.text(map['name']);
    return ShortcutConfig(
      target: target,
      name: name == null || name.isEmpty ? null : name,
      args: YamlValue.stringList(map['args']),
      desktop: YamlValue.boolValue(map['desktop']) ?? true,
    );
  }

  static InstallMode? _installMode(String value) {
    switch (value) {
      case 'portable':
        return InstallMode.portable;
      case 'installer':
        return InstallMode.installer;
      case 'manager':
        return InstallMode.manager;
      default:
        return null;
    }
  }

  static MirrorOption? _parseMirror(
    Object? raw,
    List<String> errors,
    int index,
  ) {
    final context = 'mirrors[$index]';
    final map = YamlValue.asMap(raw);
    if (map == null) {
      errors.add('$context 必须是键值映射');
      return null;
    }

    final id = YamlValue.text(map['id']) ?? '';
    final name = YamlValue.text(map['name']) ?? '';
    final baseUrl = YamlValue.text(map['baseUrl']) ?? '';
    if (id.isEmpty) errors.add('$context 缺少 id');
    if (name.isEmpty) errors.add('$context 缺少 name');
    if (baseUrl.isEmpty) {
      errors.add('$context 缺少 baseUrl');
    } else if (!baseUrl.startsWith('https://') &&
        !baseUrl.startsWith('http://')) {
      errors.add('$context.baseUrl 必须是 http(s) 地址');
    }

    final artifacts = _parseArtifacts(
      map['artifacts'],
      errors,
      '$context.artifacts',
    );

    if (id.isEmpty || name.isEmpty || baseUrl.isEmpty) return null;
    return MirrorOption(
      id: id,
      name: name,
      baseUrl: baseUrl,
      note: YamlValue.text(map['note']),
      artifacts: artifacts,
    );
  }

  /// 列表写法 `[{id: ...}]` 或映射写法 `{id: {...}}` 均可。
  static List<Map<String, Object?>> _namedEntries(
    Object? raw,
    List<String> errors,
    String context,
  ) {
    if (raw == null) return const [];
    if (raw is Map) {
      final result = <Map<String, Object?>>[];
      for (final entry in raw.entries) {
        final map = YamlValue.asMap(entry.value);
        if (map == null) {
          errors.add('$context.${entry.key} 必须是键值映射');
          continue;
        }
        result.add({'id': '${entry.key}', ...map});
      }
      return result;
    }
    if (raw is List) {
      final result = <Map<String, Object?>>[];
      for (var index = 0; index < raw.length; index++) {
        final map = YamlValue.asMap(raw[index]);
        if (map == null) {
          errors.add('$context[$index] 必须是键值映射');
          continue;
        }
        result.add(map);
      }
      return result;
    }
    errors.add('$context 必须是列表或映射');
    return const [];
  }

  /// 包管理器软件源；未声明时兼容旧的单一 `mirrorEnv` 写法。
  static List<PackageSource> _parsePackageSources(
    Object? raw,
    Object? legacyEnv,
    List<String> errors,
  ) {
    final result = <PackageSource>[];
    for (final map in _namedEntries(raw, errors, 'packageSources')) {
      final id = YamlValue.text(map['id']) ?? '';
      if (id.isEmpty) {
        errors.add('packageSources 项缺少 id');
        continue;
      }
      final env = _parseStringMap(map['env'], errors, 'packageSources.$id.env');
      if (env.isEmpty) {
        errors.add('packageSources.$id 缺少 env');
        continue;
      }
      result.add(
        PackageSource(
          id: id,
          name: YamlValue.text(map['name']) ?? id,
          defaultEnabled: YamlValue.boolValue(map['default']) ?? false,
          env: env,
        ),
      );
    }
    if (result.isNotEmpty) return result;

    final env = _parseStringMap(legacyEnv, errors, 'mirrorEnv');
    if (env.isEmpty) return const [];
    return [
      PackageSource(
        id: 'mirrorEnv',
        name: '国内镜像',
        defaultEnabled: true,
        env: env,
      ),
    ];
  }

  static List<ToolExtension> _parseExtensions(
    Object? raw,
    List<String> errors,
  ) {
    final result = <ToolExtension>[];
    for (final map in _namedEntries(raw, errors, 'extensions')) {
      final id = YamlValue.text(map['id']) ?? '';
      if (id.isEmpty) {
        errors.add('extensions 项缺少 id');
        continue;
      }
      result.add(
        ToolExtension(
          id: id,
          name: YamlValue.text(map['name']) ?? id,
          defaultEnabled: YamlValue.boolValue(map['default']) ?? false,
          locale: YamlValue.text(map['locale']),
          languages: YamlValue.stringList(map['languages']),
        ),
      );
    }
    return result;
  }

  static List<ToolAddon> _parseAddons(Object? raw, List<String> errors) {
    final result = <ToolAddon>[];
    for (final map in _namedEntries(raw, errors, 'addons')) {
      final id = YamlValue.text(map['id']) ?? '';
      final url = YamlValue.text(map['url']);
      final target = YamlValue.text(map['target']);
      final script = YamlValue.text(map['script']);
      if (id.isEmpty) {
        errors.add('addons 项缺少 id');
        continue;
      }
      final hasScript = script != null && script.trim().isNotEmpty;
      if (!hasScript) {
        final missing = <String>[
          if (url == null || url.isEmpty) 'url',
          if (target == null || target.isEmpty) 'target',
        ];
        if (missing.isNotEmpty) {
          errors.add('addons.$id 缺少 ${missing.join('、')}');
          continue;
        }
      }
      result.add(
        ToolAddon(
          id: id,
          name: YamlValue.text(map['name']) ?? id,
          defaultEnabled: YamlValue.boolValue(map['default']) ?? false,
          url: url,
          fileName: YamlValue.text(map['fileName']),
          target: target,
          stripRoot: YamlValue.text(map['stripRoot']),
          script: hasScript ? script : null,
        ),
      );
    }
    return result;
  }

  static Map<String, String> _parseStringMap(
    Object? raw,
    List<String> errors,
    String context,
  ) {
    return YamlValue.stringMap(
      raw,
      onInvalid: (key) => errors.add('$context.$key 必须是字符串'),
    );
  }
}
