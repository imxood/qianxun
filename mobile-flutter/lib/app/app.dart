import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:go_router/go_router.dart';

import '../features/connections/application/connections_controller.dart';
import '../features/connections/presentation/connections_screen.dart';
import '../features/dsh/presentation/dsh_page.dart';
import '../features/logs/presentation/logs_screen.dart';
import '../features/notes/application/notes_controller.dart';
import '../features/notes/presentation/note_conflict_page.dart';
import '../features/notes/presentation/note_editor_page.dart';
import '../features/notes/presentation/note_trash_page.dart';
import '../features/notes/presentation/note_versions_page.dart';
import '../features/notes/presentation/notes_screen.dart';
import '../features/server/application/server_fleet_controller.dart';
import '../features/settings/presentation/settings_screen.dart';
import '../data/store/connection_store.dart';
import 'theme/qx_theme.dart';

final _rootNavigatorKey = GlobalKey<NavigatorState>();

/// 路由表（B2：底部导航四 tab + 深链直达）。
///
/// 方案 B：**根路由是设备列表**，不是会话列表。DSH 页面由 WebView 承载
/// （`/dsh/:id`），Flutter 侧不再画第二套会话列表。
///
/// 结构：
///   StatefulShellRoute（IndexedStack 保各 tab 状态）
///     /          连接（设备列表）
///       dsh            深链：最近用过的那台
///       dsh/:id        DSH 页面（全屏 push，盖住底部导航）
///     /notes     笔记
///       edit/:noteId   编辑（全屏）
///       trash          回收站（全屏）
///       conflicts      冲突列表（全屏）
///       conflict/:noteId 冲突合并（全屏）
///       versions/:id   版本历史（全屏，B4）
///     /logs      日志
///     /settings  设置
///   /pair        深链配对（全屏，自动提交）
///
/// [initialLocation] 供测试从任意 tab 冷启动。
GoRouter buildAppRouter({String initialLocation = '/'}) {
  return GoRouter(
    navigatorKey: _rootNavigatorKey,
    initialLocation: initialLocation,
    routes: [
      StatefulShellRoute.indexedStack(
        builder: (context, state, navigationShell) =>
            _AppShell(navigationShell: navigationShell),
        branches: [
          StatefulShellBranch(
            routes: [
              GoRoute(
                path: '/',
                builder: (context, state) => ConnectionsScreen(
                  onOpen: (conn) {
                    HapticFeedback.selectionClick();
                    final container =
                        ProviderScope.containerOf(context, listen: false);
                    container
                        .read(selectedConnectionIdProvider.notifier)
                        .state = conn.id;
                    // 服务器舰队条目不进 LAN 的 lastUsedAt 存储（它们不落盘）。
                    if (conn.source == ConnSource.lan) {
                      container
                          .read(connectionsControllerProvider.notifier)
                          .touch(conn.id);
                    }
                    // ⚠️ 必须用 `push` 而不是 `go`：`go` 替换整条路由栈，
                    // 从 DSH 页按返回就没有可 pop 的页，Android 直接杀进程。
                    context.push('/dsh/${Uri.encodeComponent(conn.id)}');
                  },
                ),
                // ⚠️ DSH 两条路由**必须嵌套在 `/` 之下**（2026-11-05 返回键
                // 修复，B2 底部导航重构后依然成立）。
                //
                // 之前它们是顶层路由：深链 `qianxun://app/dsh` 冷启动/恢复时，
                // GoRouter 的栈只有 [/dsh] 一层（`/` 不在栈底）->
                // `navigator.canPop()` = false -> decideBackAction 走 exit ->
                // **顶栏返回与系统返回双双失效**。
                //
                // 嵌套后，任何方式进入 DSH 页，栈都是 [/ -> /dsh/...]，
                // 返回自然弹回设备列表。parentNavigatorKey 只决定页面画在
                // 哪个 Navigator（根 = 全屏、盖住底部导航），不改变路由栈。
                routes: [
                  // deep link 入口：`qianxun://app/dsh` -> 最近用过那台电脑。
                  // 手机锁屏时 adb 仍能拉起这一页（远程验证的唯一路径），
                  // 以及桌面端做「在手机上打开这个会话」的链接。
                  GoRoute(
                    path: 'dsh',
                    parentNavigatorKey: _rootNavigatorKey,
                    builder: (context, state) => const _DshPickRoute(),
                  ),
                  GoRoute(
                    path: 'dsh/:connectionId',
                    parentNavigatorKey: _rootNavigatorKey,
                    builder: (context, state) => _DshRoute(
                        connectionId:
                            state.pathParameters['connectionId'] ?? ''),
                  ),
                ],
              ),
            ],
          ),
          StatefulShellBranch(
            routes: [
              // 笔记(R4)：列表 + 编辑/回收站/冲突。子页嵌套在列表下——
              // 与 DSH 同理，返回键弹回列表而不是退出 App。
              GoRoute(
                path: '/notes',
                builder: (context, state) => const NotesScreen(),
                routes: [
                  GoRoute(
                    path: 'edit/:noteId',
                    parentNavigatorKey: _rootNavigatorKey,
                    builder: (context, state) => NoteEditorPage(
                        noteId: state.pathParameters['noteId'] ?? ''),
                  ),
                  GoRoute(
                    path: 'trash',
                    parentNavigatorKey: _rootNavigatorKey,
                    builder: (context, state) => const NoteTrashPage(),
                  ),
                  GoRoute(
                    path: 'conflicts',
                    parentNavigatorKey: _rootNavigatorKey,
                    builder: (context, state) => const NoteConflictListPage(),
                  ),
                  GoRoute(
                    path: 'conflict/:noteId',
                    parentNavigatorKey: _rootNavigatorKey,
                    builder: (context, state) => NoteConflictMergePage(
                        noteId: state.pathParameters['noteId'] ?? ''),
                  ),
                  // B4 契约 3:版本历史。与 trash/conflicts 同写法——
                  // 嵌套在 /notes 下保深链返回栈,根导航器全屏。
                  GoRoute(
                    path: 'versions/:id',
                    parentNavigatorKey: _rootNavigatorKey,
                    builder: (context, state) => NoteVersionsPage(
                        noteId: state.pathParameters['id'] ?? ''),
                  ),
                ],
              ),
            ],
          ),
          StatefulShellBranch(
            routes: [
              GoRoute(
                path: '/logs',
                builder: (context, state) => const LogsScreen(),
              ),
            ],
          ),
          StatefulShellBranch(
            routes: [
              GoRoute(
                path: '/settings',
                builder: (context, state) => const SettingsScreen(),
              ),
            ],
          ),
        ],
      ),
      // deep link 配对入口：`qianxun://app/pair?…`。
      //
      // 为什么需要它：MIUI「USB调试（安全设置）」需插 SIM 才能开，无 SIM 时
      // adb 无法注入触摸（INJECT_EVENTS 被拒），「添加电脑」弹层点不动。
      // 深链走 Intent（锁屏/无触摸权限都能拉起），把配对链接直接交给
      // performPairSubmit 分派链——与扫码/粘贴完全同一条逻辑。
      //
      // 两种参数形态（谁在谁接管）：
      //   ?url=<完整配对链接>          通用：https://…/qx-pair?code=… 或 LAN qx-gate
      //   ?server=<域名>&code=<码>     便捷：拼成 qianxun://pair?… 再分派
      GoRoute(
        path: '/pair',
        parentNavigatorKey: _rootNavigatorKey,
        builder: (context, state) {
          final q = state.uri.queryParameters;
          final url = (q['url'] ?? '').trim();
          String raw;
          if (url.isNotEmpty) {
            raw = url;
          } else {
            final params = <String, String>{
              'server': q['server'] ?? '',
              'code': q['code'] ?? '',
              if ((q['name'] ?? '').isNotEmpty) 'name': q['name']!,
              if ((q['exp'] ?? '').isNotEmpty) 'exp': q['exp']!,
            };
            raw = Uri(scheme: 'qianxun', host: 'pair', queryParameters: params)
                .toString();
          }
          return _PairRoute(raw: raw);
        },
      ),
    ],
  );
}

/// 底部导航壳（B2）：连接 / 笔记 / 日志 / 设置。
///
/// IndexedStack 保各 tab 状态（搜索词、滚动位置、输入中的文本）。
/// 再点当前 tab 回到该 tab 的根页（常见移动端约定）。
class _AppShell extends StatelessWidget {
  const _AppShell({required this.navigationShell});

  final StatefulNavigationShell navigationShell;

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      body: navigationShell,
      bottomNavigationBar: NavigationBar(
        selectedIndex: navigationShell.currentIndex,
        onDestinationSelected: (index) {
          HapticFeedback.selectionClick();
          navigationShell.goBranch(
            index,
            initialLocation: index == navigationShell.currentIndex,
          );
        },
        destinations: const [
          NavigationDestination(
            icon: Icon(Icons.devices_outlined),
            selectedIcon: Icon(Icons.devices),
            label: '连接',
          ),
          NavigationDestination(
            icon: Icon(Icons.sticky_note_2_outlined),
            selectedIcon: Icon(Icons.sticky_note_2),
            label: '笔记',
          ),
          NavigationDestination(
            icon: Icon(Icons.receipt_long_outlined),
            selectedIcon: Icon(Icons.receipt_long),
            label: '日志',
          ),
          NavigationDestination(
            icon: Icon(Icons.settings_outlined),
            selectedIcon: Icon(Icons.settings),
            label: '设置',
          ),
        ],
      ),
    );
  }
}

/// DSH 路由。
///
/// ⚠️ **必须是 Consumer**：连接是从磁盘异步读的。冷启动走 deep link 时
///   controller 往往还没 ready —— 实测过一次，页面直接显示「找不到这台电脑」，
///   而用户明明配对过。那不是「这条被删了」，是**读早了**。
///   `container.read` 不会在数据到达时重建，必须 `watch`。
class _DshRoute extends ConsumerWidget {
  const _DshRoute({required this.connectionId});

  final String connectionId;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(connectionsControllerProvider);
    if (state is! ConnectionsReady) return const _DshLoading();
    // 双来源查找（LAN 持久列表 + 服务器舰队临时条目，M1）。
    final conn = ref.watch(connectionByIdProvider(connectionId));
    if (conn != null) return DshPage(connection: conn);
    return const _MissingConnection();
  }
}

/// deep link 入口：优先「最近用过的那台」，没有就取第一台。
///
/// 候选 = LAN 列表 + 服务器舰队（两段式共存，服务器在前——公网可达
/// 的机器大概率才是用户在外想用的那台）。
class _DshPickRoute extends ConsumerWidget {
  const _DshPickRoute();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final state = ref.watch(connectionsControllerProvider);
    if (state is! ConnectionsReady) return const _DshLoading();
    final candidates = [
      ...ref.watch(fleetConnectionsProvider),
      ...state.list,
    ];
    if (candidates.isEmpty) return const _MissingConnection();
    final selected = ref.watch(selectedConnectionIdProvider);
    for (final c in candidates) {
      if (c.id == selected) return DshPage(connection: c);
    }
    return DshPage(connection: candidates.first);
  }
}

class _DshLoading extends StatelessWidget {
  const _DshLoading();

  @override
  Widget build(BuildContext context) {
    return const Scaffold(
      body: Center(
        child: SizedBox(
          width: 28,
          height: 28,
          child: CircularProgressIndicator(strokeWidth: 2.5),
        ),
      ),
    );
  }
}

/// 连接已不在（被删或 id 变了）。给一个能回到列表的页面，而不是白屏。
class _MissingConnection extends StatelessWidget {
  const _MissingConnection();

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text('找不到这台电脑')),
      body: Center(
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              const Text('这条连接已不存在'),
              const SizedBox(height: 16),
              FilledButton(
                onPressed: () => context.go('/'),
                child: const Text('回到设备列表'),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// deep link 配对页：进页即自动提交配对（无需任何触摸）。
///
/// 复用 [performPairSubmit] 分派链（先服务器码、后 LAN、最后裸码），
/// 与「添加电脑」弹层粘贴提交完全一致。成功稍候回设备列表；失败给可读
/// 原因 + 回列表按钮，不白屏。
class _PairRoute extends ConsumerStatefulWidget {
  const _PairRoute({required this.raw});

  final String raw;

  @override
  ConsumerState<_PairRoute> createState() => _PairRouteState();
}

class _PairRouteState extends ConsumerState<_PairRoute> {
  bool _busy = true;
  bool _ok = false;
  String? _message;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) => _run());
  }

  Future<void> _run() async {
    final container = ProviderScope.containerOf(context, listen: false);
    final result = await performPairSubmit(
      ref.read(serverFleetProvider.notifier),
      ref.read(connectionsControllerProvider.notifier),
      widget.raw,
      onServerChanged: () => resetNotesForServerChange(container),
    );
    if (!mounted) return;
    setState(() {
      _busy = false;
      _ok = result.isOk;
      _message = result.isOk ? (result.message ?? '已添加。') : result.error;
    });
    if (result.isOk) {
      await Future<void>.delayed(const Duration(milliseconds: 900));
      if (mounted) context.go('/');
    }
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Scaffold(
      appBar: AppBar(title: const Text('配对电脑')),
      body: Center(
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (_busy)
                const SizedBox(
                  width: 28,
                  height: 28,
                  child: CircularProgressIndicator(strokeWidth: 2.5),
                )
              else
                Icon(
                  _ok ? Icons.check_circle_outline : Icons.error_outline,
                  size: 48,
                  color: _ok ? scheme.primary : scheme.error,
                ),
              const SizedBox(height: 16),
              Text(
                _busy ? '正在配对…' : (_message ?? ''),
                textAlign: TextAlign.center,
              ),
              if (!_busy && !_ok) ...[
                const SizedBox(height: 24),
                FilledButton(
                  onPressed: () => context.go('/'),
                  child: const Text('回到设备列表'),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

/// 应用根。
///
/// B2：生命周期感知——回前台恢复轮询并立即刷新，退后台暂停轮询
/// （省电省流量；fleet 与 notes 两路一致）。
class QxApp extends ConsumerStatefulWidget {
  const QxApp({super.key});

  @override
  ConsumerState<QxApp> createState() => _QxAppState();
}

class _QxAppState extends ConsumerState<QxApp> with WidgetsBindingObserver {
  late final GoRouter _router = buildAppRouter();

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    switch (state) {
      case AppLifecycleState.resumed:
        // exists 守卫：控制器没被创建过就没有轮询可恢复，
        // 别在生命周期回调里凭空实例化（那会触发读盘/迁移）。
        if (ref.exists(serverFleetProvider)) {
          ref.read(serverFleetProvider.notifier).resumePolling();
        }
        if (ref.exists(notesControllerProvider)) {
          ref.read(notesControllerProvider.notifier).resumePolling();
        }
      case AppLifecycleState.inactive:
      case AppLifecycleState.paused:
      case AppLifecycleState.hidden:
        if (ref.exists(serverFleetProvider)) {
          ref.read(serverFleetProvider.notifier).pausePolling();
        }
        if (ref.exists(notesControllerProvider)) {
          ref.read(notesControllerProvider.notifier).pausePolling();
        }
      case AppLifecycleState.detached:
        break;
    }
  }

  @override
  Widget build(BuildContext context) {
    return MaterialApp.router(
      title: '千寻',
      debugShowCheckedModeBanner: false,
      routerConfig: _router,
      theme: QxTheme.light(),
      darkTheme: QxTheme.dark(),
      // 深色优先：这是一块常在暗处被掏出来的屏幕，亮色留给强光环境。
      themeMode: ThemeMode.dark,
      builder: (context, child) {
        // ⚠️ 方案 B 之后**不再**保活 `connectionRootProvider`。
        // DSH 页面由 WebView 承载，审批由页面里的 `custom.js` 直接读
        // `projections.userQuestions`（服务端数据），没有本地状态会丢。
        //
        // 尊重系统的字号缩放，上限 0.9–2.0（04 裁决表：夹取是为了布局
        // 不溢出，不是为了压住无障碍）。只影响壳 UI；WebView 里的 DSH
        // 页面由 `custom.css` 的 `font-size: 16px` 控制，两者不冲突。
        final media = MediaQuery.of(context);
        final clamped = media.textScaler.clamp(
          minScaleFactor: 0.9,
          maxScaleFactor: 2.0,
        );
        return MediaQuery(
          data: media.copyWith(textScaler: clamped),
          child: child ?? const SizedBox.shrink(),
        );
      },
    );
  }
}