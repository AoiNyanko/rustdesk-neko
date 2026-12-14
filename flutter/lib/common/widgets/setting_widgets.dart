import 'dart:convert';

import 'package:debounce_throttle/debounce_throttle.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:get/get.dart';

const int kNormalMinBitrateSliderKbps = 500;
const int kBitrateMidKbps = 25000;
const int kNormalMaxBitrateKbps = 85000;
const int kBitrateLowerStepKbps = 500;
const int kBitrateUpperStepKbps = 1000;
const int kMoreBitrateUpperStepKbps = 2000;
const int kNormalMaxFps = 120;
const int kNormalFpsStep = 1;
const int kMoreFpsStep = 5;

int snapToStep(double value, int min, int max, int step) {
  final safeStep = step <= 0 ? 1 : step;
  final snapped = ((value / safeStep).round()) * safeStep;
  return snapped.clamp(min, max);
}

/// Maps target bitrate kb/s to a piecewise [0.0, 1.0] slider position:
/// - [0.0, 0.5] -> 500..25,000 kb/s (step 500; covers 720p..1080p@120 / 2.5K@45)
/// - [0.5, 1.0] -> 25,000..85,000 kb/s (step 1000; covers 4K@60 H.264 / 4:4:4 AV1)
///                 or 25,000..150,000 kb/s (step 2000) when More is checked.
double bitrateToSliderPos(int kbps, {required bool more}) {
  final upperMax = more ? kMaxCustomBitrateKbps : kNormalMaxBitrateKbps;
  final clamped = kbps.clamp(kNormalMinBitrateSliderKbps, upperMax);
  if (clamped <= kBitrateMidKbps) {
    return 0.5 *
        (clamped - kNormalMinBitrateSliderKbps) /
        (kBitrateMidKbps - kNormalMinBitrateSliderKbps);
  }
  return 0.5 +
      0.5 * (clamped - kBitrateMidKbps) / (upperMax - kBitrateMidKbps);
}

int sliderPosToBitrate(double pos, {required bool more}) {
  final p = pos.clamp(0.0, 1.0);
  if (p <= 0.5) {
    final raw = kNormalMinBitrateSliderKbps +
        (p / 0.5) * (kBitrateMidKbps - kNormalMinBitrateSliderKbps);
    return snapToStep(
        raw, kNormalMinBitrateSliderKbps, kBitrateMidKbps, kBitrateLowerStepKbps);
  }
  final upperMax = more ? kMaxCustomBitrateKbps : kNormalMaxBitrateKbps;
  final step = more ? kMoreBitrateUpperStepKbps : kBitrateUpperStepKbps;
  final raw =
      kBitrateMidKbps + ((p - 0.5) / 0.5) * (upperMax - kBitrateMidKbps);
  return snapToStep(raw, kBitrateMidKbps, upperMax, step);
}

double fpsSliderStep(double fps) =>
    fps > kNormalMaxFps ? kMoreFpsStep.toDouble() : kNormalFpsStep.toDouble();

double snapFpsValue(double value, {bool more = false}) {
  final maxFps = more ? kMaxCustomFps : kNormalMaxFps;
  final step = more ? kMoreFpsStep : kNormalFpsStep;
  return snapToStep(value, kMinCustomFps, maxFps, step).toDouble();
}

customImageQualityWidget(
    {required double initQuality,
    required double initFps,
    required Function(double)? setQuality,
    required Function(double)? setFps,
    required bool showFps,
    required bool showMoreQuality}) {
  if (initQuality < kMinQuality ||
      initQuality > (showMoreQuality ? kMaxMoreQuality : kMaxQuality)) {
    initQuality = kDefaultQuality;
  }
  if (initFps < kMinCustomFps || initFps > kMaxCustomFps) {
    initFps = kDefaultFps;
  }
  final qualityValue = initQuality.obs;
  final fpsValue = initFps.obs;

  final RxBool moreQualityChecked = RxBool(qualityValue.value > kMaxQuality);
  final RxBool moreFpsChecked = RxBool(fpsValue.value > kNormalMaxFps);
  final debouncerQuality = Debouncer<double>(
    Duration(milliseconds: 1000),
    onChanged: setQuality,
    initialValue: qualityValue.value,
  );
  final debouncerFps = Debouncer<double>(
    Duration(milliseconds: 1000),
    onChanged: setFps,
    initialValue: fpsValue.value,
  );

  onMoreChanged(bool? value) {
    if (value == null) return;
    moreQualityChecked.value = value;
    if (!value && qualityValue.value > 100) {
      qualityValue.value = 100;
    }
    debouncerQuality.value = qualityValue.value;
  }

  onMoreFpsChanged(bool? value) {
    if (value == null) return;
    moreFpsChecked.value = value;
    if (!value && fpsValue.value > kNormalMaxFps) {
      fpsValue.value = kNormalMaxFps.toDouble();
      debouncerFps.value = fpsValue.value;
    }
  }

  return Column(
    children: [
      Obx(() => Row(
            children: [
              Expanded(
                flex: 3,
                child: Slider(
                  value: qualityValue.value,
                  min: kMinQuality,
                  max: moreQualityChecked.value ? kMaxMoreQuality : kMaxQuality,
                  divisions: moreQualityChecked.value
                      ? ((kMaxMoreQuality - kMinQuality) / 10).round()
                      : ((kMaxQuality - kMinQuality) / 5).round(),
                  onChanged: setQuality == null
                      ? null
                      : (double value) async {
                          qualityValue.value = value;
                          debouncerQuality.value = value;
                        },
                ),
              ),
              Expanded(
                  flex: 1,
                  child: Text(
                    '${qualityValue.value.round()}%',
                    style: const TextStyle(fontSize: 15),
                  )),
              Expanded(
                  flex: isMobile ? 2 : 1,
                  child: Text(
                    translate('Bitrate'),
                    style: const TextStyle(fontSize: 15),
                  )),
              // mobile doesn't have enough space
              if (showMoreQuality && !isMobile)
                Expanded(
                    flex: 1,
                    child: Row(
                      children: [
                        Checkbox(
                          value: moreQualityChecked.value,
                          onChanged: onMoreChanged,
                        ),
                        Expanded(
                          child: Text(translate('More')),
                        )
                      ],
                    ))
            ],
          )),
      if (showMoreQuality && isMobile)
        Obx(() => Row(
              children: [
                Expanded(
                  child: Align(
                    alignment: Alignment.centerRight,
                    child: Checkbox(
                      value: moreQualityChecked.value,
                      onChanged: onMoreChanged,
                    ),
                  ),
                ),
                Expanded(
                  child: Text(translate('More')),
                )
              ],
            )),
      if (showFps)
        Obx(() => Row(
              children: [
                Expanded(
                  flex: 3,
                  child: Slider(
                    value: fpsValue.value
                        .clamp(
                          kMinCustomFps.toDouble(),
                          (moreFpsChecked.value ? kMaxCustomFps : kNormalMaxFps)
                              .toDouble(),
                        )
                        .toDouble(),
                    min: kMinCustomFps.toDouble(),
                    max: (moreFpsChecked.value ? kMaxCustomFps : kNormalMaxFps)
                        .toDouble(),
                    onChanged: setFps == null
                        ? null
                        : (double value) async {
                            final snapped = snapFpsValue(value,
                                more: moreFpsChecked.value);
                            fpsValue.value = snapped;
                            debouncerFps.value = snapped;
                          },
                  ),
                ),
                Expanded(
                    flex: 1,
                    child: Text(
                      '${fpsValue.value.round()}',
                      style: const TextStyle(fontSize: 15),
                    )),
                Expanded(
                    flex: isMobile ? 2 : 1,
                    child: Text(
                      translate('FPS'),
                      style: const TextStyle(fontSize: 15),
                    )),
                if (!isMobile)
                  Expanded(
                    flex: 1,
                    child: Row(
                      children: [
                        Checkbox(
                          value: moreFpsChecked.value,
                          onChanged: setFps == null ? null : onMoreFpsChanged,
                        ),
                        Expanded(
                          child: Text(translate('More')),
                        ),
                      ],
                    ),
                  ),
              ],
            )),
    ],
  );
}

customImageQualitySetting() {
  final qualityKey = 'custom_image_quality';
  final fpsKey = 'custom-fps';

  final initQuality =
      (double.tryParse(bind.mainGetUserDefaultOption(key: qualityKey)) ??
          kDefaultQuality);
  final isQuanlityFixed = isOptionFixed(qualityKey);
  final initFps =
      (double.tryParse(bind.mainGetUserDefaultOption(key: fpsKey)) ??
          kDefaultFps);
  final isFpsFixed = isOptionFixed(fpsKey);

  return customImageQualityWidget(
      initQuality: initQuality,
      initFps: initFps,
      setQuality: isQuanlityFixed
          ? null
          : (v) {
              bind.mainSetUserDefaultOption(
                  key: qualityKey, value: v.toString());
            },
      setFps: isFpsFixed
          ? null
          : (v) {
              bind.mainSetUserDefaultOption(key: fpsKey, value: v.toString());
            },
      showFps: true,
      showMoreQuality: true);
}

List<Widget> ServerConfigImportExportWidgets(
  List<TextEditingController> controllers,
  List<RxString> errMsgs,
) {
  import() {
    Clipboard.getData(Clipboard.kTextPlain).then((value) {
      importConfig(controllers, errMsgs, value?.text);
    });
  }

  export() {
    final text = ServerConfig(
            idServer: controllers[0].text.trim(),
            relayServer: controllers[1].text.trim(),
            apiServer: controllers[2].text.trim(),
            key: controllers[3].text.trim())
        .encode();
    debugPrint("ServerConfig export: $text");
    Clipboard.setData(ClipboardData(text: text));
    showToast(translate('Export server configuration successfully'));
  }

  return [
    Tooltip(
      message: translate('Import server config'),
      child: IconButton(
          icon: Icon(Icons.paste, color: Colors.grey), onPressed: import),
    ),
    Tooltip(
        message: translate('Export Server Config'),
        child: IconButton(
            icon: Icon(Icons.copy, color: Colors.grey), onPressed: export))
  ];
}

List<(String, String)> otherDefaultSettings() {
  List<(String, String)> v = [
    ('View Mode', kOptionViewOnly),
    if ((isDesktop || isWebDesktop))
      ('show_monitors_tip', kKeyShowMonitorsToolbar),
    if ((isDesktop || isWebDesktop))
      ('Collapse toolbar', kOptionCollapseToolbar),
    ('Show remote cursor', kOptionShowRemoteCursor),
    ('Follow remote cursor', kOptionFollowRemoteCursor),
    ('Follow remote window focus', kOptionFollowRemoteWindow),
    if ((isDesktop || isWebDesktop)) ('Zoom cursor', kOptionZoomCursor),
    ('Show quality monitor', kOptionShowQualityMonitor),
    ('Mute', kOptionDisableAudio),
    if (isDesktop) ('Enable file copy and paste', kOptionEnableFileCopyPaste),
    ('Disable clipboard', kOptionDisableClipboard),
    ('Lock after session end', kOptionLockAfterSessionEnd),
    ('Privacy mode', kOptionPrivacyMode),
    ('True color (4:4:4)', kOptionI444),
    ('Reverse mouse wheel', kKeyReverseMouseWheel),
    ('swap-left-right-mouse', kOptionSwapLeftRightMouse),
    if (isDesktop)
      (
        'Show displays as individual windows',
        kKeyShowDisplaysAsIndividualWindows
      ),
    if (isDesktop)
      (
        'Use all my displays for the remote session',
        kKeyUseAllMyDisplaysForTheRemoteSession
      ),
    ('Keep terminal sessions on disconnect', kOptionTerminalPersistent),
    (
      'Allow terminal apps to copy to clipboard',
      kOptionAllowTerminalClipboardWrite
    ),
  ];

  return v;
}

String getOtherDefaultSettingOption(String key) {
  if (key == kOptionAllowTerminalClipboardWrite ||
      key == kOptionShowQualityMonitorMore) {
    return bind.mainGetLocalOption(key: key);
  }
  return bind.mainGetUserDefaultOption(key: key);
}

Future<void> setOtherDefaultSettingOption(String key, String value) {
  if (key == kOptionAllowTerminalClipboardWrite) {
    return bind.mainSetLocalOption(
      key: key,
      value: value == kTerminalClipboardWriteAllowed
          ? kTerminalClipboardWriteAllowed
          : kTerminalClipboardWriteDenied,
    );
  }
  if (key == kOptionShowQualityMonitorMore) {
    return bind.mainSetLocalOption(
      key: key,
      value: value == 'Y' ? 'Y' : '',
    );
  }
  return bind.mainSetUserDefaultOption(key: key, value: value);
}

bool isOtherDefaultSettingReadOnly(String key) =>
    isOptionFixed(key) ||
    (key == kOptionAllowTerminalClipboardWrite && bind.isDisableSettings());

class TrackpadSpeedWidget extends StatefulWidget {
  final SimpleWrapper<int> value;
  // If null, no debouncer will be applied.
  final Function(int)? onDebouncer;
  final ValueChanged<String>? onTextChanged;
  // IME actions call TextField.onSubmitted without reaching the dialog's
  // raw Enter handler, so the dialog needs a separate submission callback.
  final ValueChanged<String>? onTextSubmitted;

  TrackpadSpeedWidget({
    Key? key,
    required this.value,
    this.onDebouncer,
    this.onTextChanged,
    this.onTextSubmitted,
  });

  @override
  TrackpadSpeedWidgetState createState() => TrackpadSpeedWidgetState();
}

class TrackpadSpeedWidgetState extends State<TrackpadSpeedWidget> {
  final TextEditingController _controller = TextEditingController();
  late final Debouncer<int> debouncerSpeed;

  set value(int v) => widget.value.value = v;
  int get value => widget.value.value;

  void updateValue(int newValue) {
    setState(() {
      value = newValue.clamp(kMinTrackpadSpeed, kMaxTrackpadSpeed);
      // Scale the trackpad speed value to a percentage for display purposes.
      _controller.text = value.toString();
      if (widget.onDebouncer != null) {
        debouncerSpeed.setValue(value);
      }
    });
    widget.onTextChanged?.call(_controller.text);
  }

  void updateTextValue(String text) {
    widget.onTextChanged?.call(text);
    final newValue = int.tryParse(text);
    if (newValue == null ||
        newValue < kMinTrackpadSpeed ||
        newValue > kMaxTrackpadSpeed) {
      return;
    }
    setState(() => value = newValue);
  }

  void submitTextValue(String text) {
    final onTextSubmitted = widget.onTextSubmitted;
    if (onTextSubmitted != null) {
      onTextSubmitted(text);
      return;
    }
    if (widget.onTextChanged != null) {
      return;
    }
    final newValue = int.tryParse(text);
    if (newValue == null) {
      return;
    }
    updateValue(newValue);
  }

  @override
  void initState() {
    super.initState();
    debouncerSpeed = Debouncer<int>(
      Duration(milliseconds: 1000),
      onChanged: widget.onDebouncer,
      initialValue: widget.value.value,
    );
  }

  @override
  Widget build(BuildContext context) {
    if (_controller.text.isEmpty) {
      _controller.text = value.toString();
    }
    return Row(
      children: [
        Expanded(
          flex: 3,
          child: Slider(
            value: value.toDouble(),
            min: kMinTrackpadSpeed.toDouble(),
            max: kMaxTrackpadSpeed.toDouble(),
            divisions: ((kMaxTrackpadSpeed - kMinTrackpadSpeed) / 10).round(),
            onChanged: (double v) => updateValue(v.round()),
          ),
        ),
        Expanded(
            flex: 1,
            child: Row(
              children: [
                SizedBox(
                  width: 56,
                  child: TextField(
                    controller: _controller,
                    keyboardType: TextInputType.number,
                    textAlign: TextAlign.center,
                    onChanged: updateTextValue,
                    onSubmitted: submitTextValue,
                    style: const TextStyle(fontSize: 13),
                    decoration: InputDecoration(
                      contentPadding:
                          EdgeInsets.symmetric(vertical: 8.0, horizontal: 12.0),
                    ),
                  ),
                ).marginOnly(right: 8.0),
                Text(
                  '%',
                  style: const TextStyle(fontSize: 15),
                )
              ],
            )),
      ],
    );
  }
}

class CustomVideoPolicy {
  final int targetBitrateKbps;
  final int referenceBitrateKbps;
  final int minFps;
  final int maxFps;

  const CustomVideoPolicy({
    required this.targetBitrateKbps,
    required this.referenceBitrateKbps,
    required this.minFps,
    required this.maxFps,
  });

  factory CustomVideoPolicy.fromJson(Map<String, dynamic> json) {
    int read(String key, int fallback) {
      final value = json[key];
      if (value is num) return value.toInt();
      return int.tryParse(value?.toString() ?? '') ?? fallback;
    }

    return CustomVideoPolicy(
      targetBitrateKbps: read('target_bitrate_kbps', kDefaultCustomBitrateKbps),
      referenceBitrateKbps:
          read('reference_bitrate_kbps', kDefaultReferenceBitrateKbps),
      minFps: read('min_fps', kDefaultCustomMinFps),
      maxFps: read('max_fps', kDefaultCustomMaxFps),
    );
  }

  factory CustomVideoPolicy.defaults() => const CustomVideoPolicy(
        targetBitrateKbps: kDefaultCustomBitrateKbps,
        referenceBitrateKbps: kDefaultReferenceBitrateKbps,
        minFps: kDefaultCustomMinFps,
        maxFps: kDefaultCustomMaxFps,
      );

  static CustomVideoPolicy? tryParse(String? raw) {
    if (raw == null || raw.trim().isEmpty) return null;
    try {
      final decoded = jsonDecode(raw);
      if (decoded is Map<String, dynamic>) {
        return CustomVideoPolicy.fromJson(decoded);
      }
    } catch (_) {}
    return null;
  }

  String? validate() {
    if (targetBitrateKbps < kMinCustomBitrateKbps ||
        targetBitrateKbps > kMaxCustomBitrateKbps) {
      return 'Target bitrate must be between $kMinCustomBitrateKbps and '
          '$kMaxCustomBitrateKbps kb/s.';
    }
    if (referenceBitrateKbps < kMinCustomBitrateKbps ||
        referenceBitrateKbps > targetBitrateKbps) {
      return 'Reference bitrate must be between $kMinCustomBitrateKbps and '
          'the target bitrate.';
    }

    if (minFps < kMinCustomFps || maxFps > kMaxCustomFps) {
      return 'FPS must be between $kMinCustomFps and $kMaxCustomFps.';
    }
    if (minFps > maxFps) {
      return 'Minimum FPS cannot be greater than maximum FPS.';
    }
    return null;
  }

  Map<String, dynamic> toJson() => {
        'target_bitrate_kbps': targetBitrateKbps,
        'reference_bitrate_kbps': referenceBitrateKbps,
        'min_fps': minFps,
        'max_fps': maxFps,
      };

  CustomVideoPolicy copyWith({
    int? targetBitrateKbps,
    int? referenceBitrateKbps,
    int? minFps,
    int? maxFps,
  }) =>
      CustomVideoPolicy(
        targetBitrateKbps: targetBitrateKbps ?? this.targetBitrateKbps,
        referenceBitrateKbps: referenceBitrateKbps ?? this.referenceBitrateKbps,
        minFps: minFps ?? this.minFps,
        maxFps: maxFps ?? this.maxFps,
      );
}

Widget customVideoPolicyWidget(
  CustomVideoPolicy initial,
  ValueChanged<CustomVideoPolicy> onChanged, {
  ValueChanged<CustomVideoPolicy>? onDraftChanged,
  String? error,
  bool legacyHost = false,
  int remoteWidth = 1920,
  int remoteHeight = 1080,
}) =>
    CustomVideoPolicyEditor(
      initial: initial,
      onChanged: onChanged,
      onDraftChanged: onDraftChanged,
      error: error,
      legacyHost: legacyHost,
      remoteWidth: remoteWidth,
      remoteHeight: remoteHeight,
    );

class CustomVideoPolicyEditor extends StatefulWidget {
  final CustomVideoPolicy initial;
  final ValueChanged<CustomVideoPolicy> onChanged;
  final ValueChanged<CustomVideoPolicy>? onDraftChanged;
  final String? error;
  final bool legacyHost;
  final int remoteWidth;
  final int remoteHeight;

  const CustomVideoPolicyEditor({
    Key? key,
    required this.initial,
    required this.onChanged,
    this.onDraftChanged,
    this.error,
    this.legacyHost = false,
    this.remoteWidth = 1920,
    this.remoteHeight = 1080,
  }) : super(key: key);

  @override
  State<CustomVideoPolicyEditor> createState() =>
      _CustomVideoPolicyEditorState();
}

class _CustomVideoPolicyEditorState extends State<CustomVideoPolicyEditor> {
  late int _target;
  late int _reference;
  late int _minFps;
  late int _maxFps;
  late bool _moreBitrate;
  late bool _moreFps;
  late bool _followTargetBitrate;

  late final TextEditingController _targetCtrl;
  late final TextEditingController _refCtrl;
  late final TextEditingController _maxFpsCtrl;
  late final TextEditingController _minFpsCtrl;

  late final FocusNode _targetFocus;
  late final FocusNode _refFocus;
  late final FocusNode _maxFpsFocus;
  late final FocusNode _minFpsFocus;

  @override
  void initState() {
    super.initState();
    _target = widget.initial.targetBitrateKbps
        .clamp(kMinCustomBitrateKbps, kMaxCustomBitrateKbps);
    _reference = widget.initial.referenceBitrateKbps
        .clamp(kMinCustomBitrateKbps, _target);
    _maxFps = widget.initial.maxFps.clamp(kMinCustomFps, kMaxCustomFps);
    _minFps = widget.initial.minFps.clamp(kMinCustomFps, _maxFps);
    _moreBitrate = _target > kNormalMaxBitrateKbps;
    _moreFps = _maxFps > kNormalMaxFps;

    final autoRef = _defaultReferenceFor(_target);
    _followTargetBitrate = (_reference - autoRef).abs() <= 200;

    _targetCtrl = TextEditingController(text: _target.toString());
    _refCtrl = TextEditingController(text: _reference.toString());
    _maxFpsCtrl = TextEditingController(text: _maxFps.toString());
    _minFpsCtrl = TextEditingController(text: _minFps.toString());

    _targetFocus = FocusNode()..addListener(_onTargetBlur);
    _refFocus = FocusNode()..addListener(_onRefBlur);
    _maxFpsFocus = FocusNode()..addListener(_onMaxFpsBlur);
    _minFpsFocus = FocusNode()..addListener(_onMinFpsBlur);
  }

  @override
  void dispose() {
    _targetFocus.removeListener(_onTargetBlur);
    _refFocus.removeListener(_onRefBlur);
    _maxFpsFocus.removeListener(_onMaxFpsBlur);
    _minFpsFocus.removeListener(_onMinFpsBlur);
    _targetFocus.dispose();
    _refFocus.dispose();
    _maxFpsFocus.dispose();
    _minFpsFocus.dispose();
    _targetCtrl.dispose();
    _refCtrl.dispose();
    _maxFpsCtrl.dispose();
    _minFpsCtrl.dispose();
    super.dispose();
  }

  int _defaultReferenceFor(int targetKbps) {
    final raw = (targetKbps * 0.6).round();
    final step = raw < 1000 ? 50 : 100;
    return snapToStep(raw.toDouble(), kMinCustomBitrateKbps, targetKbps, step);
  }

  CustomVideoPolicy _currentPolicy() => CustomVideoPolicy(
        targetBitrateKbps: _target,
        referenceBitrateKbps: _reference,
        minFps: _minFps,
        maxFps: _maxFps,
      );

  void _syncControllers() {
    if (!_targetFocus.hasFocus) _targetCtrl.text = _target.toString();
    if (!_refFocus.hasFocus) _refCtrl.text = _reference.toString();
    if (!_maxFpsFocus.hasFocus) _maxFpsCtrl.text = _maxFps.toString();
    if (!_minFpsFocus.hasFocus) _minFpsCtrl.text = _minFps.toString();
  }

  void _emitDraft() {
    final next = _currentPolicy();
    if (next.validate() == null) {
      widget.onDraftChanged?.call(next);
    }
  }

  void _commit() {
    final next = _currentPolicy();
    if (next.validate() == null) {
      widget.onDraftChanged?.call(next);
      widget.onChanged(next);
    }
  }

  void _setTarget(int next, {bool commit = false, bool fromText = false}) {
    final clamped = next.clamp(kMinCustomBitrateKbps, kMaxCustomBitrateKbps);
    setState(() {
      _target = clamped;
      if (_target > kNormalMaxBitrateKbps) {
        _moreBitrate = true;
      }
      _reference = _followTargetBitrate
          ? _defaultReferenceFor(_target)
          : _reference.clamp(kMinCustomBitrateKbps, _target);
      if (!fromText) _targetCtrl.text = _target.toString();
      if (!_refFocus.hasFocus) _refCtrl.text = _reference.toString();
    });
    if (commit) {
      _commit();
    } else {
      _emitDraft();
    }
  }

  void _setReference(int next, {bool commit = false, bool fromText = false}) {
    final clamped = next.clamp(kMinCustomBitrateKbps, _target);
    setState(() {
      _followTargetBitrate = false;
      _reference = clamped;
      if (!fromText) _refCtrl.text = _reference.toString();
    });
    if (commit) {
      _commit();
    } else {
      _emitDraft();
    }
  }

  void _setFollowTargetBitrate(bool follow) {
    setState(() {
      _followTargetBitrate = follow;
      if (follow) {
        _reference = _defaultReferenceFor(_target);
        _refCtrl.text = _reference.toString();
      }
    });
    if (follow) {
      _commit();
    }
  }

  void _setMaxFps(int next, {bool commit = false, bool fromText = false}) {
    final clamped = next.clamp(kMinCustomFps, kMaxCustomFps);
    setState(() {
      _maxFps = clamped;
      if (_maxFps > kNormalMaxFps) {
        _moreFps = true;
      }
      if (_minFps > _maxFps) {
        _minFps = _maxFps;
      }
      if (!fromText) _maxFpsCtrl.text = _maxFps.toString();
      if (!_minFpsFocus.hasFocus) _minFpsCtrl.text = _minFps.toString();
    });
    if (commit) {
      _commit();
    } else {
      _emitDraft();
    }
  }

  void _setMinFps(int next, {bool commit = false, bool fromText = false}) {
    final clamped = next.clamp(kMinCustomFps, _maxFps);
    setState(() {
      _minFps = clamped;
      if (!fromText) _minFpsCtrl.text = _minFps.toString();
    });
    if (commit) {
      _commit();
    } else {
      _emitDraft();
    }
  }

  void _onTargetBlur() {
    if (_targetFocus.hasFocus) return;
    final parsed = int.tryParse(_targetCtrl.text.trim());
    if (parsed != null) {
      _setTarget(parsed, commit: true);
    } else {
      _syncControllers();
    }
  }

  void _onRefBlur() {
    if (_refFocus.hasFocus) return;
    final parsed = int.tryParse(_refCtrl.text.trim());
    if (parsed != null) {
      _setReference(parsed, commit: true);
    } else {
      _syncControllers();
    }
  }

  void _onMaxFpsBlur() {
    if (_maxFpsFocus.hasFocus) return;
    final parsed = int.tryParse(_maxFpsCtrl.text.trim());
    if (parsed != null) {
      _setMaxFps(parsed, commit: true);
    } else {
      _syncControllers();
    }
  }

  void _onMinFpsBlur() {
    if (_minFpsFocus.hasFocus) return;
    final parsed = int.tryParse(_minFpsCtrl.text.trim());
    if (parsed != null) {
      _setMinFps(parsed, commit: true);
    } else {
      _syncControllers();
    }
  }

  Widget _buildSliderControl({
    required String label,
    String? badge,
    Widget? headerTrailing,
    required double sliderValue,
    required double sliderMin,
    required double sliderMax,
    required ValueChanged<double> onSlide,
    required ValueChanged<double> onSlideEnd,
    required TextEditingController controller,
    required FocusNode focusNode,
    required String suffix,
    required double inputWidth,
    required ValueChanged<int> onTextLive,
    required ValueChanged<int> onTextCommit,
    bool? moreChecked,
    ValueChanged<bool>? onMoreChanged,
  }) {
    final safeMax = sliderMax > sliderMin ? sliderMax : sliderMin + 1;
    final clampedSlider = sliderValue.clamp(sliderMin, safeMax);
    return Padding(
      padding: const EdgeInsets.only(top: 10),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Text(translate(label), style: const TextStyle(fontSize: 14)),
              if (badge != null) ...[
                const SizedBox(width: 8),
                Text(
                  badge,
                  style: TextStyle(
                    fontSize: 12,
                    color: Theme.of(context).hintColor,
                  ),
                ),
              ],
              if (headerTrailing != null) ...[
                const Spacer(),
                headerTrailing,
              ],
            ],
          ),
          const SizedBox(height: 4),
          Row(
            children: [
              Expanded(
                child: Slider(
                  value: clampedSlider,
                  min: sliderMin,
                  max: safeMax,
                  onChanged: sliderMax > sliderMin ? onSlide : null,
                  onChangeEnd: sliderMax > sliderMin ? onSlideEnd : null,
                ),
              ),
              SizedBox(
                width: inputWidth,
                child: TextField(
                  controller: controller,
                  focusNode: focusNode,
                  keyboardType: TextInputType.number,
                  inputFormatters: [FilteringTextInputFormatter.digitsOnly],
                  style: const TextStyle(fontSize: 13),
                  decoration: InputDecoration(
                    isDense: true,
                    contentPadding:
                        const EdgeInsets.symmetric(horizontal: 10, vertical: 9),
                    suffixText: suffix,
                    border: const OutlineInputBorder(),
                  ),
                  onChanged: (text) {
                    final parsed = int.tryParse(text.trim());
                    if (parsed != null) {
                      onTextLive(parsed);
                    }
                  },
                  onSubmitted: (text) {
                    final parsed = int.tryParse(text.trim());
                    if (parsed != null) {
                      onTextCommit(parsed);
                    } else {
                      _syncControllers();
                    }
                  },
                ),
              ),
              if (moreChecked != null && onMoreChanged != null) ...[
                const SizedBox(width: 6),
                InkWell(
                  onTap: () => onMoreChanged(!moreChecked),
                  borderRadius: BorderRadius.circular(4),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Checkbox(
                        value: moreChecked,
                        visualDensity: VisualDensity.compact,
                        materialTapTargetSize: MaterialTapTargetSize.shrinkWrap,
                        onChanged: (v) {
                          if (v != null) onMoreChanged(v);
                        },
                      ),
                      Text(translate('More'),
                          style: const TextStyle(fontSize: 13)),
                    ],
                  ),
                ),
              ],
            ],
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final fpsSliderMax =
        (_moreFps ? kMaxCustomFps : kNormalMaxFps).toDouble();
    final fpsStep = _moreFps ? kMoreFpsStep : kNormalFpsStep;

    final legacyPct = widget.legacyHost
        ? legacyBitratePercentForKbps(
            _target,
            width: widget.remoteWidth,
            height: widget.remoteHeight,
          )
        : null;

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        _buildSliderControl(
          label: 'Target bitrate (kb/s)',
          badge:
              '${_formatKbps(_target)} · ${_moreBitrate ? '0.5–25 / 25–150M' : '0.5–25 / 25–85M'}',
          headerTrailing: legacyPct != null
              ? Container(
                  padding:
                      const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
                  decoration: BoxDecoration(
                    color: Theme.of(context)
                        .colorScheme
                        .surfaceVariant
                        .withOpacity(0.75),
                    borderRadius: BorderRadius.circular(4),
                  ),
                  child: Text(
                    '[传统客户端 $legacyPct% 码率]',
                    style: TextStyle(
                      fontSize: 11,
                      color: Theme.of(context).hintColor,
                    ),
                  ),
                )
              : null,
          sliderValue: bitrateToSliderPos(_target, more: _moreBitrate),
          sliderMin: 0.0,
          sliderMax: 1.0,
          onSlide: (pos) =>
              _setTarget(sliderPosToBitrate(pos, more: _moreBitrate)),
          onSlideEnd: (pos) => _setTarget(
            sliderPosToBitrate(pos, more: _moreBitrate),
            commit: true,
          ),
          controller: _targetCtrl,
          focusNode: _targetFocus,
          suffix: 'kb/s',
          inputWidth: 118,
          onTextLive: (v) {
            if (v >= kMinCustomBitrateKbps && v <= kMaxCustomBitrateKbps) {
              _setTarget(v, fromText: true);
            }
          },
          onTextCommit: (v) => _setTarget(v, commit: true),
          moreChecked: _moreBitrate,
          onMoreChanged: (checked) {
            setState(() {
              _moreBitrate = checked;
            });
            if (!checked && _target > kNormalMaxBitrateKbps) {
              _setTarget(kNormalMaxBitrateKbps, commit: true);
            }
          },
        ),
        _buildSliderControl(
          label: 'FPS',
          badge: _moreFps ? '5–240 (×5)' : '5–120',
          sliderValue: _maxFps.toDouble(),
          sliderMin: kMinCustomFps.toDouble(),
          sliderMax: fpsSliderMax,
          onSlide: (v) => _setMaxFps(
            snapToStep(v, kMinCustomFps, fpsSliderMax.round(), fpsStep),
          ),
          onSlideEnd: (v) => _setMaxFps(
            snapToStep(v, kMinCustomFps, fpsSliderMax.round(), fpsStep),
            commit: true,
          ),
          controller: _maxFpsCtrl,
          focusNode: _maxFpsFocus,
          suffix: 'FPS',
          inputWidth: 112,
          onTextLive: (v) {
            if (v >= kMinCustomFps && v <= kMaxCustomFps) {
              _setMaxFps(v, fromText: true);
            }
          },
          onTextCommit: (v) => _setMaxFps(v, commit: true),
          moreChecked: _moreFps,
          onMoreChanged: (checked) {
            setState(() {
              _moreFps = checked;
            });
            if (!checked && _maxFps > kNormalMaxFps) {
              _setMaxFps(kNormalMaxFps, commit: true);
            }
          },
        ),
        const SizedBox(height: 6),
        IgnorePointer(
          ignoring: widget.legacyHost,
          child: Opacity(
            opacity: widget.legacyHost ? 0.42 : 1.0,
            child: Theme(
              data: Theme.of(context).copyWith(dividerColor: Colors.transparent),
              child: ExpansionTile(
                tilePadding: EdgeInsets.zero,
                childrenPadding: const EdgeInsets.only(bottom: 4),
                dense: true,
                title: Text(
                  '${translate('Advanced')}  (${_formatKbps(_reference)} · ≥$_minFps FPS)',
                  style: TextStyle(
                    fontSize: 13,
                    color: Theme.of(context).hintColor,
                  ),
                ),
                children: [
                  _buildSliderControl(
                    label: 'Reference bitrate (kb/s)',
                    badge: _formatKbps(_reference),
                    headerTrailing: InkWell(
                      onTap: () =>
                          _setFollowTargetBitrate(!_followTargetBitrate),
                      borderRadius: BorderRadius.circular(4),
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Checkbox(
                            value: _followTargetBitrate,
                            visualDensity: VisualDensity.compact,
                            materialTapTargetSize:
                                MaterialTapTargetSize.shrinkWrap,
                            onChanged: (v) {
                              if (v != null) _setFollowTargetBitrate(v);
                            },
                          ),
                          Text(
                            translate('Follow target bitrate'),
                            style: const TextStyle(fontSize: 12),
                          ),
                        ],
                      ),
                    ),
                    sliderValue: _reference.toDouble(),
                    sliderMin: kMinCustomBitrateKbps.toDouble(),
                    sliderMax: _target.toDouble(),
                    onSlide: (v) => _setReference(
                      snapCustomSliderValue(v, kMinCustomBitrateKbps, _target),
                    ),
                    onSlideEnd: (v) => _setReference(
                      snapCustomSliderValue(v, kMinCustomBitrateKbps, _target),
                      commit: true,
                    ),
                    controller: _refCtrl,
                    focusNode: _refFocus,
                    suffix: 'kb/s',
                    inputWidth: 118,
                    onTextLive: (v) {
                      if (v >= kMinCustomBitrateKbps && v <= _target) {
                        _setReference(v, fromText: true);
                      }
                    },
                    onTextCommit: (v) => _setReference(v, commit: true),
                  ),
                  _buildSliderControl(
                    label: 'Minimum FPS',
                    sliderValue: _minFps.toDouble(),
                    sliderMin: kMinCustomFps.toDouble(),
                    sliderMax: _maxFps.toDouble(),
                    onSlide: (v) => _setMinFps(
                      snapToStep(v, kMinCustomFps, _maxFps, 1),
                    ),
                    onSlideEnd: (v) => _setMinFps(
                      snapToStep(v, kMinCustomFps, _maxFps, 1),
                      commit: true,
                    ),
                    controller: _minFpsCtrl,
                    focusNode: _minFpsFocus,
                    suffix: 'FPS',
                    inputWidth: 112,
                    onTextLive: (v) {
                      if (v >= kMinCustomFps && v <= _maxFps) {
                        _setMinFps(v, fromText: true);
                      }
                    },
                    onTextCommit: (v) => _setMinFps(v, commit: true),
                  ),
                ],
              ),
            ),
          ),
        ),
        if (widget.error != null && widget.error!.isNotEmpty)
          Padding(
            padding: const EdgeInsets.only(top: 6),
            child: Text(
              widget.error!,
              style: TextStyle(
                fontSize: 12,
                color: Theme.of(context).colorScheme.error,
              ),
            ),
          ),
      ],
    );
  }
}

int snapCustomSliderValue(double value, int min, int max) {
  final rounded = value.round();
  final step = customBitrateStep(rounded);
  final snapped = ((rounded + step ~/ 2) ~/ step) * step;
  return snapped.clamp(min, max);
}

/// Reference is the clarity baseline; target is the hard peak the user permits.
bool validateCustomVideoPolicy({
  required int target,
  required int reference,
  required int minFps,
  required int maxFps,
}) =>
    target >= kMinCustomBitrateKbps &&
    target <= kMaxCustomBitrateKbps &&
    reference >= kMinCustomBitrateKbps &&
    reference <= target &&
    minFps >= kMinCustomFps &&
    maxFps <= kMaxCustomFps &&
    minFps <= maxFps;

int customBitrateStep(int kbps) {
  if (kbps < 1000) return 50;
  if (kbps < 3000) return 100;
  if (kbps < 10000) return 500;
  if (kbps < 30000) return 1000;
  return 2000;
}

String _formatKbps(int kbps) =>
    kbps >= 1000 ? '${(kbps / 1000).toStringAsFixed(1)} Mb/s' : '$kbps kb/s';

int _legacyBaseBitrate(int width, int height) {
  const presets = [
    [640, 480, 400],
    [800, 600, 500],
    [1024, 768, 800],
    [1280, 720, 1000],
    [1366, 768, 1100],
    [1440, 900, 1300],
    [1600, 900, 1500],
    [1920, 1080, 2073],
    [2048, 1080, 2200],
    [2560, 1440, 3000],
    [3440, 1440, 4000],
    [3840, 2160, 5000],
    [7680, 4320, 12000],
  ];
  final w = width > 0 ? width : 1920;
  final h = height > 0 ? height : 1080;
  final pixels = w * h;
  var bestPixels = 1920 * 1080;
  var bestBitrate = 2073;
  var bestDiff = (bestPixels - pixels).abs();
  for (final p in presets) {
    final pp = p[0] * p[1];
    final diff = (pp - pixels).abs();
    if (diff < bestDiff) {
      bestDiff = diff;
      bestPixels = pp;
      bestBitrate = p[2];
    }
  }
  return (bestBitrate * (pixels / bestPixels)).round();
}

int _calcLegacyBitrateKbps(int width, int height, double ratio) {
  final base = _legacyBaseBitrate(width, height) * ratio;
  const threshold = 2000.0;
  const decayRate = 0.001;
  final factor = base > threshold
      ? 1.0 + 0.5 / (1.0 + (base - threshold) * decayRate)
      : 1.5;
  return (base * factor).floor();
}

int legacyBitratePercentForKbps(
  int targetKbps, {
  int width = 1920,
  int height = 1080,
}) {
  const minPct = 10;
  const maxPct = 2000;
  if (targetKbps >= _calcLegacyBitrateKbps(width, height, maxPct * 2 / 100.0)) {
    return maxPct;
  }
  if (targetKbps <= _calcLegacyBitrateKbps(width, height, minPct * 2 / 100.0)) {
    return minPct;
  }
  var lo = minPct;
  var hi = maxPct;
  while (lo < hi) {
    final mid = lo + ((hi - lo) >> 1);
    final kbps = _calcLegacyBitrateKbps(width, height, mid * 2 / 100.0);
    if (kbps < targetKbps) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }
  return lo.clamp(minPct, maxPct);
}
