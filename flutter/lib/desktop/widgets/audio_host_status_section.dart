import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/models/platform_model.dart';

class _AudioHostDiagnostics {
  final String state;
  final bool audioServiceRunning;
  final String? defaultRenderName;
  final bool defaultRenderIsVirtual;
  final int activePlaybackCount;
  final int disabledPlaybackCount;
  final int unpluggedPlaybackCount;
  final bool steamDriverInstalled;
  final String? steamDriverVersion;
  final bool steamDevicePresent;
  final bool steamDeviceEnabled;
  final bool steamBundledAvailable;
  final String? steamBundledVersion;
  final bool steamCanInstallOrEnable;
  final String message;

  const _AudioHostDiagnostics({
    required this.state,
    required this.audioServiceRunning,
    required this.defaultRenderName,
    required this.defaultRenderIsVirtual,
    required this.activePlaybackCount,
    required this.disabledPlaybackCount,
    required this.unpluggedPlaybackCount,
    required this.steamDriverInstalled,
    required this.steamDriverVersion,
    required this.steamDevicePresent,
    required this.steamDeviceEnabled,
    required this.steamBundledAvailable,
    required this.steamBundledVersion,
    required this.steamCanInstallOrEnable,
    required this.message,
  });

  factory _AudioHostDiagnostics.fromJson(Map<String, dynamic> json) {
    return _AudioHostDiagnostics(
      state: json['state']?.toString() ?? 'no_audio_service',
      audioServiceRunning: json['audio_service_running'] == true,
      defaultRenderName: json['default_render_name']?.toString(),
      defaultRenderIsVirtual: json['default_render_is_virtual'] == true,
      activePlaybackCount:
          (json['active_playback_count'] as num?)?.toInt() ?? 0,
      disabledPlaybackCount:
          (json['disabled_playback_count'] as num?)?.toInt() ?? 0,
      unpluggedPlaybackCount:
          (json['unplugged_playback_count'] as num?)?.toInt() ?? 0,
      steamDriverInstalled: json['steam_driver_installed'] == true,
      steamDriverVersion: json['steam_driver_version']?.toString(),
      steamDevicePresent: json['steam_device_present'] == true,
      steamDeviceEnabled: json['steam_device_enabled'] == true,
      steamBundledAvailable: json['steam_bundled_available'] == true,
      steamBundledVersion: json['steam_bundled_version']?.toString(),
      steamCanInstallOrEnable: json['steam_can_install_or_enable'] == true,
      message: json['message']?.toString() ?? '',
    );
  }
}

class AudioHostStatusSection extends StatefulWidget {
  final double horizontalMargin;
  final VoidCallback? onDevicesChanged;

  const AudioHostStatusSection({
    Key? key,
    this.horizontalMargin = 15,
    this.onDevicesChanged,
  }) : super(key: key);

  @override
  State<AudioHostStatusSection> createState() => _AudioHostStatusSectionState();
}

class _AudioHostStatusSectionState extends State<AudioHostStatusSection> {
  _AudioHostDiagnostics? _diag;
  bool _loading = true;
  bool _installing = false;
  String? _actionMessage;

  @override
  void initState() {
    super.initState();
    _loadStatus();
  }

  Future<void> _loadStatus() async {
    if (mounted) {
      setState(() {
        _loading = true;
      });
    }
    try {
      final raw = await bind.mainGetCommon(key: 'audio-host-status');
      if (raw.isNotEmpty) {
        final decoded = jsonDecode(raw);
        if (decoded is Map<String, dynamic> && mounted) {
          setState(() {
            _diag = _AudioHostDiagnostics.fromJson(decoded);
          });
        }
      }
    } catch (e) {
      debugPrint('Failed to load audio-host-status: $e');
    } finally {
      if (mounted) {
        setState(() {
          _loading = false;
        });
      }
    }
  }

  Future<void> _confirmAndInstallSteamAudio() async {
    final diag = _diag;
    if (diag == null || _installing) return;

    final isEnableOnly = diag.steamDevicePresent && !diag.steamDeviceEnabled;
    final confirmed = await showDialog<bool>(
          context: context,
          builder: (dialogContext) => AlertDialog(
            title: Text(translate(isEnableOnly
                ? 'Enable Steam Streaming Speakers'
                : 'Install Steam Streaming Speakers')),
            content: Text(translate('steam-audio-install-confirm-tip')),
            actions: [
              TextButton(
                onPressed: () => Navigator.of(dialogContext).pop(false),
                child: Text(translate('Cancel')),
              ),
              TextButton(
                onPressed: () => Navigator.of(dialogContext).pop(true),
                child: Text(translate('Accept')),
              ),
            ],
          ),
        ) ??
        false;
    if (!confirmed || !mounted) return;

    setState(() {
      _installing = true;
      _actionMessage = null;
    });
    try {
      final raw = await bind.mainGetCommon(key: 'audio-install-steam-driver');
      if (raw.isNotEmpty) {
        final decoded = jsonDecode(raw);
        if (decoded is Map<String, dynamic>) {
          final msg = decoded['message']?.toString() ?? '';
          if (mounted) {
            setState(() {
              _actionMessage = msg;
            });
          }
        }
      }
      await _loadStatus();
      widget.onDevicesChanged?.call();
    } catch (e) {
      if (mounted) {
        setState(() {
          _actionMessage = e.toString();
        });
      }
    } finally {
      if (mounted) {
        setState(() {
          _installing = false;
        });
      }
    }
  }

  (String, Color, IconData) _badgeFor(_AudioHostDiagnostics diag) {
    switch (diag.state) {
      case 'no_audio_service':
        return (
          translate('audio-state-no-service'),
          Colors.red,
          Icons.error_outline
        );
      case 'no_playback_device':
        return (
          translate('audio-state-no-playback'),
          Colors.orange,
          Icons.volume_off_outlined
        );
      case 'steam_streaming_speakers':
        return (
          translate('audio-state-steam-streaming'),
          Colors.teal,
          Icons.surround_sound_outlined
        );
      case 'physical_or_generic_virtual':
      default:
        return (
          diag.defaultRenderIsVirtual
              ? translate('audio-state-virtual-device')
              : translate('audio-state-normal-device'),
          Colors.green,
          Icons.volume_up_outlined
        );
    }
  }

  @override
  Widget build(BuildContext context) {
    if (!isWindows) {
      return const Offstage();
    }
    final diag = _diag;
    return Padding(
      padding: EdgeInsets.only(
        left: widget.horizontalMargin,
        right: widget.horizontalMargin,
        top: 10,
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Text(
                translate('Audio Host Status'),
                style: Theme.of(context)
                    .textTheme
                    .bodyMedium
                    ?.copyWith(fontWeight: FontWeight.w600),
              ),
              const SizedBox(width: 8),
              if (diag != null) ...[
                Builder(builder: (context) {
                  final (label, color, icon) = _badgeFor(diag);
                  return Container(
                    padding:
                        const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                    decoration: BoxDecoration(
                      color: color.withOpacity(0.12),
                      borderRadius: BorderRadius.circular(10),
                      border: Border.all(color: color.withOpacity(0.45)),
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Icon(icon, size: 14, color: color),
                        const SizedBox(width: 4),
                        Text(
                          label,
                          style: TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w500,
                            color: color,
                          ),
                        ),
                      ],
                    ),
                  );
                }),
              ],
              const Spacer(),
              TextButton.icon(
                onPressed: (_loading || _installing) ? null : _loadStatus,
                icon: const Icon(Icons.refresh, size: 15),
                label: Text(translate('Refresh devices')),
              ),
            ],
          ),
          if (_loading && diag == null)
            const Padding(
              padding: EdgeInsets.symmetric(vertical: 6),
              child: LinearProgressIndicator(minHeight: 2),
            )
          else if (diag != null) ...[
            const SizedBox(height: 4),
            Text(
              diag.defaultRenderName != null &&
                      diag.defaultRenderName!.isNotEmpty
                  ? '${translate('Current Output')}: ${diag.defaultRenderName}'
                  : diag.message,
              style: Theme.of(context).textTheme.bodySmall,
            ),
            const SizedBox(height: 6),
            Wrap(
              spacing: 10,
              runSpacing: 6,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                Text(
                  diag.steamDriverInstalled
                      ? '${translate('Steam Streaming Speakers')}: ${diag.steamDeviceEnabled ? translate('Enabled') : translate('Disabled')}${diag.steamDriverVersion != null ? ' (v${diag.steamDriverVersion})' : ''}'
                      : '${translate('Steam Streaming Speakers')}: ${translate('Not installed')}${diag.steamBundledVersion != null ? ' (${translate('Bundled')} v${diag.steamBundledVersion})' : ''}',
                  style: Theme.of(context).textTheme.bodySmall,
                ),
                if (diag.steamCanInstallOrEnable)
                  OutlinedButton.icon(
                    onPressed:
                        _installing ? null : _confirmAndInstallSteamAudio,
                    icon: _installing
                        ? const SizedBox(
                            width: 14,
                            height: 14,
                            child: CircularProgressIndicator(strokeWidth: 2),
                          )
                        : const Icon(Icons.download_for_offline_outlined,
                            size: 16),
                    label: Text(translate(
                        diag.steamDevicePresent && !diag.steamDeviceEnabled
                            ? 'Enable Steam Streaming Speakers'
                            : 'Install Steam Streaming Speakers')),
                  ),
              ],
            ),
            if (_actionMessage != null && _actionMessage!.isNotEmpty) ...[
              const SizedBox(height: 4),
              Text(
                _actionMessage!,
                style: Theme.of(context).textTheme.bodySmall?.copyWith(
                      color: Theme.of(context).colorScheme.primary,
                    ),
              ),
            ],
          ],
        ],
      ),
    );
  }
}
