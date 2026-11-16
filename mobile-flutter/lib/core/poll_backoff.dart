/// 轮询退避统一策略（B2）：fleet 与 notes 共用。
///
/// 成功 30s 一拍；失败指数退避 30 → 60 → 120 → 240s 封顶——
/// 链路断了还每 30s 打一发只会白白耗电、刷服务端日志。
library;

const Duration kPollBase = Duration(seconds: 30);
const Duration kPollMax = Duration(seconds: 240);

/// [failStreak] = 连续失败次数（0 = 最近一次成功）。
Duration pollBackoff(int failStreak) {
  if (failStreak <= 0) return kPollBase;
  final ms = kPollBase.inMilliseconds << failStreak.clamp(1, 3);
  return Duration(
    milliseconds: ms.clamp(kPollBase.inMilliseconds, kPollMax.inMilliseconds),
  );
}