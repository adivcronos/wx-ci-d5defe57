import 'package:flutter/material.dart';

import '../api.dart';
import '../theme.dart';
import 'term_widgets.dart';

/// The DIAG dialog body: runs the engine's leak test on open (a few seconds of
/// real network probes, off the UI isolate) and prints one line per check.
class LeakTestPanel extends StatefulWidget {
  final ApiClient api;
  const LeakTestPanel({super.key, required this.api});
  @override
  State<LeakTestPanel> createState() => LeakTestPanelState();
}

class LeakTestPanelState extends State<LeakTestPanel> {
  bool _running = false;
  bool _failed = false;
  bool _connected = false;
  List<Map<String, dynamic>> _checks = const [];

  @override
  void initState() {
    super.initState();
    _run();
  }

  Future<void> _run() async {
    setState(() {
      _running = true;
      _failed = false;
    });
    try {
      final r = await widget.api.leakTest();
      if (!mounted) return;
      setState(() {
        _connected = r['connected'] == true;
        _checks = ((r['checks'] as List?) ?? const [])
            .whereType<Map>()
            .map((m) => Map<String, dynamic>.from(m))
            .toList();
        _running = false;
      });
    } catch (_) {
      if (mounted) {
        setState(() {
          _running = false;
          _failed = true;
        });
      }
    }
  }

  static (String, Color) _tag(String level) => switch (level) {
    'pass' => ('PASS', PxColors.success),
    'warn' => ('WARN', PxColors.warning),
    'fail' => ('FAIL', PxColors.danger),
    'info' => ('INFO', PxColors.textMuted),
    _ => (' -- ', PxColors.mutedDeep),
  };

  (String, Color) get _verdict {
    final fails = _checks.where((c) => c['level'] == 'fail').length;
    final warns = _checks.where((c) => c['level'] == 'warn').length;
    if (fails > 0) {
      return (
        'LEAK FOUND — $fails problem${fails == 1 ? '' : 's'}',
        PxColors.danger,
      );
    }
    if (warns > 0) {
      return (
        '$warns WARNING${warns == 1 ? '' : 'S'} — see below',
        PxColors.warning,
      );
    }
    if (!_connected) {
      return (
        'NOT CONNECTED — connect to test your protection',
        PxColors.textMuted,
      );
    }
    return ('ALL CLEAR — no leaks found', PxColors.success);
  }

  @override
  Widget build(BuildContext context) {
    const body = TextStyle(fontFamily: PxFont.body, fontSize: 12, height: 1.4);
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        termTitle('> LEAK TEST'),
        const SizedBox(height: AppSpace.sm),
        Container(height: 1, color: PxColors.frameInset),
        const SizedBox(height: AppSpace.md),
        if (_running)
          Row(
            children: [
              Text(
                '> probing tunnel, DNS, IPv6',
                style: body.copyWith(fontSize: 14, color: PxColors.textPrimary),
              ),
              const SizedBox(width: 6),
              const BlinkingCursor(color: PxColors.accent, fontSize: 14),
            ],
          )
        else if (_failed)
          Text(
            "> couldn't run the test — the app isn't responding. try again.",
            style: body.copyWith(color: PxColors.warning),
          )
        else ...[
          Builder(
            builder: (_) {
              final (text, color) = _verdict;
              return Text(
                '> $text',
                style: TextStyle(
                  fontFamily: PxFont.hero,
                  fontWeight: FontWeight.w700,
                  fontSize: 14,
                  letterSpacing: 1,
                  color: color,
                  shadows: glowText(color, alpha: 0.45),
                ),
              );
            },
          ),
          const SizedBox(height: AppSpace.md),
          Flexible(
            child: SingleChildScrollView(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  for (final c in _checks)
                    Padding(
                      padding: const EdgeInsets.only(bottom: AppSpace.md),
                      child: Builder(
                        builder: (_) {
                          final (tag, color) = _tag('${c['level']}');
                          return Row(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              Text(
                                '[$tag]',
                                style: body.copyWith(
                                  fontWeight: FontWeight.w700,
                                  fontSize: 13,
                                  color: color,
                                ),
                              ),
                              const SizedBox(width: 10),
                              Expanded(
                                child: Column(
                                  crossAxisAlignment: CrossAxisAlignment.start,
                                  children: [
                                    Text(
                                      '${c['title']}',
                                      style: body.copyWith(
                                        fontSize: 13,
                                        color: PxColors.textPrimary,
                                      ),
                                    ),
                                    const SizedBox(height: 2),
                                    Text(
                                      '${c['detail']}',
                                      style: body.copyWith(
                                        color: PxColors.mutedDeep,
                                      ),
                                    ),
                                  ],
                                ),
                              ),
                            ],
                          );
                        },
                      ),
                    ),
                ],
              ),
            ),
          ),
        ],
        const SizedBox(height: AppSpace.sm),
        Row(
          mainAxisAlignment: MainAxisAlignment.end,
          children: [
            if (!_running) TermButton(label: 'RUN AGAIN', onPressed: _run),
            const SizedBox(width: AppSpace.sm),
            TermButton(
              label: 'CLOSE',
              onPressed: () => Navigator.of(context).pop(),
            ),
          ],
        ),
      ],
    );
  }
}
