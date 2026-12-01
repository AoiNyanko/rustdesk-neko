import 'package:flutter_hbb/common/widgets/game_mouse_dialog.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('resolveGameMouseDialogSpec reports ready capabilities and legacy paths', () {
    final spec = resolveGameMouseDialogSpec(kGameMouseVhidReady);
    expect(spec.canUseGameMouse, isTrue);
    expect(spec.titleKey, 'game-mouse-ready-title');
    expect(spec.bodyKeys, ['game-mouse-ready-notice']);
    expect(spec.confirmKey, 'game-mouse-enter-button');
  });

  test('resolveGameMouseDialogSpec distinguishes stock client from missing/disabled driver', () {
    final stock = resolveGameMouseDialogSpec(null);
    expect(stock.canUseGameMouse, isFalse);
    expect(stock.bodyKeys, [
      'game-mouse-not-supported-client',
      'game-mouse-fallback-warning',
    ]);
    expect(stock.confirmKey, 'game-mouse-switch-to-relative');

    final missing = resolveGameMouseDialogSpec(kGameMouseVhidDriverMissing);
    expect(missing.canUseGameMouse, isFalse);
    expect(missing.bodyKeys, [
      'game-mouse-driver-missing',
      'game-mouse-fallback-warning',
    ]);

    final disabled = resolveGameMouseDialogSpec(kGameMouseVhidDisabled);
    expect(disabled.canUseGameMouse, isFalse);
    expect(disabled.bodyKeys, [
      'game-mouse-host-disabled',
      'game-mouse-fallback-warning',
    ]);

    final error = resolveGameMouseDialogSpec(kGameMouseVhidAccessError);
    expect(error.canUseGameMouse, isFalse);
    expect(error.bodyKeys, [
      'game-mouse-driver-error',
      'game-mouse-fallback-warning',
    ]);

    final nonWindows = resolveGameMouseDialogSpec(kGameMouseVhidUnsupportedPlatform);
    expect(nonWindows.canUseGameMouse, isFalse);
    expect(nonWindows.bodyKeys, [
      'game-mouse-unsupported-platform',
      'game-mouse-fallback-warning',
    ]);
  });
}
