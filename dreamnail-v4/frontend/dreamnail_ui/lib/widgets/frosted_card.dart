import 'package:flutter/material.dart';

import '../theme.dart';

/// Translucent glass panel (faint top-lit white fill + hairline border).
///
/// No live BackdropFilter blur: the sky behind it is a soft gradient, so a blur
/// looked the same but cost a full-panel blur pass on every animation frame
/// (+~20 MB and most of the GPU time on weak / software graphics).
class FrostedCard extends StatelessWidget {
  final Widget child;
  final EdgeInsetsGeometry padding;
  final double radius;
  const FrostedCard({
    super.key,
    required this.child,
    this.padding = const EdgeInsets.all(AppSpace.lg),
    this.radius = AppRadius.md,
  });

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: padding,
      decoration: BoxDecoration(
        // top-lit glass: a touch brighter at the top edge, fading down.
        gradient: const LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: [Color(0x1FFFFFFF), Color(0x0FFFFFFF)],
        ),
        borderRadius: BorderRadius.circular(radius),
        border: Border.all(color: Colors.white.withValues(alpha: 0.14)),
      ),
      child: child,
    );
  }
}
