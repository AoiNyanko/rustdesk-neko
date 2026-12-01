import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';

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

GameMouseDialogSpec resolveGameMouseDialogSpec(String? vhidStatus) {
  if (vhidStatus == kGameMouseVhidReady) {
    return const GameMouseDialogSpec(
      canUseGameMouse: true,
      titleKey: 'game-mouse-ready-title',
      bodyKeys: ['game-mouse-ready-notice'],
      confirmKey: 'game-mouse-enter-button',
    );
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

void requestGameMouseMode(FFI ffi, {required bool enable}) {
  if (!enable) {
    ffi.inputModel.setGameMouseMode(false);
    return;
  }
  if (ffi.inputModel.relativeMouseMode.value &&
      ffi.inputModel.gameMouseMode.value) {
    return;
  }

  final spec = resolveGameMouseDialogSpec(ffi.ffiModel.pi.gameMouseVhidStatus);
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
}
