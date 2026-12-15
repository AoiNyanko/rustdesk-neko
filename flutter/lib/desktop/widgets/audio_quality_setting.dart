import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';

const String kOptionAudioQuality = 'audio-quality';
const String kOptionAudioQualityStatus = 'audio-quality-status';

class AudioQualityTierSpec {
  final String key;
  final String label;
  final String detail;
  final int rank;

  const AudioQualityTierSpec({
    required this.key,
    required this.label,
    required this.detail,
    required this.rank,
  });
}

const List<AudioQualityTierSpec> kAudioQualityTiers = [
  AudioQualityTierSpec(
    key: 'legacy',
    label: 'RustDesk 传统',
    detail: '24/48 kHz · 线性插值 · Opus LowDelay · ~64 kbps · 10 ms',
    rank: 0,
  ),
  AudioQualityTierSpec(
    key: 'opus-low',
    label: 'Opus 低',
    detail: '48 kHz · Sinc · Opus LowDelay · 96 kbps · 20 ms',
    rank: 1,
  ),
  AudioQualityTierSpec(
    key: 'opus-medium',
    label: 'Opus 中',
    detail: '48 kHz · Sinc · Opus Audio · 192 kbps · 20 ms',
    rank: 2,
  ),
  AudioQualityTierSpec(
    key: 'opus-high',
    label: 'Opus 高',
    detail: '48 kHz · Sinc · Opus Audio (High) · 384 kbps · 20 ms',
    rank: 3,
  ),
  AudioQualityTierSpec(
    key: 'opus-max',
    label: 'Opus 极高',
    detail: '48 kHz · Sinc · Opus Audio (High) · 510 kbps · 20 ms',
    rank: 4,
  ),
];

AudioQualityTierSpec audioQualityTierByKey(String? key) {
  final norm = (key ?? '').trim().toLowerCase();
  for (final tier in kAudioQualityTiers) {
    if (tier.key == norm) return tier;
  }
  return kAudioQualityTiers[2]; // default: opus-medium
}

String _formatSampleRateKhz(int hz) {
  if (hz <= 0) return '-';
  if (hz % 1000 == 0) return '${hz ~/ 1000} kHz';
  return '${(hz / 1000.0).toStringAsFixed(1)} kHz';
}

String formatAudioEffectiveSummary(Map<String, dynamic>? status) {
  if (status == null || status.isEmpty) return '';
  final effKey = status['effective_tier']?.toString() ?? 'opus-medium';
  final eff = audioQualityTierByKey(effKey);
  final inRate = (status['input_sample_rate'] as num?)?.toInt() ?? 0;
  final outRate = (status['encode_sample_rate'] as num?)?.toInt() ?? 48000;
  final bitrate = (status['bitrate_kbps'] as num?)?.toInt() ?? 192;
  final resampler = status['resampler']?.toString() ?? '';
  final running = status['running'] == true;

  String ratePart;
  if (running && inRate > 0) {
    if (inRate == outRate) {
      ratePart = '${_formatSampleRateKhz(outRate)} 直通';
    } else {
      final algo = resampler == 'linear' ? '线性' : 'Sinc';
      ratePart =
          '${_formatSampleRateKhz(inRate)}→${_formatSampleRateKhz(outRate)} $algo';
    }
  } else {
    final algo = resampler == 'linear' ? '线性' : 'Sinc';
    ratePart = '${_formatSampleRateKhz(outRate)} · $algo';
  }
  return '${eff.label} · $ratePart · $bitrate kbps';
}

/// Host-side Audio Quality selector placed under Settings -> Audio.
/// Dropdown options display grey technical details; the main row displays only
/// the chosen tier name and actual active runtime state.
class HostAudioQualitySection extends StatefulWidget {
  final double horizontalMargin;

  const HostAudioQualitySection({
    Key? key,
    this.horizontalMargin = 15,
  }) : super(key: key);

  @override
  State<HostAudioQualitySection> createState() =>
      _HostAudioQualitySectionState();
}

class _HostAudioQualitySectionState extends State<HostAudioQualitySection> {
  String _selectedKey = 'opus-medium';
  Map<String, dynamic>? _status;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    try {
      final saved = await bind.mainGetOption(key: kOptionAudioQuality);
      final rawStatus = await bind.mainGetCommon(key: kOptionAudioQualityStatus);
      Map<String, dynamic>? parsed;
      if (rawStatus.isNotEmpty) {
        final decoded = jsonDecode(rawStatus);
        if (decoded is Map<String, dynamic>) parsed = decoded;
      }
      if (mounted) {
        setState(() {
          _selectedKey = audioQualityTierByKey(saved).key;
          _status = parsed;
        });
      }
    } catch (e) {
      debugPrint('Failed to load host audio quality: $e');
    }
  }

  Future<void> _select(String nextKey) async {
    setState(() {
      _selectedKey = nextKey;
    });
    await bind.mainSetOption(key: kOptionAudioQuality, value: nextKey);
    await Future.delayed(const Duration(milliseconds: 120));
    await _load();
  }

  @override
  Widget build(BuildContext context) {
    final hintColor = Theme.of(context).hintColor;
    final effectiveSummary = formatAudioEffectiveSummary(_status);
    final effKey = _status?['effective_tier']?.toString();
    final upgradedByPeer = effKey != null && effKey != _selectedKey;

    return Padding(
      padding: EdgeInsets.fromLTRB(
        widget.horizontalMargin,
        12,
        widget.horizontalMargin,
        4,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              const Text(
                '音频质量',
                style: TextStyle(fontSize: 14, fontWeight: FontWeight.w500),
              ),
              const SizedBox(width: 14),
              DropdownButton<String>(
                value: _selectedKey,
                isDense: true,
                itemHeight: null,
                menuMaxHeight: 420,
                underline: Container(
                  height: 1,
                  color: Theme.of(context).dividerColor,
                ),
                // Main view shows ONLY the selected tier label (no noisy detail text).
                selectedItemBuilder: (context) => kAudioQualityTiers
                    .map(
                      (tier) => Align(
                        alignment: Alignment.centerLeft,
                        child: Text(
                          tier.label,
                          style: const TextStyle(fontSize: 13.5),
                        ),
                      ),
                    )
                    .toList(),
                // Dropdown list shows tier name + grey technical parameters without vertical overflow.
                items: kAudioQualityTiers
                    .map(
                      (tier) => DropdownMenuItem<String>(
                        value: tier.key,
                        child: ConstrainedBox(
                          constraints: const BoxConstraints(minWidth: 320),
                          child: Padding(
                            padding: const EdgeInsets.symmetric(vertical: 6),
                            child: Column(
                              mainAxisSize: MainAxisSize.min,
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                                Text(
                                  tier.label,
                                  style: const TextStyle(
                                    fontSize: 13.5,
                                    fontWeight: FontWeight.w500,
                                  ),
                                ),
                                const SizedBox(height: 2),
                                Text(
                                  tier.detail,
                                  style: TextStyle(
                                    fontSize: 11,
                                    color: hintColor,
                                    height: 1.25,
                                  ),
                                ),
                              ],
                            ),
                          ),
                        ),
                      ),
                    )
                    .toList(),
                onChanged: (v) {
                  if (v != null) _select(v);
                },
              ),
            ],
          ),
          if (effectiveSummary.isNotEmpty) ...[
            const SizedBox(height: 4),
            Text(
              upgradedByPeer
                  ? '当前生效：$effectiveSummary（已由在线主控提升）'
                  : '当前生效：$effectiveSummary',
              style: TextStyle(fontSize: 12, color: hintColor),
            ),
          ],
        ],
      ),
    );
  }
}

class SessionAudioQualityState {
  final String selected;
  final Map<String, dynamic>? status;
  final bool supportsNegotiation;

  const SessionAudioQualityState({
    required this.selected,
    required this.status,
    required this.supportsNegotiation,
  });
}

Future<SessionAudioQualityState> loadSessionAudioQualityState(
  SessionID sessionId,
  FFI ffi,
) async {
  final savedRaw = (await bind.sessionGetOption(
        sessionId: sessionId,
        arg: kOptionAudioQuality,
      )) ??
      '';
  final selected = savedRaw.trim().isEmpty ? 'follow' : savedRaw.trim();
  Map<String, dynamic>? status;
  try {
    final raw = (await bind.sessionGetOption(
          sessionId: sessionId,
          arg: kOptionAudioQualityStatus,
        )) ??
        '';
    if (raw.isNotEmpty) {
      final decoded = jsonDecode(raw);
      if (decoded is Map<String, dynamic>) {
        status = decoded;
      }
    }
  } catch (_) {}
  final supportsNegotiation =
      ffi.ffiModel.pi.features.audioQuality || status != null;
  return SessionAudioQualityState(
    selected: selected,
    status: status,
    supportsNegotiation: supportsNegotiation,
  );
}

/// Controller-side per-peer Audio Quality dialog with upgrade-only negotiation transparency.
Future<void> showSessionAudioQualityDialog(
  SessionID sessionId,
  FFI ffi,
) async {
  final savedRaw = (await bind.sessionGetOption(
        sessionId: sessionId,
        arg: kOptionAudioQuality,
      )) ??
      '';
  var selected = savedRaw.trim().isEmpty ? 'follow' : savedRaw.trim();
  Map<String, dynamic>? status;
  Future<void> refreshStatus() async {
    try {
      final raw = (await bind.sessionGetOption(
            sessionId: sessionId,
            arg: kOptionAudioQualityStatus,
          )) ??
          '';
      if (raw.isNotEmpty) {
        final decoded = jsonDecode(raw);
        if (decoded is Map<String, dynamic>) {
          status = decoded;
        }
      }
    } catch (_) {}
  }

  await refreshStatus();
  final supportsNegotiation =
      ffi.ffiModel.pi.features.audioQuality || status != null;

  final closeBtn = dialogButton('Close', onPressed: () {
    ffi.dialogManager.dismissAll();
  });

  final content = StatefulBuilder(
    builder: (context, setState) {
      final hintColor = Theme.of(context).hintColor;
      final summary = formatAudioEffectiveSummary(status);
      final hostTier = status != null
          ? audioQualityTierByKey(status!['host_tier']?.toString())
          : null;
      final effTier = status != null
          ? audioQualityTierByKey(status!['effective_tier']?.toString())
          : null;
      final upgradedByHost = status?['upgraded_by_host'] == true;
      final upgradedByController = status?['upgraded_by_controller'] == true;
      final upgradedByOther = status?['upgraded_by_other_peer'] == true;

      String negotiationBanner;
      if (!supportsNegotiation) {
        negotiationBanner = '传统被控端：不支持音质档位协商，沿用被控端默认输出';
      } else if (upgradedByHost && hostTier != null) {
        negotiationBanner =
            '被控端已设置更高档位（${hostTier.label}），音质只升不降 · 实际生效：$summary';
      } else if (upgradedByController && effTier != null) {
        negotiationBanner = '已由本端提升至 ${effTier.label} · 实际生效：$summary';
      } else if (upgradedByOther && effTier != null) {
        negotiationBanner = '其他在线主控请求了更高档位 · 实际生效：$summary';
      } else if (summary.isNotEmpty) {
        negotiationBanner = '当前实际生效：$summary';
      } else {
        negotiationBanner = '默认跟随被控端设定，可向上提升音质（不会降低被控端基线）';
      }

      Future<void> choose(String next) async {
        setState(() {
          selected = next;
        });
        await bind.sessionPeerOption(
          sessionId: sessionId,
          name: kOptionAudioQuality,
          value: next,
        );
        await Future.delayed(const Duration(milliseconds: 220));
        await refreshStatus();
        if (context.mounted) {
          setState(() {});
        }
      }

      return SizedBox(
        width: 440,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Container(
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              decoration: BoxDecoration(
                color: Theme.of(context)
                    .colorScheme
                    .surfaceVariant
                    .withOpacity(0.55),
                borderRadius: BorderRadius.circular(6),
              ),
              child: Text(
                negotiationBanner,
                style: TextStyle(fontSize: 12, color: hintColor),
              ),
            ),
            const SizedBox(height: 8),
            RadioListTile<String>(
              dense: true,
              contentPadding: EdgeInsets.zero,
              value: 'follow',
              groupValue: selected,
              title: Text(
                hostTier != null ? '跟随被控端（${hostTier.label}）' : '跟随被控端',
                style: const TextStyle(fontSize: 13.5),
              ),
              subtitle: Text(
                '不额外请求提升，按被控端基线档位运行',
                style: TextStyle(fontSize: 11, color: hintColor),
              ),
              onChanged: supportsNegotiation
                  ? (v) {
                      if (v != null) choose(v);
                    }
                  : null,
            ),
            ...kAudioQualityTiers.map(
              (tier) => RadioListTile<String>(
                dense: true,
                contentPadding: EdgeInsets.zero,
                value: tier.key,
                groupValue: selected,
                title: Text(
                  tier.label,
                  style: const TextStyle(fontSize: 13.5),
                ),
                subtitle: Text(
                  tier.detail,
                  style: TextStyle(fontSize: 11, color: hintColor),
                ),
                onChanged: supportsNegotiation
                    ? (v) {
                        if (v != null) choose(v);
                      }
                    : null,
              ),
            ),
          ],
        ),
      );
    },
  );

  msgBoxCommon(ffi.dialogManager, '音频质量', content, [closeBtn]);
}
