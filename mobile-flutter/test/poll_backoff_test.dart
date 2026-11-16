import 'package:flutter_test/flutter_test.dart';
import 'package:qianxun_mobile/core/poll_backoff.dart';

/// B2 任务6：fleet/notes 共用的轮询退避曲线。
/// 成功 30s；失败按 2 的幂退避，封顶 240s。
void main() {
  test('成功（0 连败）固定 30s', () {
    expect(pollBackoff(0), const Duration(seconds: 30));
  });

  test('失败退避 30→60→120→240，封顶 240', () {
    expect(pollBackoff(1), const Duration(seconds: 60));
    expect(pollBackoff(2), const Duration(seconds: 120));
    expect(pollBackoff(3), const Duration(seconds: 240));
    expect(pollBackoff(4), const Duration(seconds: 240));
    expect(pollBackoff(100), const Duration(seconds: 240));
  });

  test('负数按成功处理', () {
    expect(pollBackoff(-1), const Duration(seconds: 30));
  });

  test('常量与 fleet 历史口径一致', () {
    expect(kPollBase, const Duration(seconds: 30));
    expect(kPollMax, const Duration(seconds: 240));
  });
}
