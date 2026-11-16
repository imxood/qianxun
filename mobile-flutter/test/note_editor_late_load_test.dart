import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:qianxun_mobile/app/theme/qx_theme.dart';
import 'package:qianxun_mobile/data/notes/notes_store.dart';
import 'package:qianxun_mobile/features/notes/application/notes_controller.dart';
import 'package:qianxun_mobile/features/notes/presentation/note_editor_page.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// B0 边界 bug：initState 时 entry 未就绪（冷启动深链直达编辑页），
/// 修复前 _loaded=false 导致后续输入被 _onChanged 静默丢弃。
///
/// 用门控 store 精确复现「页面先渲染、数据后到」的时序。
class _GatedStore extends NotesStore {
  _GatedStore(super.prefs) : super.withPrefs();

  final gate = Completer<void>();

  @override
  Future<void> load() async {
    await gate.future;
    await super.load();
  }
}

void main() {
  // B2 凭据进 Keystore 后,serverStore.load 走 flutter_secure_storage 通道。
  // testWidgets 的 FakeAsync 不泵真实事件循环,未 mock 的通道 future 永不
  // 完成(await ready 会死锁)。装内存平台实现,microtask 完成,与真机等价。
  FlutterSecureStorage.setMockInitialValues({});

  NoteEntry seedEntry() => const NoteEntry(
        id: 'n1',
        title: '晚到',
        tags: [],
        body: '原文',
        rev: 1,
        deleted: false,
        updatedAt: 1700000000000,
        mtimeMs: 1700000000000,
      );

  Future<SharedPreferences> seedPrefs() async {
    SharedPreferences.setMockInitialValues({
      'qx.notes.v1': jsonEncode({
        'v': 1,
        'cursor': 0,
        'notes': {'n1': seedEntry().toJson()},
        'outbox': [],
      }),
    });
    return SharedPreferences.getInstance();
  }

  testWidgets('entry 晚就绪：先转圈等待，就绪后补装载且编辑能保存',
      (tester) async {
    final store = _GatedStore(await seedPrefs());
    await tester.pumpWidget(ProviderScope(
      overrides: [notesStoreProvider.overrideWithValue(store)],
      child: MaterialApp(
        theme: QxTheme.dark(),
        // 深链直达：编辑页是根路由，canPop=false，不能一删了之。
        home: const NoteEditorPage(noteId: 'n1'),
      ),
    ));

    // 未就绪时给加载反馈，而不是空白页静默吞输入。
    expect(find.byType(CircularProgressIndicator), findsOneWidget);
    expect(find.byType(TextField), findsNothing);

    final container = ProviderScope.containerOf(
      tester.element(find.byType(NoteEditorPage)),
    );
    store.gate.complete();
    await container.read(notesControllerProvider.notifier).ready;
    await tester.pump(); // entry 出现 → 补装载 postFrame
    await tester.pump();

    final fields =
        tester.widgetList<TextField>(find.byType(TextField)).toList();
    expect(fields, hasLength(2));
    expect(fields[0].controller!.text, '晚到');
    expect(fields[1].controller!.text, '原文');

    // 补装载后输入必须真正落库（修复前在这里被静默丢弃）。
    await tester.enterText(find.byType(TextField).last, '改过的正文');
    await tester.pump(const Duration(milliseconds: 1600)); // idle 1.5s 防抖
    final saved = store.entry('n1')!;
    expect(saved.body, '改过的正文');
    expect(saved.dirty, isTrue);
  });

  testWidgets('entry 已就绪：直接装载，不出现加载态', (tester) async {
    final store = NotesStore.withPrefs(await seedPrefs());
    await store.load();
    await tester.pumpWidget(ProviderScope(
      overrides: [notesStoreProvider.overrideWithValue(store)],
      child: MaterialApp(
        theme: QxTheme.dark(),
        home: const NoteEditorPage(noteId: 'n1'),
      ),
    ));
    await tester.pump();

    expect(find.byType(CircularProgressIndicator), findsNothing);
    final fields =
        tester.widgetList<TextField>(find.byType(TextField)).toList();
    expect(fields[0].controller!.text, '晚到');
    expect(fields[1].controller!.text, '原文');
  });
}