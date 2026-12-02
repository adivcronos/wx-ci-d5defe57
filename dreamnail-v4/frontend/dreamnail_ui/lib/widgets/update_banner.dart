import 'package:flutter/material.dart';

import '../models/weather.dart';
import '../theme.dart';
import '../util/update_steps.dart';

/// The operator-required update banner (server min_version > this build).
///
/// Two faces:
///  * [ConnStatus.updateAuto] — the update is installing itself (the operator's
///    auto-update directive / silent OTA, on an install that can apply it with
///    nothing from the customer). A calm "updating by itself" line, NO link:
///    7.0.0 told every customer to copy a download link here while the update
///    was already on its way, so people went and reinstalled for nothing.
///  * otherwise (nothing will fetch it, this install can't apply it silently, or
///    an attempt failed) — the firmer prompt with this computer's install step
///    and tap-to-copy download link.
class ForceUpdateBanner extends StatelessWidget {
  final ConnStatus status;
  final void Function(String url) onCopyLink;
  const ForceUpdateBanner({
    super.key,
    required this.status,
    required this.onCopyLink,
  });

  @override
  Widget build(BuildContext context) {
    final s = status;
    if (s.updateAuto) {
      return Material(
        color: PxColors.accent.withValues(alpha: 0.12),
        child: const Padding(
          padding: EdgeInsets.symmetric(vertical: 8, horizontal: 16),
          child: Row(
            children: [
              Icon(Icons.downloading, color: PxColors.textPrimary, size: 16),
              SizedBox(width: 8),
              Expanded(
                child: Text(
                  '> updating by itself — nothing to do. the app restarts '
                  'when the vpn is off.',
                  style: TextStyle(
                    fontFamily: PxFont.body,
                    color: PxColors.textPrimary,
                    fontSize: 12.5,
                  ),
                ),
              ),
            ],
          ),
        ),
      );
    }
    // Always end with THIS computer's install step (Mac: drag + Replace,
    // Windows: click Yes, Linux: password/Install) unless the operator's
    // message already spells the steps out.
    final base = s.updateMessage.isNotEmpty
        ? s.updateMessage
        : 'A newer version is required — please update to keep connecting.';
    // The server's all-OS message ("Mac: … Linux: … Windows: …") is for old
    // builds that can't tell which OS they're on; this build shows only its own.
    final allOs = base.contains('Mac:') && base.contains('Windows:');
    final steps = allOs
        ? 'A new version of Weather is ready. ${updateStepShort()}'
        : '$base ${updateStepShort()}';
    // Why the automatic update didn't do it, in plain words, ahead of the steps.
    final msg = s.updateProblem.isNotEmpty
        ? 'Update problem: ${s.updateProblem}.\n$steps'
        : steps;
    return Material(
      color: PxColors.warning.withValues(alpha: 0.15),
      child: InkWell(
        onTap: s.updateUrl.isEmpty ? null : () => onCopyLink(s.updateUrl),
        child: Padding(
          padding: const EdgeInsets.symmetric(vertical: 8, horizontal: 16),
          child: Row(
            children: [
              const Icon(Icons.system_update_alt, color: PxColors.warning, size: 16),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  msg,
                  style: const TextStyle(color: PxColors.warning, fontSize: 12.5),
                ),
              ),
              if (s.updateUrl.isNotEmpty)
                const Text(
                  'Copy link',
                  style: TextStyle(
                    color: PxColors.warning,
                    fontWeight: FontWeight.bold,
                    fontSize: 12.5,
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }
}

/// Shown while an update downloads and then installs itself (often the moment
/// the app opens). A progress bar for the download, a moving bar while it
/// installs, and a clear heads-up that the app closes and reopens by itself —
/// nothing to do, nothing went wrong. A Connect pressed meanwhile is simply
/// held off until the app reopens.
class UpdatingBanner extends StatelessWidget {
  final String version;
  /// True while downloading; false once it's installing.
  final bool downloading;
  /// Download progress 0..1, or null when unknown (bar then just moves).
  final double? progress;
  const UpdatingBanner({
    super.key,
    required this.version,
    this.downloading = false,
    this.progress,
  });

  @override
  Widget build(BuildContext context) {
    final v = version.startsWith('v') ? version : 'v$version';
    final pct = progress == null ? '' : ' ${(progress! * 100).clamp(0, 100).round()}%';
    final line = downloading
        ? '> downloading update $v$pct'
        : '> installing update $v';
    return Material(
      color: PxColors.accent.withValues(alpha: 0.12),
      child: Padding(
        padding: const EdgeInsets.fromLTRB(16, 8, 16, 10),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                const Icon(Icons.downloading, color: PxColors.textPrimary, size: 16),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    line,
                    style: const TextStyle(
                      fontFamily: PxFont.body,
                      color: PxColors.textPrimary,
                      fontSize: 12.5,
                    ),
                  ),
                ),
              ],
            ),
            const SizedBox(height: 6),
            ClipRRect(
              borderRadius: BorderRadius.circular(3),
              child: TweenAnimationBuilder<double>(
                // Eased, so the bar glides between the once-a-second updates.
                tween: Tween(end: downloading ? (progress ?? 0) : 1),
                duration: const Duration(milliseconds: 900),
                curve: Curves.easeOutCubic,
                builder: (_, value, _) => LinearProgressIndicator(
                  minHeight: 5,
                  // Unknown size, or installing: a moving bar instead of a fill.
                  value: (downloading && progress != null) ? value : null,
                  backgroundColor: PxColors.textPrimary.withValues(alpha: 0.12),
                  color: PxColors.accent,
                ),
              ),
            ),
            const SizedBox(height: 6),
            const Text(
              '⚠ when it\'s done the app will close and reopen by itself — '
              'the vpn comes back on if it was on.',
              style: TextStyle(color: PxColors.warning, fontSize: 11.5),
            ),
          ],
        ),
      ),
    );
  }
}
