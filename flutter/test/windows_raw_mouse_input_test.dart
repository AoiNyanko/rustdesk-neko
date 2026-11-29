import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_hbb/utils/windows_raw_mouse_input.dart';
import 'package:flutter_test/flutter_test.dart';

const _channel = MethodChannel('org.rustdesk.rustdesk/raw_mouse');

Future<void> _nativeCall(String method, [Object? arguments]) async {
  final completed = Completer<void>();
  TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
      .handlePlatformMessage(
    _channel.name,
    const StandardMethodCodec().encodeMethodCall(MethodCall(method, arguments)),
    (_) => completed.complete(),
  );
  await completed.future;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final calls = <String>[];
  final captures = <WindowsRawMouseInput>[];

  setUp(() {
    calls.clear();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, (call) async {
      calls.add(call.method);
      return true;
    });
  });

  tearDown(() async {
    for (final capture in captures) {
      await capture.disable();
    }
    captures.clear();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, null);
  });

  testWidgets('raw counts retain precision and split below the receiver limit',
      (tester) async {
    final deltas = <(int, int)>[];
    final capture = WindowsRawMouseInput(
      onDelta: (dx, dy) async {
        deltas.add((dx, dy));
        return true;
      },
      onCaptureLost: () => fail('Capture should remain active'),
    );
    captures.add(capture);
    expect(await capture.enable(), WindowsRawMouseEnableResult.enabled);
    await _nativeCall('onRawMouseDelta', {'dx': 1, 'dy': -1});
    await _nativeCall('onRawMouseDelta', {'dx': 25000, 'dy': -40002});
    expect(deltas, isEmpty);
    await tester.pump(const Duration(milliseconds: 4));
    expect(deltas.fold<int>(0, (sum, delta) => sum + delta.$1), 25001);
    expect(deltas.fold<int>(0, (sum, delta) => sum + delta.$2), -40003);
    expect(deltas.every((d) => d.$1.abs() <= 10000 && d.$2.abs() <= 10000),
        isTrue);
    await capture.disable();
    expect(calls, ['enableRawMouseInput', 'disableRawMouseInput']);
  });

  testWidgets(
      'one session owns native callbacks and capture loss cancels motion',
      (tester) async {
    final received = <String>[];
    late WindowsRawMouseInput first;
    first = WindowsRawMouseInput(
      onDelta: (dx, dy) async {
        received.add('first:$dx,$dy');
        return true;
      },
      onCaptureLost: () => received.add('lost'),
    );
    final second = WindowsRawMouseInput(
      onDelta: (dx, dy) async {
        received.add('second:$dx,$dy');
        return true;
      },
      onCaptureLost: () => fail('The second session does not own capture'),
    );
    captures.addAll([first, second]);
    expect(await first.enable(), WindowsRawMouseEnableResult.enabled);
    expect(await second.enable(), WindowsRawMouseEnableResult.busy);
    await second.disable();
    await _nativeCall('onRawMouseDelta', {'dx': 7, 'dy': -3});
    await tester.pump(const Duration(milliseconds: 4));
    expect(received, ['first:7,-3']);
    await _nativeCall('onRawMouseDelta', {'dx': 50, 'dy': 60});
    await _nativeCall('onRawMouseCaptureLost');
    await tester.pump(const Duration(milliseconds: 4));
    expect(received, ['first:7,-3', 'lost']);
    expect(await second.enable(), WindowsRawMouseEnableResult.enabled);
    await _nativeCall('onRawMouseDelta', {'dx': -2, 'dy': 5});
    await tester.pump(const Duration(milliseconds: 4));
    expect(received.last, 'second:-2,5');
  });

  testWidgets(
      'disable cancels pending enable and unsupported runners fall back',
      (tester) async {
    final enableReply = Completer<bool>();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, (call) async {
      calls.add(call.method);
      if (call.method == 'enableRawMouseInput') return enableReply.future;
      return true;
    });
    final deltas = <(int, int)>[];
    final capture = WindowsRawMouseInput(
      onDelta: (dx, dy) async {
        deltas.add((dx, dy));
        return true;
      },
      onCaptureLost: () {},
    );
    captures.add(capture);
    final enabling = capture.enable();
    await capture.disable();
    enableReply.complete(true);
    expect(await enabling, WindowsRawMouseEnableResult.cancelled);
    await _nativeCall('onRawMouseDelta', {'dx': 100, 'dy': 100});
    await tester.pump(const Duration(milliseconds: 4));
    expect(deltas, isEmpty);
    expect(calls, ['enableRawMouseInput', 'disableRawMouseInput']);
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(_channel, (_) async => false);
    expect(await capture.enable(), WindowsRawMouseEnableResult.unavailable);
    expect(capture.isCapturing, isFalse);
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            _channel, (_) async => throw MissingPluginException());
    expect(await capture.enable(), WindowsRawMouseEnableResult.unavailable);
  });
}
