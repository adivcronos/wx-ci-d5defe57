import 'package:dreamnail_ui/models/weather.dart';
import 'package:dreamnail_ui/widgets/update_banner.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

/// The engine's status JSON as a customer saw it after the 7.0.0 deploy: the
/// operator raised min_version for everyone with auto_update on, so the update
/// was already installing itself — yet the banner said "Copy link".
Map<String, dynamic> _status({required bool auto}) => {
      'connected': true,
      'update_required': true,
      'update_auto': auto,
      'update_url': 'https://66.226.144.136/',
      'update_message': 'A new version of Weather is ready. Mac: in the window '
          'that opens, drag Weather onto Applications and choose Replace. '
          'Linux: click Install. Windows: click Yes.',
    };

Future<List<String>> _pump(WidgetTester tester, Map<String, dynamic> json) async {
  final copied = <String>[];
  await tester.pumpWidget(MaterialApp(
    home: Scaffold(
      body: ForceUpdateBanner(
        status: ConnStatus.fromJson(json),
        onCopyLink: copied.add,
      ),
    ),
  ));
  return copied;
}

void main() {
  test('status JSON carries update_auto', () {
    expect(ConnStatus.fromJson(_status(auto: true)).updateAuto, isTrue);
    expect(ConnStatus.fromJson(_status(auto: false)).updateAuto, isFalse);
    // Older engines don't send it → treat as "needs the link".
    expect(ConnStatus.fromJson({'update_required': true}).updateAuto, isFalse);
  });

  test('status JSON carries update_installing', () {
    expect(ConnStatus.fromJson({'update_installing': '7.0.3'}).updateInstalling, '7.0.3');
    expect(ConnStatus.fromJson(const {}).updateInstalling, '');
  });

  testWidgets('a running install shows the calm updating line', (tester) async {
    await tester.pumpWidget(const MaterialApp(
      home: Scaffold(body: UpdatingBanner(version: '7.0.3')),
    ));
    expect(find.text('> installing update v7.0.3'), findsOneWidget);
    expect(find.text('Copy link'), findsNothing);
  });

  testWidgets('an update that installs itself shows NO download link',
      (tester) async {
    final copied = await _pump(tester, _status(auto: true));
    expect(find.text('Copy link'), findsNothing);
    expect(find.textContaining('updating by itself'), findsOneWidget);
    expect(find.textContaining('A new version of Weather is ready'), findsNothing);
    await tester.tap(find.byType(ForceUpdateBanner));
    expect(copied, isEmpty, reason: 'tapping must not hand out a link');
  });

  testWidgets('an update that needs the customer keeps the copy link',
      (tester) async {
    final copied = await _pump(tester, _status(auto: false));
    expect(find.text('Copy link'), findsOneWidget);
    expect(find.textContaining('updating by itself'), findsNothing);
    await tester.tap(find.text('Copy link'));
    expect(copied, ['https://66.226.144.136/']);
  });
}
