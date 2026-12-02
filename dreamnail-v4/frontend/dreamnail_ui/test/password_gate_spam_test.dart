import 'dart:async';

import 'package:dreamnail_ui/api.dart';
import 'package:dreamnail_ui/config.dart';
import 'package:dreamnail_ui/screens/password_gate.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';

/// An engine that is stuck (a long connect/download holds its actor): unlock
/// never answers. The gate must still reach the VPN screen.
class _StuckApi implements ApiClient {
  int unlockCalls = 0;
  @override
  Future<bool> unlock(String password) {
    unlockCalls++;
    return Completer<bool>().future;
  }

  @override
  dynamic noSuchMethod(Invocation i) => super.noSuchMethod(i);
}

void main() {
  testWidgets('spamming Enter with a stuck engine still opens the VPN screen once',
      (tester) async {
    // The bottom stats marquee deliberately runs past the edge (it scrolls);
    // that layout notice isn't what this test is about.
    final prev = FlutterError.onError;
    FlutterError.onError = (d) {
      if (d.exceptionAsString().contains('overflowed')) return;
      prev?.call(d);
    };
    addTearDown(() => FlutterError.onError = prev);
    final api = _StuckApi();
    var opened = 0;
    await tester.pumpWidget(Provider<ApiClient>.value(
      value: api,
      child: MaterialApp(
        home: PasswordGate(onUnlocked: () => opened++, onBack: () {}),
      ),
    ));
    await tester.pump(const Duration(milliseconds: 100));
    await tester.enterText(find.byType(TextField), AppConfig.launchPassword);
    for (var i = 0; i < 25; i++) {
      await tester.testTextInput.receiveAction(TextInputAction.done);
      await tester.pump(const Duration(milliseconds: 20));
    }
    // 1.5s capped wait + 0.52s wipe, with margin.
    await tester.pump(const Duration(milliseconds: 1600));
    await tester.pump(const Duration(milliseconds: 600));
    await tester.pump(const Duration(milliseconds: 600));
    expect(opened, 1, reason: 'VPN screen must open exactly once');
    expect(api.unlockCalls, 1, reason: 'spam must not queue extra unlocks');
  });
}
