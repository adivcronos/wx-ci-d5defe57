import 'dart:async';

import 'package:flutter/material.dart';

import '../theme.dart';

/// Small terminal-skin building blocks shared by the VPN screen and its dialogs.

/// The standard terminal dialog: dark surface, 1px frame, soft CRT glow,
/// [width] wide, content padded. Wrap the page's dialogs in this instead of
/// re-building the same Dialog → Container chain each time.
class TermDialog extends StatelessWidget {
  final double width;
  final Widget child;
  final Color glow;
  final double glowAlpha;
  final double? maxHeight;
  const TermDialog({
    super.key,
    required this.width,
    required this.child,
    this.glow = PxColors.frame,
    this.glowAlpha = 0.14,
    this.maxHeight,
  });

  @override
  Widget build(BuildContext context) => pixelTypography(
    context,
    child: Dialog(
      backgroundColor: PxColors.surface,
      surfaceTintColor: Colors.transparent,
      elevation: 0,
      insetPadding: const EdgeInsets.all(28),
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(PxRadius.sm),
        side: const BorderSide(color: PxColors.frame, width: 1),
      ),
      child: Container(
        width: width,
        constraints: maxHeight == null
            ? null
            : BoxConstraints(maxHeight: maxHeight!),
        padding: const EdgeInsets.all(AppSpace.lg),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(PxRadius.sm),
          boxShadow: crtGlow(glow, alpha: glowAlpha, blur: 18),
        ),
        child: child,
      ),
    ),
  );
}

/// A dialog's "> TITLE" heading in the hero font with a soft glow.
Widget termTitle(
  String text, {
  Color color = PxColors.accent,
  double glow = 0.3,
}) => Text(
  text,
  style: TextStyle(
    fontFamily: PxFont.hero,
    fontWeight: FontWeight.w700,
    fontSize: 15,
    letterSpacing: 1.5,
    color: color,
    shadows: glowText(color, alpha: glow),
  ),
);

/// A tinted, bordered alert box (icon + message) used for the in-page warnings.
/// [below] adds extra content under the message row (e.g. help links).
Widget alertBox({
  required Color color,
  required IconData icon,
  required String text,
  bool fullWidth = false,
  Widget Function(Widget row)? wrap,
}) {
  final row = Row(
    mainAxisSize: fullWidth ? MainAxisSize.max : MainAxisSize.min,
    children: [
      Icon(icon, color: color, size: 18),
      const SizedBox(width: AppSpace.sm),
      Flexible(
        fit: fullWidth ? FlexFit.tight : FlexFit.loose,
        child: Text(text, style: TextStyle(color: color, fontSize: 13)),
      ),
    ],
  );
  return Container(
    width: fullWidth ? double.infinity : null,
    padding: const EdgeInsets.symmetric(
      horizontal: AppSpace.md,
      vertical: AppSpace.sm,
    ),
    decoration: BoxDecoration(
      color: color.withValues(alpha: 0.14),
      borderRadius: BorderRadius.circular(PxRadius.sm),
      border: Border.all(color: color.withValues(alpha: 0.4)),
    ),
    child: wrap == null ? row : wrap(row),
  );
}

/// A terminal-style text button ("[← BACK]") that dims when idle and glows
/// bright green on hover — used for the VPN top bar commands.
class TermButton extends StatefulWidget {
  final String label;
  final VoidCallback onPressed;
  const TermButton({super.key, required this.label, required this.onPressed});
  @override
  State<TermButton> createState() => TermButtonState();
}

class TermButtonState extends State<TermButton> {
  bool _hover = false;
  @override
  Widget build(BuildContext context) {
    final c = _hover ? PxColors.accentGlow : PxColors.textMuted;
    return MouseRegion(
      cursor: SystemMouseCursors.click,
      onEnter: (_) => setState(() => _hover = true),
      onExit: (_) => setState(() => _hover = false),
      child: GestureDetector(
        onTap: widget.onPressed,
        behavior: HitTestBehavior.opaque,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 4),
          child: Text(
            '[${widget.label}]',
            style: TextStyle(
              fontFamily: PxFont.body,
              fontWeight: FontWeight.w700,
              fontSize: 13,
              letterSpacing: 1,
              color: c,
              shadows: _hover ? glowText(PxColors.accent, alpha: 0.6) : null,
            ),
          ),
        ),
      ),
    );
  }
}

/// Cycling "...", ".", "..", "..." dots for the CONNECTING line.
class CyclingDots extends StatefulWidget {
  final Color color;
  const CyclingDots({super.key, required this.color});
  @override
  State<CyclingDots> createState() => CyclingDotsState();
}

class CyclingDotsState extends State<CyclingDots> {
  Timer? _t;
  int _n = 0;
  @override
  void initState() {
    super.initState();
    _t = Timer.periodic(const Duration(milliseconds: 400), (_) {
      if (mounted) setState(() => _n = (_n + 1) % 4);
    });
  }

  @override
  void dispose() {
    _t?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => SizedBox(
    // Fixed width + padded to a constant 3 chars + no wrap, so the dots never
    // reflow the line (which used to bump the whole screen down on the 3rd dot).
    width: 38,
    child: Text(
      ('.' * _n).padRight(3),
      maxLines: 1,
      softWrap: false,
      overflow: TextOverflow.visible,
      style: TextStyle(
        fontFamily: PxFont.body,
        fontWeight: FontWeight.w700,
        fontSize: 16,
        letterSpacing: 1,
        color: widget.color,
        shadows: glowText(widget.color, alpha: 0.4),
      ),
    ),
  );
}
