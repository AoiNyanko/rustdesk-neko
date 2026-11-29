import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

enum WindowsRawMouseEnableResult { enabled, unavailable, busy, cancelled }

/// Owns this engine's Windows capture and batches unscaled device counts.
class WindowsRawMouseInput {
  WindowsRawMouseInput({
    required this.onDelta,
    required this.onCaptureLost,
  });

  final Future<bool> Function(int dx, int dy) onDelta;
  final VoidCallback onCaptureLost;

  static const _channel = MethodChannel('org.rustdesk.rustdesk/raw_mouse');
  static WindowsRawMouseInput? _owner;
  static bool _initialized = false;
  static const _batchInterval = Duration(milliseconds: 4);
  // The receiver clamps each axis to this range.
  static const _maxDelta = 10000;

  bool _running = false;
  int _generation = 0;
  int _pendingX = 0;
  int _pendingY = 0;
  Timer? _timer;
  bool _flushing = false;

  // Reserve ownership during enable/disable too, so legacy clipping cannot
  // replace the native clip while a platform call is in flight.
  bool get isCapturing => identical(_owner, this);

  static void _initialize() {
    if (_initialized) return;
    _initialized = true;
    _channel.setMethodCallHandler((call) async {
      final owner = _owner;
      if (owner == null) return;
      if (call.method == 'onRawMouseDelta') {
        final args = call.arguments;
        if (args is Map && args['dx'] is int && args['dy'] is int) {
          owner._add(args['dx'] as int, args['dy'] as int);
        }
      } else if (call.method == 'onRawMouseCaptureLost') {
        owner._cancel();
        _owner = null;
        owner.onCaptureLost();
      }
    });
  }

  Future<WindowsRawMouseEnableResult> enable() async {
    _initialize();
    if (_owner != null) return WindowsRawMouseEnableResult.busy;
    _owner = this;
    final generation = ++_generation;
    bool enabled = false;
    try {
      enabled =
          await _channel.invokeMethod<bool>('enableRawMouseInput') == true;
    } on MissingPluginException {
      // Older runners keep using the existing Flutter pointer path.
    } on PlatformException catch (e) {
      debugPrint('[RelMouse] Raw mouse setup failed: $e');
    }
    if (_generation != generation || !isCapturing) {
      return WindowsRawMouseEnableResult.cancelled;
    }
    if (!enabled) {
      _owner = null;
      return WindowsRawMouseEnableResult.unavailable;
    }
    _running = true;
    return WindowsRawMouseEnableResult.enabled;
  }

  Future<void> disable() async {
    if (!isCapturing) return;
    _cancel();
    try {
      await _channel.invokeMethod<bool>('disableRawMouseInput');
    } on MissingPluginException {
      // No native capture exists in an older runner.
    } on PlatformException catch (e) {
      debugPrint('[RelMouse] Raw mouse release failed: $e');
    } finally {
      if (isCapturing) _owner = null;
    }
  }

  void _cancel() {
    _running = false;
    ++_generation;
    _timer?.cancel();
    _timer = null;
    _pendingX = 0;
    _pendingY = 0;
    _flushing = false;
  }

  void _add(int dx, int dy) {
    if (!_running) return;
    _pendingX += dx;
    _pendingY += dy;
    _schedule();
  }

  void _schedule() {
    if (_timer != null || _flushing || !_running) return;
    if (_pendingX == 0 && _pendingY == 0) return;
    _timer = Timer(_batchInterval, _flush);
  }

  Future<void> _flush() async {
    _timer = null;
    _flushing = true;
    final generation = _generation;
    try {
      // Bound each batch's work while preserving excess counts for the next.
      for (var i = 0; i < 32 && _running && generation == _generation; ++i) {
        if (_pendingX == 0 && _pendingY == 0) break;
        final dx = _pendingX.clamp(-_maxDelta, _maxDelta);
        final dy = _pendingY.clamp(-_maxDelta, _maxDelta);
        _pendingX -= dx;
        _pendingY -= dy;
        final sent = await onDelta(dx, dy);
        if (generation != _generation) break;
        if (!sent) {
          _cancel();
          onCaptureLost();
          break;
        }
      }
    } finally {
      if (generation == _generation) {
        _flushing = false;
        _schedule();
      }
    }
  }
}
