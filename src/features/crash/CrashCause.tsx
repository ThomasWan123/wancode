import type { CrashPanicInfo } from "../../crashRecovery";

/**
 * 崩溃恢复横幅的原因行。只有后端带回了 panic 详情才渲染——没有记录时横幅
 * 保持原样（只说"异常退出"），不编造原因。
 *
 * `label` 是本地化的前缀（i18n `crashCause`）；完整源码位置放在 title 里，
 * 行本身只留线程名和消息，避免把横幅撑开。
 */
export function CrashCause({
  panic,
  label,
}: {
  panic?: CrashPanicInfo | null;
  label: string;
}) {
  if (!panic) return null;
  return (
    <span className="crash-detail" title={panic.location}>
      {label}
      {panic.thread}: {panic.message}
    </span>
  );
}
