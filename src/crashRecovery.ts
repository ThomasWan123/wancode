/** 后端 panic hook 在进程被 abort 前落盘的诊断（src-tauri/src/crash_recovery.rs）。 */
export type CrashPanicInfo = {
  message: string;
  location: string;
  thread: string;
};

export type CrashRecoveryInfo = {
  sessionId: string;
  workspace: string;
  /** 仅当后端确认该 panic 与这次异常退出属于同一进程运行时才带；否则 null。 */
  panic?: CrashPanicInfo | null;
};

/**
 * 解析 `crash_recovery_info` 的返回。
 *
 * fail-closed：panic 详情的三个字段必须都是**非空**字符串才展示。半截、畸形
 * 或空的原因不比"异常退出"更有信息量，把它当成原因展示出来反而是过度断言
 * ——空串进横幅就是一行"崩溃原因：: "。
 */
export function parseCrashRecoveryInfo(raw: unknown): CrashRecoveryInfo | null {
  if (!raw || typeof raw !== "object") return null;
  const record = raw as Record<string, unknown>;
  if (typeof record.sessionId !== "string" || !record.sessionId) return null;
  return {
    sessionId: record.sessionId,
    workspace: typeof record.workspace === "string" ? record.workspace : "",
    panic: parseCrashPanicInfo(record.panic),
  };
}

function parseCrashPanicInfo(raw: unknown): CrashPanicInfo | null {
  if (!raw || typeof raw !== "object") return null;
  const panic = raw as Record<string, unknown>;
  // 空串（或只有空白）同样算"没有内容"。
  const text = (value: unknown) =>
    typeof value === "string" && value.trim() !== "" ? value : null;
  const message = text(panic.message);
  const location = text(panic.location);
  const thread = text(panic.thread);
  if (message === null || location === null || thread === null) return null;
  return { message, location, thread };
}

type CrashRecoveryDeps = {
  startSession: (sessionId: string, workspace?: string) => Promise<string>;
  acknowledge: () => Promise<unknown>;
};

/**
 * Resolve the crash banner without losing the only recovery pointer.
 *
 * Restore deliberately does not acknowledge the old marker first. A successful
 * session start writes the active session's dirty marker itself; a failed start
 * must leave the old marker intact so the next launch can offer recovery again.
 */
export async function resolveCrashRecovery(
  action: "restore" | "dismiss",
  info: CrashRecoveryInfo,
  deps: CrashRecoveryDeps,
): Promise<boolean> {
  if (action === "restore") {
    return Boolean(await deps.startSession(info.sessionId, info.workspace || undefined));
  }
  await deps.acknowledge();
  return true;
}
