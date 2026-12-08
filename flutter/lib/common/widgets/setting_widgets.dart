import 'dart:convert';

import 'package:debounce_throttle/debounce_throttle.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:get/get.dart';

double fpsSliderStep(double fps) {
  if (fps < 10) return 1;
  if (fps < 15) return 2;
  if (fps < 30) return 1;
  if (fps < 60) return 5;
  if (fps < 120) return 10;
  return 20;
}

double snapFpsValue(double value) {
  final step = fpsSliderStep(value);
  final snapped = (value / step).round() * step;
  return snapped.clamp(kMinCustomFps, kMaxCustomFps).toDouble();
}

int fpsSliderDivisions(double min, double max) {
  var count = 0;
  var value = min;
  while (value < max - 0.5 && count < 1000) {
    value += fpsSliderStep(value);
    count += 1;
  }
  return count;
}

int fpsRangeDivisions(int min, int max) {
  var count = 0;
  var value = min.toDouble();
  while (value < max - 0.5 && count < 1000) {
    value += fpsSliderStep(value);
    count += 1;
  }
  return count;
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
                        .clamp(kMinCustomFps, kMaxCustomFps)
                        .toDouble(),
                    min: kMinCustomFps.toDouble(),
                    max: kMaxCustomFps.toDouble(),
                    divisions: fpsSliderDivisions(
                        kMinCustomFps.toDouble(), kMaxCustomFps.toDouble()),
                    onChanged: setFps == null
                        ? null
                        : (double value) async {
                            final snapped = snapFpsValue(value);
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
                    flex: 2,
                    child: Text(
                      translate('FPS'),
                      style: const TextStyle(fontSize: 15),
                    ))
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
  if (key == kOptionAllowTerminalClipboardWrite) {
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
  String? error,
}) {
  var target = initial.targetBitrateKbps
      .clamp(kMinCustomBitrateKbps, kMaxCustomBitrateKbps);
  var reference =
      initial.referenceBitrateKbps.clamp(kMinCustomBitrateKbps, target);
  var minFps = initial.minFps;
  var maxFps = initial.maxFps;

  void notify() {
    final next = CustomVideoPolicy(
      targetBitrateKbps: target,
      referenceBitrateKbps: reference,
      minFps: minFps,
      maxFps: maxFps,
    );
    if (next.validate() == null) {
      onChanged(next);
    }
  }

  Widget sliderRow({
    required String label,
    required int value,
    required int min,
    required int max,
    int? divisions,
    required Future<void> Function(int) onValue,
    required Future<void> Function(int) onSubmit,
    required String suffix,
  }) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(translate(label), style: TextStyle(fontSize: 14)),
        Row(
          children: [
            Expanded(
              flex: 3,
              child: Slider(
                value: value.clamp(min, max).toDouble(),
                min: min.toDouble(),
                max: max.toDouble(),
                divisions: divisions,
                onChanged: (next) async {
                  final rounded = snapCustomSliderValue(next, min, max);
                  await onValue(rounded);
                },
                onChangeEnd: (next) async {
                  final rounded = snapCustomSliderValue(next, min, max);
                  await onSubmit(rounded);
                },
              ),
            ),
            SizedBox(
              width: 130,
              child: TextFormField(
                key: ValueKey('$label-$value'),
                initialValue: value.toString(),
                keyboardType: TextInputType.number,
                decoration: InputDecoration(
                  isDense: true,
                  suffixText: suffix,
                  border: const OutlineInputBorder(),
                ),
                onFieldSubmitted: (text) async {
                  final parsed = int.tryParse(text.trim());
                  if (parsed != null) {
                    await onSubmit(parsed.clamp(min, max));
                  }
                },
              ),
            ),
          ],
        ),
      ],
    );
  }

  return StatefulBuilder(
    builder: (context, setState) => Column(
      mainAxisSize: MainAxisSize.min,
      children: [
        Builder(builder: (context) {
          final hint =
              predictVideoBudgetHint(reference, minFps, maxFps, target);
          return Align(
            alignment: Alignment.centerLeft,
            child: Text(hint,
                style: TextStyle(
                    fontSize: 11, color: Theme.of(context).hintColor)),
          );
        }),
        sliderRow(
          label: 'Target bitrate (kb/s)',
          value: target,
          min: kMinCustomBitrateKbps,
          max: kMaxCustomBitrateKbps,
          divisions: customSliderDivisions(
              kMinCustomBitrateKbps, kMaxCustomBitrateKbps),
          suffix: 'kb/s',
          onValue: (next) async {
            target = next;
            reference = reference.clamp(kMinCustomBitrateKbps, target);
            setState(() {});
          },
          onSubmit: (next) async {
            target = next;
            reference = reference.clamp(kMinCustomBitrateKbps, target);
            notify();
            setState(() {});
          },
        ),
        sliderRow(
          label: 'Reference bitrate (kb/s)',
          value: reference,
          min: kMinCustomBitrateKbps,
          max: target,
          divisions: customSliderDivisions(kMinCustomBitrateKbps, target),
          suffix: 'kb/s',
          onValue: (next) async {
            reference = next;
            setState(() {});
          },
          onSubmit: (next) async {
            reference = next;
            notify();
            setState(() {});
          },
        ),
        sliderRow(
          label: 'Minimum FPS',
          value: minFps,
          min: kMinCustomFps,
          max: maxFps,
          divisions: fpsRangeDivisions(kMinCustomFps, maxFps),
          suffix: 'FPS',
          onValue: (next) async {
            minFps = next;
            setState(() {});
          },
          onSubmit: (next) async {
            minFps = next;
            notify();
            setState(() {});
          },
        ),
        sliderRow(
          label: 'Maximum FPS',
          value: maxFps,
          min: minFps,
          max: kMaxCustomFps,
          divisions: fpsRangeDivisions(minFps, kMaxCustomFps),
          suffix: 'FPS',
          onValue: (next) async {
            maxFps = next;
            setState(() {});
          },
          onSubmit: (next) async {
            maxFps = next;
            notify();
            setState(() {});
          },
        ),
        if (error != null && error.isNotEmpty)
          Align(
            alignment: Alignment.centerLeft,
            child: Text(
              error,
              style: TextStyle(
                  fontSize: 12, color: Theme.of(context).colorScheme.error),
            ),
          ),
      ],
    ),
  );
}

int customSliderDivisions(int min, int max) {
  var count = 0;
  var value = min;
  while (value < max && count < 1000) {
    value += customBitrateStep(value);
    count += 1;
  }
  return count;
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

String predictVideoBudgetHint(
    int reference, int minFps, int maxFps, int target) {
  final baseline = (reference * 0.75).round();
  return 'Estimated clarity baseline ${_formatKbps(baseline)}. '
      'Reference ${_formatKbps(reference)} for $minFps–$maxFps FPS, '
      'target cap ${_formatKbps(target)}. This gray hint is an estimate.';
}

String _formatKbps(int kbps) =>
    kbps >= 1000 ? '${(kbps / 1000).toStringAsFixed(1)} Mb/s' : '$kbps kb/s';
