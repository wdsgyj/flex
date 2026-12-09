import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  testWidgets('acceptance status screen', (tester) async {
    await tester.pumpWidget(
      const MaterialApp(home: Text('Flex bootstrap acceptance')),
    );
    expect(find.text('Flex bootstrap acceptance'), findsOneWidget);
  });
}
