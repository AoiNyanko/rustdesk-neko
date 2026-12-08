import 'package:flutter_hbb/common/widgets/game_mouse_dialog.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('resolveGameMouseDialogSpec reports ready capabilities per backend', () {
    final gv = resolveGameMouseDialogSpec(
      kGameMouseVhidReady,
      backend: kGameMouseBackendGvInput,
    );
    expect(gv.canUseGameMouse, isTrue);
    expect(gv.titleKey, 'game-mouse-ready-title-gvinput');
    expect(gv.bodyKeys, ['game-mouse-ready-notice-gvinput']);
    expect(gv.confirmKey, 'game-mouse-enter-button');

    final uuyc = resolveGameMouseDialogSpec(
      kGameMouseVhidReady,
      backend: kGameMouseBackendUuycInput,
    );
    expect(uuyc.titleKey, 'game-mouse-ready-title-uuycinput');

    final zako = resolveGameMouseDialogSpec(
      kGameMouseVhidReady,
      backend: kGameMouseBackendZako,
    );
    expect(zako.titleKey, 'game-mouse-ready-title-zako');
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

  test('resolveChannelBackend applies 3-tier priority and explicit fallback', () {
    const allReady = RemoteInputBackends(
      zako: 'ready',
      gvinput: 'ready',
      uuycinput: 'ready',
      sendinput: 'ready',
      hostMousePref: 'gvinput',
      hostKeyboardPref: 'auto',
      activeMouseBackend: 'gvinput',
      activeKeyboardBackend: 'uuycinput',
      vhidStatus: 'ready',
      hasStructuredSnapshot: true,
    );

    // Tier 1 (peerHistory) overrides Tier 2 (hostPref) and Tier 3 (controllerPref)
    final t1 = resolveChannelBackend(
      remote: allReady,
      peerHistory: 'zako',
      controllerPref: 'uuycinput',
      isKeyboard: false,
    );
    expect(t1.source, NegotiationSource.peerHistory);
    expect(t1.actual, kGameMouseBackendZako);
    expect(t1.fellBack, isFalse);

    // Tier 2 (non-default hostPref) overrides Tier 3 (controllerPref) when peerHistory is auto
    final t2 = resolveChannelBackend(
      remote: allReady,
      peerHistory: '',
      controllerPref: 'uuycinput',
      isKeyboard: false,
    );
    expect(t2.source, NegotiationSource.hostPref);
    expect(t2.actual, kGameMouseBackendGvInput);
    expect(t2.fellBack, isFalse);

    // Tier 3 (controllerPref) applies when peerHistory is auto AND hostPref is auto
    final t3 = resolveChannelBackend(
      remote: allReady,
      peerHistory: '',
      controllerPref: 'gvinput',
      isKeyboard: true,
    );
    expect(t3.source, NegotiationSource.controllerPref);
    expect(t3.actual, kGameMouseBackendGvInput);
    expect(t3.fellBack, isFalse);

    // Unavailable requested backend reports fellBack=true and names fallback target
    const onlyGvReady = RemoteInputBackends(
      zako: 'driver_missing',
      gvinput: 'ready',
      uuycinput: 'not_ready',
      sendinput: 'ready',
      hostMousePref: 'auto',
      hostKeyboardPref: 'auto',
      activeMouseBackend: 'gvinput',
      activeKeyboardBackend: 'gvinput',
      vhidStatus: 'ready',
      hasStructuredSnapshot: true,
    );
    final fb = resolveChannelBackend(
      remote: onlyGvReady,
      peerHistory: 'uuycinput',
      controllerPref: '',
      isKeyboard: false,
    );
    expect(fb.fellBack, isTrue);
    expect(fb.requested, kGameMouseBackendUuycInput);
    expect(fb.actual, kGameMouseBackendGvInput);
    expect(fb.unavailableStatus, 'not_ready');
  });
}
