import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/platform_model.dart';

class _GpuKey {
  final int vendorId;
  final int deviceId;
  final int subsysId;
  final int instanceIndex;
  final String name;

  const _GpuKey({
    required this.vendorId,
    required this.deviceId,
    required this.subsysId,
    required this.instanceIndex,
    required this.name,
  });

  String get id =>
      '${vendorId.toRadixString(16).padLeft(4, '0')}:'
      '${deviceId.toRadixString(16).padLeft(4, '0')}:'
      '${subsysId.toRadixString(16).padLeft(8, '0')}:$instanceIndex';

  factory _GpuKey.fromJson(Map<String, dynamic> json) => _GpuKey(
        vendorId: (json['vendor_id'] as num?)?.toInt() ?? 0,
        deviceId: (json['device_id'] as num?)?.toInt() ?? 0,
        subsysId: (json['subsys_id'] as num?)?.toInt() ?? 0,
        instanceIndex: (json['instance_index'] as num?)?.toInt() ?? 0,
        name: (json['name'] as String?) ?? '',
      );

  Map<String, dynamic> toJson() => {
        'vendor_id': vendorId,
        'device_id': deviceId,
        'subsys_id': subsysId,
        'instance_index': instanceIndex,
        'name': name,
      };
}

class _DetectedGpu {
  final _GpuKey key;
  final int luid;
  final bool online;
  final bool activeDisplay;
  final List<String> backends;
  final List<String> codecsVram;
  final List<String> codecsHwram;
  final String source;

  const _DetectedGpu({
    required this.key,
    required this.luid,
    required this.online,
    required this.activeDisplay,
    required this.backends,
    required this.codecsVram,
    required this.codecsHwram,
    required this.source,
  });

  factory _DetectedGpu.fromJson(Map<String, dynamic> json) => _DetectedGpu(
        key: _GpuKey.fromJson(
            (json['key'] as Map?)?.cast<String, dynamic>() ?? const {}),
        luid: (json['luid'] as num?)?.toInt() ?? 0,
        online: json['online'] == true,
        activeDisplay: json['active_display'] == true,
        backends: ((json['backends'] as List?) ?? const [])
            .map((e) => e.toString())
            .toList(),
        codecsVram: ((json['codecs_vram'] as List?) ?? const [])
            .map((e) => e.toString())
            .toList(),
        codecsHwram: ((json['codecs_hwram'] as List?) ?? const [])
            .map((e) => e.toString())
            .toList(),
        source: (json['source'] as String?) ?? '',
      );
}

class _CodecOverride {
  final String codec;
  final String backend;
  final _GpuKey? gpu;
  final bool enabled;

  const _CodecOverride({
    required this.codec,
    required this.backend,
    required this.gpu,
    required this.enabled,
  });

  factory _CodecOverride.fromJson(Map<String, dynamic> json) => _CodecOverride(
        codec: (json['codec'] as String?) ?? 'h264',
        backend: (json['backend'] as String?) ?? 'auto',
        gpu: json['gpu'] is Map
            ? _GpuKey.fromJson((json['gpu'] as Map).cast<String, dynamic>())
            : null,
        enabled: json['enabled'] != false,
      );

  Map<String, dynamic> toJson() => {
        'codec': codec,
        'backend': backend,
        'gpu': gpu?.toJson(),
        'enabled': enabled,
      };
}

class _EncoderAffinityConfig {
  final String mode;
  final _GpuKey? preferredGpu;
  final List<String> hostCodecOrder;
  final List<_CodecOverride> overrides;
  final List<_GpuKey> knownGpus;

  const _EncoderAffinityConfig({
    required this.mode,
    required this.preferredGpu,
    required this.hostCodecOrder,
    required this.overrides,
    required this.knownGpus,
  });

  factory _EncoderAffinityConfig.fromJson(Map<String, dynamic> json) =>
      _EncoderAffinityConfig(
        mode: (json['mode'] as String?) ?? 'follow_active_display',
        preferredGpu: json['preferred_gpu'] is Map
            ? _GpuKey.fromJson(
                (json['preferred_gpu'] as Map).cast<String, dynamic>())
            : null,
        hostCodecOrder: ((json['host_codec_order'] as List?) ?? const [])
            .map((e) => e.toString())
            .toList(),
        overrides: ((json['overrides'] as List?) ?? const [])
            .whereType<Map>()
            .map((e) => _CodecOverride.fromJson(e.cast<String, dynamic>()))
            .toList(),
        knownGpus: ((json['known_gpus'] as List?) ?? const [])
            .whereType<Map>()
            .map((e) => _GpuKey.fromJson(e.cast<String, dynamic>()))
            .toList(),
      );

  Map<String, dynamic> toJson() => {
        'mode': mode,
        'preferred_gpu': preferredGpu?.toJson(),
        'host_codec_order': hostCodecOrder,
        'overrides': overrides.map((e) => e.toJson()).toList(),
        'known_gpus': knownGpus.map((e) => e.toJson()).toList(),
      };
}

class _AffinitySnapshot {
  final List<_DetectedGpu> gpus;
  final Map<String, List<String>> availableBackendsByCodec;
  final _EncoderAffinityConfig config;

  const _AffinitySnapshot({
    required this.gpus,
    required this.availableBackendsByCodec,
    required this.config,
  });

  factory _AffinitySnapshot.fromJson(Map<String, dynamic> json) {
    final backendsRaw =
        (json['available_backends_by_codec'] as Map?)?.cast<String, dynamic>() ??
            const {};
    final backends = <String, List<String>>{};
    backendsRaw.forEach((key, value) {
      if (value is List) {
        backends[key] = value.map((e) => e.toString()).toList();
      }
    });
    return _AffinitySnapshot(
      gpus: ((json['gpus'] as List?) ?? const [])
          .whereType<Map>()
          .map((e) => _DetectedGpu.fromJson(e.cast<String, dynamic>()))
          .toList(),
      availableBackendsByCodec: backends,
      config: _EncoderAffinityConfig.fromJson(
          (json['config'] as Map?)?.cast<String, dynamic>() ?? const {}),
    );
  }
}

const List<String> _kAllCodecs = ['h264', 'h265', 'av1', 'vp9', 'vp8'];

const List<MapEntry<String, String>> _kCodecOrderPresets = [
  MapEntry('', 'Follow controller (Default)'),
  MapEntry('h265,h264,av1,vp9', 'H265 > H264 > AV1 > VP9'),
  MapEntry('h264,h265,av1,vp9', 'H264 > H265 > AV1 > VP9'),
  MapEntry('av1,h265,h264,vp9', 'AV1 > H265 > H264 > VP9'),
  MapEntry('vp9,h265,h264', 'VP9 > H265 > H264'),
];

String _codecLabel(String codec) {
  switch (codec.toLowerCase()) {
    case 'h264':
      return 'H264';
    case 'h265':
      return 'H265';
    case 'av1':
      return 'AV1';
    case 'vp9':
      return 'VP9';
    case 'vp8':
      return 'VP8';
    default:
      return codec.toUpperCase();
  }
}

String _backendLabel(String codec, String backend) {
  switch (backend.toLowerCase()) {
    case 'nvenc':
      return 'NVIDIA NVENC';
    case 'qsv':
      return 'Intel QSV';
    case 'amf':
      return 'AMD AMF';
    case 'software':
      return codec.toLowerCase() == 'av1'
          ? translate('Software (AOM)')
          : translate('Software');
    case 'auto':
    default:
      return translate('Auto');
  }
}

String _gpuLabel(_DetectedGpu gpu) {
  final base = gpu.key.name.isNotEmpty ? gpu.key.name : gpu.key.id;
  final tags = <String>[];
  if (gpu.activeDisplay) {
    tags.add(translate('Active Display'));
  }
  if (!gpu.online) {
    tags.add(translate('Offline'));
  }
  if (gpu.backends.isNotEmpty) {
    tags.add(gpu.backends.map((b) => b.toUpperCase()).join('/'));
  }
  return tags.isEmpty ? base : '$base [${tags.join(' · ')}]';
}

Widget _buildGpuMenuItem(_DetectedGpu gpu, ThemeData theme) {
  final title = _gpuLabel(gpu);
  final src = gpu.source.trim();
  if (src.isEmpty) {
    return Text(title, overflow: TextOverflow.ellipsis);
  }
  return Padding(
    padding: const EdgeInsets.symmetric(vertical: 4),
    child: Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          title,
          overflow: TextOverflow.ellipsis,
          maxLines: 1,
          style: const TextStyle(fontSize: 13.5),
        ),
        const SizedBox(height: 2),
        Container(
          padding: const EdgeInsets.only(left: 6),
          decoration: BoxDecoration(
            border: Border(
              left: BorderSide(
                color: theme.dividerColor.withOpacity(0.85),
                width: 2,
              ),
            ),
          ),
          child: Text(
            '> $src',
            overflow: TextOverflow.ellipsis,
            maxLines: 1,
            style: theme.textTheme.bodySmall?.copyWith(
              fontSize: 11.5,
              color: theme.textTheme.bodySmall?.color?.withOpacity(0.65),
            ),
          ),
        ),
      ],
    ),
  );
}

class HwCodecAffinitySection extends StatefulWidget {
  final double horizontalMargin;

  const HwCodecAffinitySection({
    Key? key,
    this.horizontalMargin = 15,
  }) : super(key: key);

  @override
  State<HwCodecAffinitySection> createState() => _HwCodecAffinitySectionState();
}

class _HwCodecAffinitySectionState extends State<HwCodecAffinitySection> {
  _AffinitySnapshot? _snapshot;
  bool _loading = true;
  bool _refreshing = false;

  @override
  void initState() {
    super.initState();
    _loadSnapshot(recheck: false);
  }

  Future<void> _loadSnapshot({required bool recheck}) async {
    if (mounted) {
      setState(() {
        if (recheck) {
          _refreshing = true;
        } else {
          _loading = true;
        }
      });
    }
    try {
      final raw = await bind.mainGetCommon(
        key: recheck ? 'hwcodec-affinity-recheck' : 'hwcodec-affinity-info',
      );
      if (raw.isNotEmpty) {
        final decoded = jsonDecode(raw);
        if (decoded is Map<String, dynamic>) {
          final snap = _AffinitySnapshot.fromJson(decoded);
          if (mounted) {
            setState(() {
              _snapshot = snap;
            });
          }
        }
      }
      if (recheck) {
        // Re-read once shortly after async probe finishes in background.
        Future.delayed(const Duration(seconds: 2), () {
          if (mounted) {
            _loadSnapshot(recheck: false);
          }
        });
      }
    } catch (e) {
      debugPrint('Failed to load hwcodec-affinity-info: $e');
    } finally {
      if (mounted) {
        setState(() {
          _loading = false;
          _refreshing = false;
        });
      }
    }
  }

  Future<void> _saveConfig(_EncoderAffinityConfig next) async {
    final encoded = jsonEncode(next.toJson());
    await bind.mainSetOption(key: kOptionEncoderAffinity, value: encoded);
    await _loadSnapshot(recheck: false);
  }

  _DetectedGpu? _findGpuById(String? id) {
    final snap = _snapshot;
    if (snap == null || id == null || id.isEmpty) return null;
    for (final g in snap.gpus) {
      if (g.key.id == id) return g;
    }
    return null;
  }

  Future<void> _setGlobalGpuSelection(String selection) async {
    final snap = _snapshot;
    if (snap == null) return;
    final cfg = snap.config;
    if (selection == 'follow_active_display') {
      await _saveConfig(_EncoderAffinityConfig(
        mode: 'follow_active_display',
        preferredGpu: null,
        hostCodecOrder: cfg.hostCodecOrder,
        overrides: cfg.overrides,
        knownGpus: cfg.knownGpus,
      ));
      return;
    }
    final picked = _findGpuById(selection);
    if (picked == null) return;
    await _saveConfig(_EncoderAffinityConfig(
      mode: 'prefer_gpu',
      preferredGpu: picked.key,
      hostCodecOrder: cfg.hostCodecOrder,
      overrides: cfg.overrides,
      knownGpus: cfg.knownGpus,
    ));
  }

  Future<void> _setCodecOrderPreset(String preset) async {
    final snap = _snapshot;
    if (snap == null) return;
    final cfg = snap.config;
    final order = preset.trim().isEmpty
        ? <String>[]
        : preset.split(',').map((e) => e.trim()).where((e) => e.isNotEmpty).toList();
    await _saveConfig(_EncoderAffinityConfig(
      mode: cfg.mode,
      preferredGpu: cfg.preferredGpu,
      hostCodecOrder: order,
      overrides: cfg.overrides,
      knownGpus: cfg.knownGpus,
    ));
  }

  Future<void> _removeOfflineGpu(_GpuKey gpu) async {
    final snap = _snapshot;
    if (snap == null) return;
    final cfg = snap.config;
    final samePreferred = cfg.preferredGpu?.id == gpu.id;
    final nextKnown =
        cfg.knownGpus.where((k) => k.id != gpu.id).toList();
    final nextOverrides = cfg.overrides
        .map((ov) => ov.gpu?.id == gpu.id
            ? _CodecOverride(
                codec: ov.codec,
                backend: ov.backend,
                gpu: null,
                enabled: ov.enabled,
              )
            : ov)
        .toList();
    await _saveConfig(_EncoderAffinityConfig(
      mode: samePreferred ? 'follow_active_display' : cfg.mode,
      preferredGpu: samePreferred ? null : cfg.preferredGpu,
      hostCodecOrder: cfg.hostCodecOrder,
      overrides: nextOverrides,
      knownGpus: nextKnown,
    ));
  }

  Future<void> _toggleOverride(int index, bool enabled) async {
    final snap = _snapshot;
    if (snap == null) return;
    final cfg = snap.config;
    final next = List<_CodecOverride>.from(cfg.overrides);
    final cur = next[index];
    next[index] = _CodecOverride(
      codec: cur.codec,
      backend: cur.backend,
      gpu: cur.gpu,
      enabled: enabled,
    );
    await _saveConfig(_EncoderAffinityConfig(
      mode: cfg.mode,
      preferredGpu: cfg.preferredGpu,
      hostCodecOrder: cfg.hostCodecOrder,
      overrides: next,
      knownGpus: cfg.knownGpus,
    ));
  }

  Future<void> _deleteOverride(int index) async {
    final snap = _snapshot;
    if (snap == null) return;
    final cfg = snap.config;
    final next = List<_CodecOverride>.from(cfg.overrides)..removeAt(index);
    await _saveConfig(_EncoderAffinityConfig(
      mode: cfg.mode,
      preferredGpu: cfg.preferredGpu,
      hostCodecOrder: cfg.hostCodecOrder,
      overrides: next,
      knownGpus: cfg.knownGpus,
    ));
  }

  Future<void> _showOverrideDialog({_CodecOverride? initial, int? editIndex}) async {
    final snap = _snapshot;
    if (snap == null) return;
    final existingCodecs = snap.config.overrides.map((e) => e.codec).toSet();
    String codec = initial?.codec ??
        _kAllCodecs.firstWhere(
          (c) => !existingCodecs.contains(c),
          orElse: () => 'h264',
        );
    String backend = initial?.backend ?? 'auto';
    String gpuId = initial?.gpu?.id ?? '';

    List<String> backendsForCodec(String c) {
      final list = List<String>.from(
        snap.availableBackendsByCodec[c] ??
            (c == 'h264' || c == 'h265' ? ['auto'] : ['auto', 'software']),
      );
      if (!list.contains(backend) && initial != null && c == initial.codec) {
        list.add(backend);
      }
      return list;
    }

    List<_DetectedGpu> gpusForBackend(String b) {
      if (b == 'software') return const [];
      if (b == 'auto') return snap.gpus;
      return snap.gpus
          .where((g) => g.backends.contains(b) || g.key.id == gpuId)
          .toList();
    }

    final saved = await showDialog<_CodecOverride>(
      context: context,
      builder: (dialogContext) => StatefulBuilder(
        builder: (ctx, setDialogState) {
          final backendOptions = backendsForCodec(codec);
          if (!backendOptions.contains(backend)) {
            backend = backendOptions.first;
          }
          final gpuOptions = gpusForBackend(backend);
          if (gpuId.isNotEmpty &&
              !gpuOptions.any((g) => g.key.id == gpuId)) {
            gpuId = '';
          }

          return AlertDialog(
            title: Text(translate(
              editIndex == null ? 'Add Codec Exception' : 'Edit Codec Exception',
            )),
            content: SizedBox(
              width: 420,
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(translate('Codec'),
                      style: const TextStyle(fontWeight: FontWeight.w500)),
                  const SizedBox(height: 6),
                  DropdownButtonFormField<String>(
                    value: codec,
                    isExpanded: true,
                    items: _kAllCodecs
                        .map((c) => DropdownMenuItem(
                              value: c,
                              child: Text(_codecLabel(c)),
                            ))
                        .toList(),
                    onChanged: editIndex != null
                        ? null
                        : (v) {
                            if (v == null) return;
                            setDialogState(() {
                              codec = v;
                              backend = 'auto';
                              gpuId = '';
                            });
                          },
                  ),
                  const SizedBox(height: 14),
                  Text(translate('Encoder Backend'),
                      style: const TextStyle(fontWeight: FontWeight.w500)),
                  const SizedBox(height: 6),
                  DropdownButtonFormField<String>(
                    value: backend,
                    isExpanded: true,
                    items: backendOptions
                        .map((b) => DropdownMenuItem(
                              value: b,
                              child: Text(_backendLabel(codec, b)),
                            ))
                        .toList(),
                    onChanged: (v) {
                      if (v == null) return;
                      setDialogState(() {
                        backend = v;
                        if (backend == 'software') {
                          gpuId = '';
                        }
                      });
                    },
                  ),
                  if (backend != 'software') ...[
                    const SizedBox(height: 14),
                    Text(translate('Preferred GPU'),
                        style: const TextStyle(fontWeight: FontWeight.w500)),
                    const SizedBox(height: 6),
                    DropdownButtonFormField<String>(
                      value: gpuId,
                      isExpanded: true,
                      itemHeight: null,
                      selectedItemBuilder: (ctx) => [
                        Align(
                          alignment: Alignment.centerLeft,
                          child: Text(
                            translate('Follow active display / Any compatible GPU'),
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
                        ...gpuOptions.map((g) => Align(
                              alignment: Alignment.centerLeft,
                              child: Text(
                                _gpuLabel(g),
                                overflow: TextOverflow.ellipsis,
                              ),
                            )),
                      ],
                      items: [
                        DropdownMenuItem(
                          value: '',
                          child: Text(
                            translate('Follow active display / Any compatible GPU'),
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
                        ...gpuOptions.map((g) => DropdownMenuItem(
                              value: g.key.id,
                              child: _buildGpuMenuItem(g, Theme.of(ctx)),
                            )),
                      ],
                      onChanged: (v) {
                        setDialogState(() {
                          gpuId = v ?? '';
                        });
                      },
                    ),
                  ],
                ],
              ),
            ),
            actions: [
              TextButton(
                onPressed: () => Navigator.of(dialogContext).pop(),
                child: Text(translate('Cancel')),
              ),
              ElevatedButton(
                onPressed: () {
                  final pickedGpu =
                      backend == 'software' ? null : _findGpuById(gpuId)?.key;
                  Navigator.of(dialogContext).pop(_CodecOverride(
                    codec: codec,
                    backend: backend,
                    gpu: pickedGpu,
                    enabled: initial?.enabled ?? true,
                  ));
                },
                child: Text(translate('OK')),
              ),
            ],
          );
        },
      ),
    );

    if (saved == null) return;
    final cfg = snap.config;
    final next = List<_CodecOverride>.from(cfg.overrides);
    if (editIndex != null) {
      next[editIndex] = saved;
    } else {
      final existingIdx = next.indexWhere((e) => e.codec == saved.codec);
      if (existingIdx >= 0) {
        next[existingIdx] = saved;
      } else {
        next.add(saved);
      }
    }
    await _saveConfig(_EncoderAffinityConfig(
      mode: cfg.mode,
      preferredGpu: cfg.preferredGpu,
      hostCodecOrder: cfg.hostCodecOrder,
      overrides: next,
      knownGpus: cfg.knownGpus,
    ));
  }

  @override
  Widget build(BuildContext context) {
    if (_loading && _snapshot == null) {
      return Padding(
        padding: EdgeInsets.symmetric(
            horizontal: widget.horizontalMargin, vertical: 8),
        child: const SizedBox(
          height: 20,
          width: 20,
          child: CircularProgressIndicator(strokeWidth: 2),
        ),
      );
    }
    final snap = _snapshot;
    if (snap == null) {
      return const SizedBox.shrink();
    }

    final cfg = snap.config;
    final theme = Theme.of(context);
    final mutedStyle = theme.textTheme.bodySmall?.copyWith(
      color: theme.textTheme.bodySmall?.color?.withOpacity(0.7),
    );

    String currentGpuValue = 'follow_active_display';
    if (cfg.mode == 'prefer_gpu' && cfg.preferredGpu != null) {
      final id = cfg.preferredGpu!.id;
      if (snap.gpus.any((g) => g.key.id == id)) {
        currentGpuValue = id;
      }
    }

    final currentOrderKey = cfg.hostCodecOrder.join(',');
    final orderPresets = List<MapEntry<String, String>>.from(_kCodecOrderPresets);
    if (currentOrderKey.isNotEmpty &&
        !orderPresets.any((e) => e.key == currentOrderKey)) {
      orderPresets.add(MapEntry(
        currentOrderKey,
        cfg.hostCodecOrder.map(_codecLabel).join(' > '),
      ));
    }

    final offlineGpus = snap.gpus.where((g) => !g.online).toList();

    return Padding(
      padding: EdgeInsets.fromLTRB(
        widget.horizontalMargin,
        4,
        widget.horizontalMargin,
        12,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          const Divider(height: 16),
          Row(
            children: [
              Expanded(
                child: Text(
                  translate('GPU Affinity (Controlled Host)'),
                  style: const TextStyle(
                      fontSize: 14, fontWeight: FontWeight.w500),
                ),
              ),
              TextButton.icon(
                onPressed:
                    _refreshing ? null : () => _loadSnapshot(recheck: true),
                icon: _refreshing
                    ? const SizedBox(
                        width: 14,
                        height: 14,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.refresh, size: 16),
                label: Text(translate('Refresh GPUs')),
                style: TextButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                ),
              ),
            ],
          ),
          const SizedBox(height: 4),
          DropdownButtonFormField<String>(
            value: currentGpuValue,
            isExpanded: true,
            itemHeight: null,
            decoration: const InputDecoration(
              isDense: true,
              contentPadding:
                  EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              border: OutlineInputBorder(),
            ),
            selectedItemBuilder: (ctx) => [
              Align(
                alignment: Alignment.centerLeft,
                child: Text(
                  translate('Follow active display GPU (Default)'),
                  overflow: TextOverflow.ellipsis,
                ),
              ),
              ...snap.gpus.map((g) => Align(
                    alignment: Alignment.centerLeft,
                    child: Text(
                      _gpuLabel(g),
                      overflow: TextOverflow.ellipsis,
                    ),
                  )),
            ],
            items: [
              DropdownMenuItem(
                value: 'follow_active_display',
                child: Text(
                  translate('Follow active display GPU (Default)'),
                  overflow: TextOverflow.ellipsis,
                ),
              ),
              ...snap.gpus.map((g) => DropdownMenuItem(
                    value: g.key.id,
                    child: _buildGpuMenuItem(g, theme),
                  )),
            ],
            onChanged: (v) {
              if (v != null) _setGlobalGpuSelection(v);
            },
          ),
          const SizedBox(height: 6),
          Text(
            translate('encoder-affinity-fallback-tip'),
            style: mutedStyle,
          ),
          if (offlineGpus.isNotEmpty) ...[
            const SizedBox(height: 8),
            Wrap(
              spacing: 6,
              runSpacing: 6,
              children: offlineGpus
                  .map((g) => InputChip(
                        label: Text(
                          '${g.key.name.isNotEmpty ? g.key.name : g.key.id} (${translate('Offline')})',
                          style: const TextStyle(fontSize: 12),
                        ),
                        onDeleted: () => _removeOfflineGpu(g.key),
                        deleteButtonTooltipMessage:
                            translate('Remove offline GPU'),
                        visualDensity: VisualDensity.compact,
                      ))
                  .toList(),
            ),
          ],
          const SizedBox(height: 12),
          Text(
            translate('Auto Codec Preference (Host)'),
            style: const TextStyle(fontSize: 14, fontWeight: FontWeight.w500),
          ),
          const SizedBox(height: 6),
          DropdownButtonFormField<String>(
            value: currentOrderKey,
            isExpanded: true,
            decoration: const InputDecoration(
              isDense: true,
              contentPadding:
                  EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              border: OutlineInputBorder(),
            ),
            items: orderPresets
                .map((e) => DropdownMenuItem(
                      value: e.key,
                      child: Text(
                        e.key.isEmpty ? translate(e.value) : e.value,
                        overflow: TextOverflow.ellipsis,
                      ),
                    ))
                .toList(),
            onChanged: (v) {
              if (v != null) _setCodecOrderPreset(v);
            },
          ),
          const SizedBox(height: 12),
          Row(
            children: [
              Expanded(
                child: Text(
                  translate('Codec Exceptions'),
                  style: const TextStyle(
                      fontSize: 14, fontWeight: FontWeight.w500),
                ),
              ),
              TextButton.icon(
                onPressed: () => _showOverrideDialog(),
                icon: const Icon(Icons.add, size: 16),
                label: Text(translate('Add Exception')),
                style: TextButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                ),
              ),
            ],
          ),
          if (cfg.overrides.isEmpty)
            Padding(
              padding: const EdgeInsets.only(top: 2),
              child: Text(
                translate('encoder-affinity-override-empty-tip'),
                style: mutedStyle,
              ),
            )
          else
            Column(
              children: List.generate(cfg.overrides.length, (i) {
                final ov = cfg.overrides[i];
                final matchedGpu =
                    ov.gpu != null ? _findGpuById(ov.gpu!.id) : null;
                final gpuText = ov.backend == 'software'
                    ? ''
                    : ov.gpu == null
                        ? translate('Auto GPU')
                        : (matchedGpu != null
                            ? (matchedGpu.online
                                ? matchedGpu.key.name
                                : '${matchedGpu.key.name} (${translate('Offline')})')
                            : '${ov.gpu!.name} (${translate('Offline')})');
                final subtitle = gpuText.isEmpty
                    ? _backendLabel(ov.codec, ov.backend)
                    : '${_backendLabel(ov.codec, ov.backend)} · $gpuText';

                return Padding(
                  padding: const EdgeInsets.only(top: 4),
                  child: Row(
                    children: [
                      SizedBox(
                        width: 28,
                        height: 28,
                        child: Checkbox(
                          value: ov.enabled,
                          onChanged: (v) {
                            if (v != null) _toggleOverride(i, v);
                          },
                          visualDensity: VisualDensity.compact,
                        ),
                      ),
                      const SizedBox(width: 6),
                      Container(
                        padding: const EdgeInsets.symmetric(
                            horizontal: 6, vertical: 2),
                        decoration: BoxDecoration(
                          color: theme.colorScheme.primary.withOpacity(0.12),
                          borderRadius: BorderRadius.circular(4),
                        ),
                        child: Text(
                          _codecLabel(ov.codec),
                          style: TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                            color: theme.colorScheme.primary,
                          ),
                        ),
                      ),
                      const SizedBox(width: 8),
                      Expanded(
                        child: Text(
                          subtitle,
                          overflow: TextOverflow.ellipsis,
                          style: ov.enabled
                              ? const TextStyle(fontSize: 13)
                              : mutedStyle,
                        ),
                      ),
                      IconButton(
                        icon: const Icon(Icons.edit_outlined, size: 16),
                        tooltip: translate('Edit'),
                        visualDensity: VisualDensity.compact,
                        onPressed: () =>
                            _showOverrideDialog(initial: ov, editIndex: i),
                      ),
                      IconButton(
                        icon: const Icon(Icons.delete_outline, size: 16),
                        tooltip: translate('Delete'),
                        visualDensity: VisualDensity.compact,
                        onPressed: () => _deleteOverride(i),
                      ),
                    ],
                  ),
                );
              }),
            ),
        ],
      ),
    );
  }
}
