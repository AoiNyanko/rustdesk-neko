import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';

class GameMouseDialogSpec {
  final bool canUseGameMouse;
  final String titleKey;
  final List<String> bodyKeys;
  final String confirmKey;

  const GameMouseDialogSpec({
    required this.canUseGameMouse,
    required this.titleKey,
    required this.bodyKeys,
    required this.confirmKey,
  });
}

GameMouseDialogSpec resolveGameMouseDialogSpec(
  String? vhidStatus, {
  String? backend,
}) {
  if (vhidStatus == kGameMouseVhidReady) {
    switch (backend) {
      case kGameMouseBackendUuycInput:
        return const GameMouseDialogSpec(
          canUseGameMouse: true,
          titleKey: 'game-mouse-ready-title-uuycinput',
          bodyKeys: ['game-mouse-ready-notice-uuycinput'],
          confirmKey: 'game-mouse-enter-button',
        );
      case kGameMouseBackendZako:
        return const GameMouseDialogSpec(
          canUseGameMouse: true,
          titleKey: 'game-mouse-ready-title-zako',
          bodyKeys: ['game-mouse-ready-notice-zako'],
          confirmKey: 'game-mouse-enter-button',
        );
      case kGameMouseBackendGvInput:
      default:
        return const GameMouseDialogSpec(
          canUseGameMouse: true,
          titleKey: 'game-mouse-ready-title-gvinput',
          bodyKeys: ['game-mouse-ready-notice-gvinput'],
          confirmKey: 'game-mouse-enter-button',
        );
    }
  }
  final String reasonKey;
  switch (vhidStatus) {
    case kGameMouseVhidDriverMissing:
      reasonKey = 'game-mouse-driver-missing';
      break;
    case kGameMouseVhidDisabled:
      reasonKey = 'game-mouse-host-disabled';
      break;
    case kGameMouseVhidAccessError:
      reasonKey = 'game-mouse-driver-error';
      break;
    case kGameMouseVhidUnsupportedPlatform:
      reasonKey = 'game-mouse-unsupported-platform';
      break;
    default:
      reasonKey = 'game-mouse-not-supported-client';
      break;
  }
  return GameMouseDialogSpec(
    canUseGameMouse: false,
    titleKey: 'game-mouse-unavailable-title',
    bodyKeys: [reasonKey, 'game-mouse-fallback-warning'],
    confirmKey: 'game-mouse-switch-to-relative',
  );
}

enum NegotiationSource {
  peerHistory,
  hostPref,
  controllerPref,
  auto,
}

class ChannelBackendNegotiation {
  final String requested;
  final String actual;
  final NegotiationSource source;
  final bool fellBack;
  final String? unavailableStatus;

  const ChannelBackendNegotiation({
    required this.requested,
    required this.actual,
    required this.source,
    required this.fellBack,
    this.unavailableStatus,
  });
}

String normalizeGameInputBackend(String? raw, {required bool isKeyboard}) {
  final v = (raw ?? '').trim().toLowerCase();
  switch (v) {
    case 'zako':
    case 'zako_vmouse':
      return isKeyboard ? kGameMouseBackendSendInput : kGameMouseBackendZako;
    case 'gvinput':
    case 'gameviewer':
      return kGameMouseBackendGvInput;
    case 'uuycinput':
    case 'uuyc':
    case 'external_pipe':
    case 'pipe':
      return kGameMouseBackendUuycInput;
    case 'sendinput':
    case 'disabled':
    case 'off':
    case 'none':
      return kGameMouseBackendSendInput;
    default:
      return kGameMouseBackendAuto;
  }
}

String gameInputBackendDisplayName(String backend) {
  switch (backend) {
    case kGameMouseBackendZako:
      return 'ZakoVirtualMouse';
    case kGameMouseBackendGvInput:
      return 'GvInput';
    case kGameMouseBackendUuycInput:
      return 'UUYCInput';
    case kGameMouseBackendSendInput:
      return 'SendInput';
    default:
      return translate('Auto');
  }
}

String? _missingTagForStatus(String status) {
  switch (status) {
    case 'ready':
      return null;
    case 'not_ready':
    case 'not_configured':
      return translate('Not ready');
    case 'access_error':
      return translate('Access error');
    default:
      return translate('Driver missing');
  }
}

/// 3-tier controller <-> host backend negotiation (independent for mouse & keyboard):
/// 1. Controller per-peer remembered choice (`peerHistory` != auto)
/// 2. Host non-default preference (`hostPref` != auto)
/// 3. Controller global default (`controllerPref` != auto)
/// 4. Auto priority (`uuycinput -> gvinput -> zako -> sendinput` for mouse;
///    `uuycinput -> gvinput -> sendinput` for keyboard).
ChannelBackendNegotiation resolveChannelBackend({
  required RemoteInputBackends remote,
  required String peerHistory,
  required String controllerPref,
  required bool isKeyboard,
}) {
  final normPeer = normalizeGameInputBackend(peerHistory, isKeyboard: isKeyboard);
  final normHost = normalizeGameInputBackend(
    isKeyboard ? remote.hostKeyboardPref : remote.hostMousePref,
    isKeyboard: isKeyboard,
  );
  final normCtrl =
      normalizeGameInputBackend(controllerPref, isKeyboard: isKeyboard);

  final String requested;
  final NegotiationSource source;
  if (normPeer != kGameMouseBackendAuto) {
    requested = normPeer;
    source = NegotiationSource.peerHistory;
  } else if (normHost != kGameMouseBackendAuto) {
    requested = normHost;
    source = NegotiationSource.hostPref;
  } else if (normCtrl != kGameMouseBackendAuto) {
    requested = normCtrl;
    source = NegotiationSource.controllerPref;
  } else {
    requested = kGameMouseBackendAuto;
    source = NegotiationSource.auto;
  }

  String autoPick() {
    if (isKeyboard) {
      if (remote.uuycinputReady) return kGameMouseBackendUuycInput;
      if (remote.gvinputReady) return kGameMouseBackendGvInput;
      return kGameMouseBackendSendInput;
    } else {
      if (remote.uuycinputReady) return kGameMouseBackendUuycInput;
      if (remote.gvinputReady) return kGameMouseBackendGvInput;
      if (remote.zakoReady) return kGameMouseBackendZako;
      return kGameMouseBackendSendInput;
    }
  }

  if (requested == kGameMouseBackendAuto) {
    return ChannelBackendNegotiation(
      requested: kGameMouseBackendAuto,
      actual: autoPick(),
      source: source,
      fellBack: false,
    );
  }
  if (requested == kGameMouseBackendSendInput) {
    return ChannelBackendNegotiation(
      requested: kGameMouseBackendSendInput,
      actual: kGameMouseBackendSendInput,
      source: source,
      fellBack: false,
    );
  }

  final ready = isKeyboard
      ? remote.isKeyboardBackendReady(requested)
      : remote.isMouseBackendReady(requested);
  if (ready) {
    return ChannelBackendNegotiation(
      requested: requested,
      actual: requested,
      source: source,
      fellBack: false,
    );
  }

  return ChannelBackendNegotiation(
    requested: requested,
    actual: autoPick(),
    source: source,
    fellBack: true,
    unavailableStatus: remote.statusFor(requested),
  );
}

Future<void> requestGameMouseMode(FFI ffi, {required bool enable}) async {
  if (!enable) {
    ffi.inputModel.setGameMouseMode(false);
    return;
  }
  if (ffi.inputModel.relativeMouseMode.value &&
      ffi.inputModel.gameMouseMode.value) {
    return;
  }

  final vhidStatus = ffi.ffiModel.pi.gameMouseVhidStatus;
  final remote = ffi.ffiModel.pi.inputBackends;

  // Unsupported platform or legacy host without structured backend metadata:
  // show the standard unavailable / legacy dialog.
  if (remote == null ||
      vhidStatus == kGameMouseVhidUnsupportedPlatform ||
      (!remote.hasStructuredSnapshot && vhidStatus != kGameMouseVhidReady)) {
    final spec = resolveGameMouseDialogSpec(
      vhidStatus,
      backend: ffi.ffiModel.pi.gameMouseBackend,
    );
    ffi.dialogManager.show((setState, close, context) {
      submit() {
        close();
        Future.microtask(() {
          if (spec.canUseGameMouse) {
            ffi.inputModel.setGameMouseMode(true);
          } else {
            ffi.inputModel.setRelativeMouseMode(true);
          }
        });
      }

      return CustomAlertDialog(
        title: Text(translate(spec.titleKey)),
        content: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 460),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              for (var i = 0; i < spec.bodyKeys.length; i++) ...[
                if (i > 0) const SizedBox(height: 12),
                Text(translate(spec.bodyKeys[i])),
              ],
            ],
          ),
        ),
        actions: [
          dialogButton('Cancel', onPressed: close, isOutline: true),
          dialogButton(spec.confirmKey, onPressed: submit),
        ],
        onSubmit: submit,
        onCancel: close,
      );
    }, tag: 'game_mouse_mode_notice');
    return;
  }

  final savedMouse = normalizeGameInputBackend(
    await bind.sessionGetOption(
      sessionId: ffi.sessionId,
      arg: kOptionPeerGameMouseBackend,
    ),
    isKeyboard: false,
  );
  final savedKb = normalizeGameInputBackend(
    await bind.sessionGetOption(
      sessionId: ffi.sessionId,
      arg: kOptionPeerGameKeyboardBackend,
    ),
    isKeyboard: true,
  );
  final ctrlMousePref = normalizeGameInputBackend(
    bind.mainGetLocalOption(key: kOptionControllerGameMouseBackend),
    isKeyboard: false,
  );
  final ctrlKbPref = normalizeGameInputBackend(
    bind.mainGetLocalOption(key: kOptionControllerGameKeyboardBackend),
    isKeyboard: true,
  );

  String selectedMouse = savedMouse;
  String selectedKb = savedKb;

  ffi.dialogManager.show((setState, close, context) {
    final theme = Theme.of(context);
    final mutedStyle = theme.textTheme.bodySmall?.copyWith(
      color: theme.hintColor,
    );

    final mouseNeg = resolveChannelBackend(
      remote: remote,
      peerHistory: selectedMouse,
      controllerPref: ctrlMousePref,
      isKeyboard: false,
    );
    final kbNeg = resolveChannelBackend(
      remote: remote,
      peerHistory: selectedKb,
      controllerPref: ctrlKbPref,
      isKeyboard: true,
    );

    final bool anyVirtualReady =
        remote.zakoReady || remote.gvinputReady || remote.uuycinputReady;
    final bool effectiveHasVirtual =
        mouseNeg.actual != kGameMouseBackendSendInput ||
            kbNeg.actual != kGameMouseBackendSendInput;

    Widget labeledOption(String title, String? missingTag) {
      return Row(
        children: [
          Flexible(
            child: Text(title, overflow: TextOverflow.ellipsis),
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

    String plainOption(String title, String? missingTag) =>
        missingTag == null ? title : '$title ($missingTag)';

    String sourceCaption(ChannelBackendNegotiation neg) {
      switch (neg.source) {
        case NegotiationSource.peerHistory:
          return translate('game-input-source-peer-history');
        case NegotiationSource.hostPref:
          return translate('game-input-source-host-pref');
        case NegotiationSource.controllerPref:
          return translate('game-input-source-controller-pref');
        case NegotiationSource.auto:
          return translate('game-input-source-auto');
      }
    }

    final mouseEntries = <(String, String, String?)>[
      (kGameMouseBackendAuto, translate('Auto'), null),
      (
        kGameMouseBackendZako,
        'ZakoVirtualMouse',
        _missingTagForStatus(remote.zako)
      ),
      (
        kGameMouseBackendGvInput,
        'GvInput',
        _missingTagForStatus(remote.gvinput)
      ),
      (
        kGameMouseBackendUuycInput,
        'UUYCInput',
        _missingTagForStatus(remote.uuycinput)
      ),
      (kGameMouseBackendSendInput, 'SendInput', null),
    ];

    final kbEntries = <(String, String, String?)>[
      (kGameMouseBackendAuto, translate('Auto'), null),
      (
        kGameMouseBackendGvInput,
        'GvInput',
        _missingTagForStatus(remote.gvinput)
      ),
      (
        kGameMouseBackendUuycInput,
        'UUYCInput',
        _missingTagForStatus(remote.uuycinput)
      ),
      (kGameMouseBackendSendInput, 'SendInput', null),
    ];

    final fallbackLines = <String>[];
    if (mouseNeg.fellBack) {
      final tag = _missingTagForStatus(mouseNeg.unavailableStatus ?? '');
      fallbackLines.add(
        '${translate('Mouse')}: ${gameInputBackendDisplayName(mouseNeg.requested)}'
        '${tag != null ? ' ($tag)' : ''} → ${gameInputBackendDisplayName(mouseNeg.actual)}',
      );
    }
    if (kbNeg.fellBack) {
      final tag = _missingTagForStatus(kbNeg.unavailableStatus ?? '');
      fallbackLines.add(
        '${translate('Keyboard')}: ${gameInputBackendDisplayName(kbNeg.requested)}'
        '${tag != null ? ' ($tag)' : ''} → ${gameInputBackendDisplayName(kbNeg.actual)}',
      );
    }

    submit() async {
      await bind.sessionPeerOption(
        sessionId: ffi.sessionId,
        name: kOptionPeerGameMouseBackend,
        value: selectedMouse == kGameMouseBackendAuto ? '' : selectedMouse,
      );
      await bind.sessionPeerOption(
        sessionId: ffi.sessionId,
        name: kOptionPeerGameKeyboardBackend,
        value: selectedKb == kGameMouseBackendAuto ? '' : selectedKb,
      );
      close();
      Future.microtask(() {
        if (effectiveHasVirtual) {
          ffi.inputModel.setGameMouseMode(
            true,
            mouseBackend: mouseNeg.actual,
            keyboardBackend: kbNeg.actual,
          );
        } else {
          ffi.inputModel.setRelativeMouseMode(true);
        }
      });
    }

    const fieldDecoration = InputDecoration(
      isDense: true,
      contentPadding: EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      border: OutlineInputBorder(),
    );

    return CustomAlertDialog(
      title: Text(translate('Game mouse mode')),
      content: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 480),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            // Mouse backend selector
            Row(
              children: [
                Text(
                  translate('Game mouse backend'),
                  style: const TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w500,
                  ),
                ),
                const Spacer(),
                Text(sourceCaption(mouseNeg), style: mutedStyle),
              ],
            ),
            const SizedBox(height: 4),
            DropdownButtonFormField<String>(
              value: selectedMouse,
              isExpanded: true,
              decoration: fieldDecoration,
              selectedItemBuilder: (ctx) => mouseEntries
                  .map(
                    (e) => Align(
                      alignment: Alignment.centerLeft,
                      child: Text(
                        plainOption(e.$2, e.$3),
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  )
                  .toList(),
              items: mouseEntries
                  .map(
                    (e) => DropdownMenuItem<String>(
                      value: e.$1,
                      child: labeledOption(e.$2, e.$3),
                    ),
                  )
                  .toList(),
              onChanged: (v) {
                if (v == null) return;
                setState(() => selectedMouse = v);
              },
            ),
            const SizedBox(height: 12),

            // Keyboard backend selector
            Row(
              children: [
                Text(
                  translate('Game keyboard backend'),
                  style: const TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w500,
                  ),
                ),
                const Spacer(),
                Text(sourceCaption(kbNeg), style: mutedStyle),
              ],
            ),
            const SizedBox(height: 4),
            DropdownButtonFormField<String>(
              value: selectedKb,
              isExpanded: true,
              decoration: fieldDecoration,
              selectedItemBuilder: (ctx) => kbEntries
                  .map(
                    (e) => Align(
                      alignment: Alignment.centerLeft,
                      child: Text(
                        plainOption(e.$2, e.$3),
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                  )
                  .toList(),
              items: kbEntries
                  .map(
                    (e) => DropdownMenuItem<String>(
                      value: e.$1,
                      child: labeledOption(e.$2, e.$3),
                    ),
                  )
                  .toList(),
              onChanged: (v) {
                if (v == null) return;
                setState(() => selectedKb = v);
              },
            ),
            const SizedBox(height: 12),

            // Effective negotiated summary
            Container(
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              decoration: BoxDecoration(
                color: theme.colorScheme.surfaceContainerHighest.withOpacity(0.5),
                borderRadius: BorderRadius.circular(6),
              ),
              child: Text(
                '${translate('Effective backend')}: '
                '${translate('Mouse')} ${gameInputBackendDisplayName(mouseNeg.actual)}  ·  '
                '${translate('Keyboard')} ${gameInputBackendDisplayName(kbNeg.actual)}',
                style: theme.textTheme.bodySmall,
              ),
            ),

            // Explicit fallback notice when requested backend isn't ready on host
            if (fallbackLines.isNotEmpty) ...[
              const SizedBox(height: 10),
              Container(
                width: double.infinity,
                padding:
                    const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
                decoration: BoxDecoration(
                  color: Colors.orange.withOpacity(0.12),
                  borderRadius: BorderRadius.circular(6),
                  border: Border.all(color: Colors.orange.withOpacity(0.45)),
                ),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      translate('game-input-fallback-notice-title'),
                      style: theme.textTheme.bodySmall?.copyWith(
                        fontWeight: FontWeight.w600,
                        color: Colors.orange.shade800,
                      ),
                    ),
                    const SizedBox(height: 4),
                    for (final line in fallbackLines)
                      Text(
                        line,
                        style: theme.textTheme.bodySmall?.copyWith(
                          color: Colors.orange.shade900,
                        ),
                      ),
                  ],
                ),
              ),
            ],

            if (!anyVirtualReady) ...[
              const SizedBox(height: 10),
              Text(
                translate('game-mouse-fallback-warning'),
                style: mutedStyle,
              ),
            ],
          ],
        ),
      ),
      actions: [
        dialogButton('Cancel', onPressed: close, isOutline: true),
        dialogButton(
          effectiveHasVirtual
              ? 'game-mouse-enter-button'
              : 'game-mouse-switch-to-relative',
          onPressed: submit,
        ),
      ],
      onSubmit: submit,
      onCancel: close,
    );
  }, tag: 'game_mouse_mode_notice');
}
