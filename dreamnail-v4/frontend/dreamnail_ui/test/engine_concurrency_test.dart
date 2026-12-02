// Two slow engine calls at once must both work. On 7.0.0/7.0.1 the second one
// threw "object is unsendable" (the isolate closure captured the Engine, whose
// in-flight map holds Futures) — the field log showed the update check dying
// that way.
//
// Needs the real engine library AND a throw-away data folder, both from the
// environment (a test can't set its own process environment):
//
//   DN_LIB=<repo>/dreamnail-v4/target/release/libdreamnail_ffi.so \
//   DREAMNAIL_DATA_DIR=$(mktemp -d) DREAMNAIL_NO_OTA=1 \
//   flutter test test/engine_concurrency_test.dart
//
// Skipped unless all three are set. NEVER run it against the real data folder: an
// engine started there can take a running VPN's session for a crashed one and
// shut it down (that happened on 2026-11-27).
import 'dart:io';

import 'package:dreamnail_ui/engine.dart';
import 'package:flutter_test/flutter_test.dart';

String? _skipReason() {
  final lib = Platform.environment['DN_LIB'] ?? '';
  if (lib.isEmpty || !File(lib).existsSync()) return 'DN_LIB not set to a built engine library';
  final dir = Platform.environment['DREAMNAIL_DATA_DIR'] ?? '';
  if (dir.isEmpty) return 'DREAMNAIL_DATA_DIR not set (refusing to use the real data folder)';
  final real = Platform.isWindows
      ? '${Platform.environment['APPDATA'] ?? ''}\\Dreamnail'
      : '${Platform.environment['HOME'] ?? ''}/.dreamnail';
  String norm(String p) => Directory(p).absolute.path.replaceAll(RegExp(r'[/\\]+$'), '');
  if (norm(dir) == norm(real)) return 'DREAMNAIL_DATA_DIR points at the real data folder';
  if ((Platform.environment['DREAMNAIL_NO_OTA'] ?? '').isEmpty) {
    return 'DREAMNAIL_NO_OTA not set (a test engine must never self-update)';
  }
  return null;
}

void main() {
  final skip = _skipReason();
  test('slow engine calls can overlap', () async {
    final engine = Engine.openAt(Platform.environment['DN_LIB']!);
    // Different calls (identical ones share one request), started together so
    // each later one is created while earlier ones are still in flight.
    final results = await Future.wait([
      engine.requestAsync('settings', const {}),
      engine.requestAsync('status', const {}),
      engine.requestAsync('proxy_status', const {}),
      engine.requestAsync('health', const {}),
    ]);
    expect(results.length, 4);
    expect(results[1].containsKey('connected'), isTrue, reason: 'status answered');
    expect(results[3]['ok'], isTrue, reason: 'health answered');
    // And again once the first batch has drained.
    final again = await Future.wait([
      engine.requestAsync('status', const {}),
      engine.requestAsync('health', const {}),
    ]);
    expect(again.length, 2);
  }, skip: skip ?? false);
}
