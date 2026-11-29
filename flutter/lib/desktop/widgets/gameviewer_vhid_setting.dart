import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';

const kGameViewerVhidOption = 'enable-gameviewer-vhid';

Future<bool> confirmGameViewerVhid(BuildContext context) async {
  return await showDialog<bool>(
        context: context,
        builder: (dialogContext) => AlertDialog(
          title: Text(translate('Prefer GameViewer VHID for game mouse')),
          content: Text(translate('gameviewer-vhid-risk-tip')),
          actions: [
            TextButton(
              onPressed: () => Navigator.of(dialogContext).pop(false),
              child: Text(translate('Cancel')),
            ),
            TextButton(
              onPressed: () => Navigator.of(dialogContext).pop(true),
              child: Text(translate('Accept')),
            ),
          ],
        ),
      ) ??
      false;
}
