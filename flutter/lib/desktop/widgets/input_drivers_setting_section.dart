import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/platform_model.dart';

class _TouchHostStatus {
  final bool multiTouch;
  final bool pen;
  final int maxContacts;
  final String activeBackend;

  const _TouchHostStatus({
    required this.multiTouch,
    required this.pen,
    required this.maxContacts,
    required this.activeBackend,
  });

  factory _TouchHostStatus.fromJson(Map<String, dynamic> j) => _TouchHostStatus(
        multiTouch: j['multi_touch'] == true,
        pen: j['pen'] == true,
        maxContacts: (j['max_contacts'] as num?)?.toInt() ?? 0,
        activeBackend: j['active_backend']?.toString() ?? 'disabled',
      );
}

class _VirtualMouseHostStatus {
  final String activeBackend;
  final String activeKeyboardBackend;
  final bool zakoReady;
  final String? zakoInstalledVersion;
  final String? zakoBundledVersion;
  final bool gvinputReady;
  final bool uuycReady;
  final bool? touchpadLeaveOnWithMouse;

  const _VirtualMouseHostStatus({
    required this.activeBackend,
    required this.activeKeyboardBackend,
    required this.zakoReady,
    required this.zakoInstalledVersion,
    required this.zakoBundledVersion,
    required this.gvinputReady,
    required this.uuycReady,
    required this.touchpadLeaveOnWithMouse,
  });

  factory _VirtualMouseHostStatus.fromJson(Map<String, dynamic> j) =>
      _VirtualMouseHostStatus(
        activeBackend: j['active_backend']?.toString() ?? 'sendinput',
        activeKeyboardBackend:
            j['active_keyboard_backend']?.toString() ?? 'sendinput',
        zakoReady: j['zako_ready'] == true,
        zakoInstalledVersion: j['zako_installed_version']?.toString(),
        zakoBundledVersion: j['zako_bundled_version']?.toString(),
        gvinputReady: j['gvinput_ready'] == true,
        uuycReady: j['uuyc_ready'] == true,
        touchpadLeaveOnWithMouse:
            j['precision_touchpad_leave_on_with_mouse'] is bool
                ? j['precision_touchpad_leave_on_with_mouse'] as bool
                : null,
      );
}

class _GamepadHostStatus {
  final bool vigemBusReady;
  final String? vigemInstalledVersion;
  final bool vigemBundledAvailable;
  final String vigemBundledVersion;

  const _GamepadHostStatus({
    required this.vigemBusReady,
    required this.vigemInstalledVersion,
    required this.vigemBundledAvailable,
    required this.vigemBundledVersion,
  });

  factory _GamepadHostStatus.fromJson(Map<String, dynamic> j) =>
      _GamepadHostStatus(
        vigemBusReady: j['vigem_bus_ready'] == true,
        vigemInstalledVersion: j['vigem_installed_version']?.toString(),
        vigemBundledAvailable: j['vigem_bundled_available'] == true,
        vigemBundledVersion: j['vigem_bundled_version']?.toString() ?? '',
      );
}

class InputDriversSettingSection extends StatefulWidget {
  final bool enabled;
  final double horizontalMargin;

  const InputDriversSettingSection({
    Key? key,
    this.enabled = true,
    this.horizontalMargin = 15,
  }) : super(key: key);

  @override
  State<InputDriversSettingSection> createState() =>
      _InputDriversSettingSectionState();
}

class _InputDriversSettingSectionState
    extends State<InputDriversSettingSection> {
  _TouchHostStatus? _touchStatus;
  _VirtualMouseHostStatus? _mouseStatus;
  _GamepadHostStatus? _gamepadStatus;
  bool _loading = true;
  bool _busy = false;
  String? _statusMessage;

  @override
  void initState() {
    super.initState();
    _loadAll();
  }

  Future<void> _loadAll() async {
    if (mounted) {
      setState(() => _loading = true);
    }
    try {
      final results = await Future.wait([
        bind.mainGetCommon(key: 'touch-injection-status'),
        bind.mainGetCommon(key: 'virtual-mouse-status'),
        bind.mainGetCommon(key: 'gamepad-host-status'),
      ]);
      if (!mounted) return;
      setState(() {
        if (results[0].isNotEmpty) {
          final j = jsonDecode(results[0]);
          if (j is Map<String, dynamic>) {
            _touchStatus = _TouchHostStatus.fromJson(j);
          }
        }
        if (results[1].isNotEmpty) {
          final j = jsonDecode(results[1]);
          if (j is Map<String, dynamic>) {
            _mouseStatus = _VirtualMouseHostStatus.fromJson(j);
          }
        }
        if (results[2].isNotEmpty) {
          final j = jsonDecode(results[2]);
          if (j is Map<String, dynamic>) {
            _gamepadStatus = _GamepadHostStatus.fromJson(j);
          }
        }
      });
    } catch (e) {
      debugPrint('Failed to load host input driver status: $e');
    } finally {
      if (mounted) {
        setState(() => _loading = false);
      }
    }
  }

  Future<bool> _confirmDialog(String titleKey, String bodyKey) async {
    return await showDialog<bool>(
          context: context,
          builder: (dialogContext) => AlertDialog(
            title: Text(translate(titleKey)),
            content: Text(translate(bodyKey)),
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
  }

  Future<void> _runInstaller(
    String commonKey,
    String titleKey,
    String bodyKey,
  ) async {
    if (_busy) return;
    if (!await _confirmDialog(titleKey, bodyKey)) return;
    if (!mounted) return;
    setState(() {
      _busy = true;
      _statusMessage = null;
    });
    try {
      final raw = await bind.mainGetCommon(key: commonKey);
      if (raw.isNotEmpty) {
        final decoded = jsonDecode(raw);
        if (decoded is Map<String, dynamic> && mounted) {
          setState(() {
            _statusMessage = decoded['message']?.toString();
          });
        }
      }
      await _loadAll();
    } catch (e) {
      if (mounted) {
        setState(() => _statusMessage = e.toString());
      }
    } finally {
      if (mounted) {
        setState(() => _busy = false);
      }
    }
  }

  String _normalizeMousePref(String raw) {
    final v = raw.trim().toLowerCase();
    switch (v) {
      case 'zako':
      case 'zako_vmouse':
        return 'zako';
      case 'gvinput':
      case 'gameviewer':
        return 'gvinput';
      case 'uuycinput':
      case 'uuyc':
      case 'external_pipe':
      case 'pipe':
        return 'uuycinput';
      case 'sendinput':
      case 'disabled':
      case 'off':
        return 'sendinput';
      default:
        return 'auto';
    }
  }

  String _normalizeKeyboardPref(String raw) {
    final v = raw.trim().toLowerCase();
    switch (v) {
      case 'gvinput':
      case 'gameviewer':
        return 'gvinput';
      case 'uuycinput':
      case 'uuyc':
      case 'external_pipe':
      case 'pipe':
        return 'uuycinput';
      case 'sendinput':
      case 'disabled':
      case 'off':
      case 'zako':
      case 'zako_vmouse':
        return 'sendinput';
      default:
        return 'auto';
    }
  }

  String _currentOption(String key, String fallback) {
    final v = bind.mainGetOptionSync(key: key).trim();
    return v.isEmpty ? fallback : v;
  }

  /// Displays a clean label matching GPU Affinity style: no clutter when ready,
  /// only a subtle muted `(Driver missing)` / `(Not ready)` suffix when missing.
  Widget _labeledItem(
    BuildContext context,
    String title, {
    String? missingTag,
  }) {
    final mutedStyle = Theme.of(context).textTheme.bodySmall?.copyWith(
          color: Theme.of(context).hintColor,
        );
    return Row(
      children: [
        Flexible(
          child: Text(
            title,
            overflow: TextOverflow.ellipsis,
          ),
        ),
        if (missingTag != null) ...[
          const SizedBox(width: 6),
          Text(
            '($missingTag)',
            style: mutedStyle,
            overflow: TextOverflow.ellipsis,
          ),
        ],
      ],
    );
  }

  String _plainLabel(String title, {String? missingTag}) =>
      missingTag == null ? title : '$title ($missingTag)';

  @override
  Widget build(BuildContext context) {
    if (!isWindows) {
      return const Offstage();
    }
    final theme = Theme.of(context);
    final mutedStyle = theme.textTheme.bodySmall?.copyWith(
      color: theme.hintColor,
    );
    const labelStyle = TextStyle(fontSize: 14, fontWeight: FontWeight.w500);
    const fieldDecoration = InputDecoration(
      isDense: true,
      contentPadding: EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      border: OutlineInputBorder(),
    );

    final touchPref = _currentOption(kOptionTouchInjectionBackend, 'auto');
    final mousePref = _normalizeMousePref(
      bind.mainGetOptionSync(key: kOptionVirtualMouseBackend),
    );
    final kbPref = _normalizeKeyboardPref(
      bind.mainGetOptionSync(key: kOptionVirtualKeyboardBackend),
    );
    final gamepadType = _currentOption(kOptionGamepadVirtualType, 'auto');

    final mouse = _mouseStatus;
    final gamepad = _gamepadStatus;
    final touch = _touchStatus;

    final driverMissingText = translate('Driver missing');
    final notReadyText = translate('Not ready');

    final zakoMissing =
        (mouse != null && !mouse.zakoReady) ? driverMissingText : null;
    final gvMissing =
        (mouse != null && !mouse.gvinputReady) ? driverMissingText : null;
    final uuycMissing =
        (mouse != null && !mouse.uuycReady) ? notReadyText : null;
    final vigemMissing =
        (gamepad != null && !gamepad.vigemBusReady) ? driverMissingText : null;

    final mouseEntries = <(String, String, String?)>[
      ('auto', translate('Auto'), null),
      ('zako', 'ZakoVirtualMouse', zakoMissing),
      ('gvinput', 'GvInput', gvMissing),
      ('uuycinput', 'UUYCInput', uuycMissing),
      ('sendinput', 'SendInput', null),
    ];

    final kbEntries = <(String, String, String?)>[
      ('auto', translate('Auto'), null),
      ('gvinput', 'GvInput', gvMissing),
      ('uuycinput', 'UUYCInput', uuycMissing),
      ('sendinput', 'SendInput', null),
    ];

    final touchEntries = <(String, String)>[
      ('auto', translate('Auto')),
      ('synthetic_pointer', translate('Synthetic Pointer (Win10+)')),
      ('touch_injection', translate('Touch Injection (Win8+)')),
      ('disabled', translate('Disabled')),
    ];

    final gamepadEntries = <(String, String, String?)>[
      ('auto', translate('Auto'), vigemMissing),
      ('xbox360', 'Xbox 360', vigemMissing),
      ('ds4', 'DualShock 4', vigemMissing),
      ('disabled', translate('Disabled (do not receive remote gamepad)'), null),
    ];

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
          // 1. Game Mouse Backend
          Row(
            children: [
              Expanded(
                child: Text(
                  translate('Game mouse backend'),
                  style: labelStyle,
                ),
              ),
              TextButton.icon(
                onPressed: _loading || _busy ? null : _loadAll,
                icon: _loading
                    ? const SizedBox(
                        width: 14,
                        height: 14,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.refresh, size: 16),
                label: Text(translate('Refresh devices')),
                style: TextButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                ),
              ),
            ],
          ),
          const SizedBox(height: 4),
          DropdownButtonFormField<String>(
            value:
                mouseEntries.any((e) => e.$1 == mousePref) ? mousePref : 'auto',
            isExpanded: true,
            decoration: fieldDecoration,
            selectedItemBuilder: (ctx) => mouseEntries
                .map(
                  (e) => Align(
                    alignment: Alignment.centerLeft,
                    child: Text(
                      _plainLabel(e.$2, missingTag: e.$3),
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                )
                .toList(),
            items: mouseEntries
                .map(
                  (e) => DropdownMenuItem<String>(
                    value: e.$1,
                    child: _labeledItem(context, e.$2, missingTag: e.$3),
                  ),
                )
                .toList(),
            onChanged: !widget.enabled
                ? null
                : (v) async {
                    if (v == null) return;
                    await bind.mainSetOption(
                      key: kOptionVirtualMouseBackend,
                      value: v == 'auto' ? '' : v,
                    );
                    await _loadAll();
                  },
          ),
          const SizedBox(height: 12),
          // 1b. Game Keyboard Backend
          Text(
            translate('Game keyboard backend'),
            style: labelStyle,
          ),
          const SizedBox(height: 4),
          DropdownButtonFormField<String>(
            value: kbEntries.any((e) => e.$1 == kbPref) ? kbPref : 'auto',
            isExpanded: true,
            decoration: fieldDecoration,
            selectedItemBuilder: (ctx) => kbEntries
                .map(
                  (e) => Align(
                    alignment: Alignment.centerLeft,
                    child: Text(
                      _plainLabel(e.$2, missingTag: e.$3),
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                )
                .toList(),
            items: kbEntries
                .map(
                  (e) => DropdownMenuItem<String>(
                    value: e.$1,
                    child: _labeledItem(context, e.$2, missingTag: e.$3),
                  ),
                )
                .toList(),
            onChanged: !widget.enabled
                ? null
                : (v) async {
                    if (v == null) return;
                    await bind.mainSetOption(
                      key: kOptionVirtualKeyboardBackend,
                      value: v == 'auto' ? '' : v,
                    );
                    await _loadAll();
                  },
          ),
          if (mouse != null &&
              !mouse.zakoReady &&
              mouse.zakoBundledVersion != null &&
              mouse.zakoBundledVersion!.isNotEmpty) ...[
            const SizedBox(height: 8),
            Align(
              alignment: Alignment.centerLeft,
              child: OutlinedButton.icon(
                onPressed: !widget.enabled || _busy
                    ? null
                    : () => _runInstaller(
                          'virtual-mouse-install-zako',
                          'Install ZakoVirtualMouse',
                          'zako-vmouse-install-confirm-tip',
                        ),
                icon: const Icon(Icons.download_for_offline_outlined, size: 16),
                label: Text(translate('Install ZakoVirtualMouse')),
              ),
            ),
          ],
          if (mouse?.touchpadLeaveOnWithMouse == false) ...[
            const SizedBox(height: 6),
            Text(
              translate('touchpad-leave-on-warning'),
              style: theme.textTheme.bodySmall?.copyWith(
                color: Colors.orange.shade700,
              ),
            ),
          ],

          const Divider(height: 24),

          // 2. Touch Injection Backend
          Text(
            translate('Touch injection backend'),
            style: labelStyle,
          ),
          const SizedBox(height: 6),
          DropdownButtonFormField<String>(
            value:
                touchEntries.any((e) => e.$1 == touchPref) ? touchPref : 'auto',
            isExpanded: true,
            decoration: fieldDecoration,
            items: touchEntries
                .map(
                  (e) => DropdownMenuItem<String>(
                    value: e.$1,
                    child: Text(e.$2, overflow: TextOverflow.ellipsis),
                  ),
                )
                .toList(),
            onChanged: !widget.enabled
                ? null
                : (v) async {
                    if (v == null) return;
                    await bind.mainSetOption(
                      key: kOptionTouchInjectionBackend,
                      value: v == 'auto' ? '' : v,
                    );
                    await _loadAll();
                  },
          ),
          if (touch != null && touch.multiTouch) ...[
            const SizedBox(height: 4),
            Text(
              '${translate('Active backend')}: ${touch.activeBackend} (${touch.maxContacts}pt${touch.pen ? ' + Pen' : ''})',
              style: mutedStyle,
            ),
          ],

          const Divider(height: 24),

          // 3. Virtual Gamepad Type (ViGEmBus, follows keyboard/mouse permission)
          Text(
            translate('Virtual gamepad type'),
            style: labelStyle,
          ),
          const SizedBox(height: 6),
          DropdownButtonFormField<String>(
            value: gamepadEntries.any((e) => e.$1 == gamepadType)
                ? gamepadType
                : 'auto',
            isExpanded: true,
            decoration: fieldDecoration,
            selectedItemBuilder: (ctx) => gamepadEntries
                .map(
                  (e) => Align(
                    alignment: Alignment.centerLeft,
                    child: Text(
                      _plainLabel(e.$2, missingTag: e.$3),
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                )
                .toList(),
            items: gamepadEntries
                .map(
                  (e) => DropdownMenuItem<String>(
                    value: e.$1,
                    child: _labeledItem(context, e.$2, missingTag: e.$3),
                  ),
                )
                .toList(),
            onChanged: !widget.enabled
                ? null
                : (v) async {
                    if (v == null) return;
                    await bind.mainSetOption(
                      key: kOptionGamepadVirtualType,
                      value: v == 'auto' ? '' : v,
                    );
                    await _loadAll();
                  },
          ),
          const SizedBox(height: 6),
          Text(
            translate('gamepad-follows-keyboard-tip'),
            style: mutedStyle,
          ),
          if (gamepad != null &&
              !gamepad.vigemBusReady &&
              gamepad.vigemBundledAvailable) ...[
            const SizedBox(height: 8),
            Align(
              alignment: Alignment.centerLeft,
              child: OutlinedButton.icon(
                onPressed: !widget.enabled || _busy
                    ? null
                    : () => _runInstaller(
                          'gamepad-install-vigembus',
                          'Install ViGEmBus',
                          'vigembus-install-confirm-tip',
                        ),
                icon: const Icon(Icons.download_for_offline_outlined, size: 16),
                label: Text(translate('Install ViGEmBus')),
              ),
            ),
          ],

          if (_statusMessage != null && _statusMessage!.isNotEmpty) ...[
            const SizedBox(height: 10),
            Text(_statusMessage!, style: theme.textTheme.bodySmall),
          ],
        ],
      ),
    );
  }
}
