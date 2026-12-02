import 'package:flutter/material.dart';
import 'package:window_manager/window_manager.dart';

import '../api.dart';
import '../theme.dart';
import '../util/update_steps.dart';
import 'term_widgets.dart';

/// Optional in-app updater dialog. Walks the backend's download → verify →
/// install state machine, showing a progress bar, and quits the app once the
/// new build has been handed off (so its window can come up in our place).
class UpdateDialog extends StatefulWidget {
  final ApiClient api;
  final UpdateInfo info;
  const UpdateDialog({super.key, required this.api, required this.info});

  @override
  State<UpdateDialog> createState() => UpdateDialogState();
}

class UpdateDialogState extends State<UpdateDialog> {
  bool _busy = false; // installer launch in flight
  String? _error;

  Future<void> _install() async {
    setState(() {
      _busy = true;
      _error = null;
    });
    bool ok = false;
    try {
      ok = await widget.api.applyUpdate();
    } catch (_) {
      ok = false;
    }
    if (!mounted) return;
    if (ok) {
      // The OS installer wizard is now open; quit so it can replace the app.
      await Future<void>.delayed(const Duration(milliseconds: 700));
      await windowManager.destroy();
    } else {
      setState(() {
        _busy = false;
        _error =
            "Couldn't start the update. Check your internet and try again, or "
            'download the latest version from the website.';
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final u = widget.info;
    return TermDialog(
      width: 460,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          termTitle('> UPDATE AVAILABLE  v${u.latest}'),
          const SizedBox(height: AppSpace.sm),
          Container(height: 1, color: PxColors.frameInset),
          const SizedBox(height: AppSpace.md),
          Text(
            _busy
                ? '> installing…\n> ${updateSteps().skip(1).join('\n> ')}'
                : '> current:   v${u.current}\n> available: v${u.latest}\n\n'
                      '> how to update:\n> ${updateSteps().join('\n> ')}',
            style: const TextStyle(
              fontFamily: PxFont.body,
              fontSize: 13,
              height: 1.5,
              color: PxColors.textMuted,
            ),
          ),
          if (_error != null) ...[
            const SizedBox(height: AppSpace.sm),
            Text(
              '> error: ${_error!}',
              style: const TextStyle(
                fontFamily: PxFont.body,
                fontSize: 12,
                color: PxColors.warning,
              ),
            ),
          ],
          const SizedBox(height: AppSpace.lg),
          Row(
            mainAxisAlignment: MainAxisAlignment.end,
            children: [
              if (!_busy) ...[
                TermButton(
                  label: 'LATER',
                  onPressed: () => Navigator.of(context).pop(),
                ),
                const SizedBox(width: AppSpace.lg),
              ],
              SizedBox(
                width: 170,
                child: PixelButton(
                  label: 'Install',
                  onPressed: _busy ? null : _install,
                  child: _busy
                      ? Row(
                          mainAxisAlignment: MainAxisAlignment.center,
                          children: [
                            const SizedBox(
                              width: 15,
                              height: 15,
                              child: CircularProgressIndicator(
                                strokeWidth: 2,
                                color: PxColors.successBright,
                              ),
                            ),
                            const SizedBox(width: AppSpace.sm),
                            Text(
                              'INSTALLING',
                              style: TextStyle(
                                fontFamily: PxFont.hero,
                                fontWeight: FontWeight.w700,
                                fontSize: 13,
                                letterSpacing: 1,
                                color: PxColors.successBright,
                              ),
                            ),
                          ],
                        )
                      : null,
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }
}
