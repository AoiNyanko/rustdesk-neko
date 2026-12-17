import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';

const String kOptionAudioQuality = 'audio-quality';
const String kOptionAudioQualityStatus = 'audio-quality-status';

class AudioQualityTierSpec {
  final String key;
  final String labelKey;
  final String detailKey;
  final int rank;

  const AudioQualityTierSpec({
    required this.key,
    required this.labelKey,
    required this.detailKey,
    required this.rank,
  });

  String get label => translate(labelKey);
  String get detail => translate(detailKey);
}

const List<AudioQualityTierSpec> kAudioQualityTiers = [
  AudioQualityTierSpec(
    key: 'legacy',
    labelKey: 'RustDesk Legacy',
    detailKey: 'audio-tier-legacy-detail',
    rank: 0,
  ),
  AudioQualityTierSpec(
    key: 'opus-low',
    labelKey: 'Opus Low',
    detailKey: 'audio-tier-low-detail',
    rank: 1,
  ),
  AudioQualityTierSpec(
    key: 'opus-medium',
    labelKey: 'Opus Medium',
    detailKey: 'audio-tier-medium-detail',
    rank: 2,
  ),
  AudioQualityTierSpec(
    key: 'opus-high',
    labelKey: 'Opus High',
    detailKey: 'audio-tier-high-detail',
    rank: 3,
  ),
  AudioQualityTierSpec(
    key: 'opus-max',
    labelKey: 'Opus Max',
    detailKey: 'audio-tier-max-detail',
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
      ratePart =
          '${_formatSampleRateKhz(outRate)} ${translate('Direct')}';
    } else {
      final algo = resampler == 'linear' ? translate('Linear') : 'Sinc';
      ratePart =
          '${_formatSampleRateKhz(inRate)}→${_formatSampleRateKhz(outRate)} $algo';
    }
  } else {
    final algo = resampler == 'linear' ? translate('Linear') : 'Sinc';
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
              Text(
                translate('Audio quality'),
                style: const TextStyle(fontSize: 14, fontWeight: FontWeight.w500),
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
                  ? '${translate('Active')}: $effectiveSummary (${translate('Upgraded by active controller')})'
                  : '${translate('Active')}: $effectiveSummary',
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
        negotiationBanner = translate('audio-negotiation-legacy-host');
      } else if (upgradedByHost && hostTier != null) {
        negotiationBanner =
            '${translate('Host baseline is higher')} (${hostTier.label}) · ${translate('Active')}: $summary';
      } else if (upgradedByController && effTier != null) {
        negotiationBanner =
            '${translate('Upgraded by this controller')} (${effTier.label}) · ${translate('Active')}: $summary';
      } else if (upgradedByOther && effTier != null) {
        negotiationBanner =
            '${translate('Upgraded by another controller')} · ${translate('Active')}: $summary';
      } else if (summary.isNotEmpty) {
        negotiationBanner = '${translate('Active')}: $summary';
      } else {
        negotiationBanner = translate('audio-negotiation-follow-hint');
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
                hostTier != null
                    ? '${translate('Follow host')} (${hostTier.label})'
                    : translate('Follow host'),
                style: const TextStyle(fontSize: 13.5),
              ),
              subtitle: Text(
                translate('Use host default audio quality'),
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

  msgBoxCommon(ffi.dialogManager, translate('Audio quality'), content, [closeBtn]);
}
