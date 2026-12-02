import 'dart:math' as math;

import 'package:flutter/material.dart';

import '../theme.dart';
import '../util/format.dart';

/// A playful paper sticky-note that shows data usage against the plan cap: a
/// usage bar (green → amber → red), the figures, and a clear "limit reached"
/// state. It gently sways; when the cap is hit it switches to an urgent red
/// nudge so the customer actually notices before they get cut off.
class DataStickyNote extends StatefulWidget {
  final int usedBytes;
  final int limitBytes;
  const DataStickyNote({
    super.key,
    required this.usedBytes,
    required this.limitBytes,
  });

  @override
  State<DataStickyNote> createState() => DataStickyNoteState();
}

class DataStickyNoteState extends State<DataStickyNote>
    with SingleTickerProviderStateMixin {
  late final AnimationController _sway;

  // Sticky-note paper + ink (deliberately light "physical note" colours that
  // pop against the dark CRT backdrop).
  static const _paper = Color(0xFFF4E27A);
  static const _paperWarn = Color(0xFFF2C14E);
  static const _paperOver = Color(0xFFEBA39A);
  static const _ink = Color(0xFF2A2410);
  static const _green = Color(0xFF2E9E5B);
  static const _amber = Color(0xFFB9770E);

  @override
  void initState() {
    super.initState();
    _sway = AnimationController(
      vsync: this,
      duration: const Duration(seconds: 4),
    )..repeat(reverse: true);
  }

  @override
  void dispose() {
    _sway.dispose();
    super.dispose();
  }

  double get _fraction {
    if (widget.limitBytes <= 0) return 0;
    final f = widget.usedBytes / widget.limitBytes;
    return f.isNaN ? 0 : f.clamp(0.0, 1.0);
  }

  @override
  Widget build(BuildContext context) {
    final frac = _fraction;
    final reached = widget.usedBytes >= widget.limitBytes;
    final near = frac >= 0.9;
    const red = Color(0xFFB53020);
    final fillColor = reached || near ? red : (frac >= 0.75 ? _amber : _green);
    final paper = reached ? _paperOver : (near ? _paperWarn : _paper);
    final int remaining = (widget.limitBytes - widget.usedBytes)
        .clamp(0, widget.limitBytes)
        .toInt();

    return AnimatedBuilder(
      animation: _sway,
      builder: (context, child) {
        // Gentle idle sway; a slightly stronger, faster rock once the cap is hit
        // so the note visibly "nags".
        final t = _sway.value * 2 * math.pi;
        final angle = reached ? math.sin(t * 2) * 0.035 : math.sin(t) * 0.016;
        return Transform.rotate(angle: angle, child: child);
      },
      child: Stack(
        clipBehavior: Clip.none,
        children: [
          Container(
            width: double.infinity,
            padding: const EdgeInsets.fromLTRB(16, 18, 16, 14),
            decoration: BoxDecoration(
              color: paper,
              borderRadius: BorderRadius.circular(3),
              border: reached
                  ? Border.all(color: red, width: 2)
                  : Border.all(color: Colors.black.withValues(alpha: 0.08)),
              boxShadow: [
                BoxShadow(
                  color: Colors.black.withValues(alpha: 0.45),
                  blurRadius: 14,
                  offset: const Offset(3, 6),
                ),
                if (reached)
                  BoxShadow(
                    color: red.withValues(alpha: 0.35),
                    blurRadius: 18,
                    spreadRadius: 1,
                  ),
              ],
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Row(
                  mainAxisAlignment: MainAxisAlignment.spaceBetween,
                  children: [
                    Text(
                      'DATA PLAN',
                      style: TextStyle(
                        fontFamily: PxFont.body,
                        fontWeight: FontWeight.w700,
                        fontSize: 12,
                        letterSpacing: 2,
                        color: _ink.withValues(alpha: 0.7),
                      ),
                    ),
                    Text(
                      '${(frac * 100).round()}%',
                      style: TextStyle(
                        fontFamily: PxFont.body,
                        fontWeight: FontWeight.w700,
                        fontSize: 13,
                        color: reached || near ? red : _ink,
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 6),
                Text(
                  '${formatBytes(widget.usedBytes)} / ${formatBytes(widget.limitBytes)}',
                  style: const TextStyle(
                    fontFamily: PxFont.body,
                    fontWeight: FontWeight.w700,
                    fontSize: 20,
                    color: _ink,
                  ),
                ),
                const SizedBox(height: 8),
                // Usage bar.
                ClipRRect(
                  borderRadius: BorderRadius.circular(4),
                  child: Container(
                    height: 9,
                    color: Colors.black.withValues(alpha: 0.14),
                    child: Align(
                      alignment: Alignment.centerLeft,
                      child: FractionallySizedBox(
                        widthFactor: frac == 0 ? 0.02 : frac,
                        child: Container(color: fillColor),
                      ),
                    ),
                  ),
                ),
                const SizedBox(height: 8),
                Text(
                  reached
                      ? '⚠ LIMIT REACHED — you may be cut off until it resets.'
                      : near
                      ? 'Heads up — only ${formatBytes(remaining)} left.'
                      : '${formatBytes(remaining)} left this cycle.',
                  style: TextStyle(
                    fontFamily: PxFont.body,
                    fontWeight: reached ? FontWeight.w700 : FontWeight.w500,
                    fontSize: 12,
                    height: 1.3,
                    color: reached || near ? red : _ink.withValues(alpha: 0.75),
                  ),
                ),
              ],
            ),
          ),
          // A strip of "tape" across the top to sell the sticky-note look.
          Positioned(
            top: -7,
            left: 0,
            right: 0,
            child: Center(
              child: Transform.rotate(
                angle: -0.05,
                child: Container(
                  width: 74,
                  height: 16,
                  color: Colors.white.withValues(alpha: 0.28),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }
}
