import { describe, expect, it, vi } from "vitest";
import { parseCrashRecoveryInfo, resolveCrashRecovery } from "./crashRecovery";

const info = { sessionId: "session-1", workspace: "D:/repo" };

describe("parseCrashRecoveryInfo", () => {
  const panic = { message: "capacity overflow", location: "raw_vec.rs:42:13", thread: "acp-agent-worker" };

  it("carries a complete panic record through", () => {
    expect(parseCrashRecoveryInfo({ sessionId: "s1", workspace: "D:/repo", panic })).toEqual({
      sessionId: "s1",
      workspace: "D:/repo",
      panic,
    });
  });

  // 反方向一：没有 panic 记录（不是 panic 导致的异常退出）→ null，不得编造。
  it("reports no cause when the backend recorded none", () => {
    expect(parseCrashRecoveryInfo({ sessionId: "s1", workspace: "D:/repo" })?.panic).toBeNull();
    expect(parseCrashRecoveryInfo({ sessionId: "s1", workspace: "D:/repo", panic: null })?.panic).toBeNull();
  });

  // 反方向二：畸形/半截的记录一律丢弃。触发条件是"三个字段都是字符串"，
  // 不是"有个对象就算"。
  it("drops a malformed panic record instead of showing half a cause", () => {
    const partial = { ...panic, location: undefined };
    expect(parseCrashRecoveryInfo({ sessionId: "s1", panic: partial })?.panic).toBeNull();
    expect(parseCrashRecoveryInfo({ sessionId: "s1", panic: "capacity overflow" })?.panic).toBeNull();
    expect(parseCrashRecoveryInfo({ sessionId: "s1", panic: { ...panic, message: 42 } })?.panic).toBeNull();
  });

  // 空串同样丢弃：否则横幅上是一行"崩溃原因：: "。三个字段各验一次，
  // 证明触发条件是"每个字段都非空"，不是只查了消息。
  it("drops a record whose field is empty or whitespace", () => {
    expect(parseCrashRecoveryInfo({ sessionId: "s1", panic: { ...panic, message: "" } })?.panic).toBeNull();
    expect(parseCrashRecoveryInfo({ sessionId: "s1", panic: { ...panic, location: "  " } })?.panic).toBeNull();
    expect(parseCrashRecoveryInfo({ sessionId: "s1", panic: { ...panic, thread: "" } })?.panic).toBeNull();
  });

  it("returns null when there is no session to offer", () => {
    expect(parseCrashRecoveryInfo(null)).toBeNull();
    expect(parseCrashRecoveryInfo({ workspace: "D:/repo", panic })).toBeNull();
    expect(parseCrashRecoveryInfo("garbage")).toBeNull();
  });
});

describe("resolveCrashRecovery", () => {
  it("restores without acknowledging first and closes only after a successful start", async () => {
    const startSession = vi.fn().mockResolvedValue("session-1");
    const acknowledge = vi.fn();

    await expect(
      resolveCrashRecovery("restore", info, { startSession, acknowledge }),
    ).resolves.toBe(true);

    expect(startSession).toHaveBeenCalledWith("session-1", "D:/repo");
    expect(acknowledge).not.toHaveBeenCalled();
  });

  it("keeps the recovery pointer when session restore fails", async () => {
    const startSession = vi.fn().mockResolvedValue("");
    const acknowledge = vi.fn();

    await expect(
      resolveCrashRecovery("restore", info, { startSession, acknowledge }),
    ).resolves.toBe(false);

    expect(acknowledge).not.toHaveBeenCalled();
  });

  it("closes dismiss only after acknowledgement succeeds", async () => {
    const startSession = vi.fn();
    const acknowledge = vi.fn().mockRejectedValue(new Error("disk full"));

    await expect(
      resolveCrashRecovery("dismiss", info, { startSession, acknowledge }),
    ).rejects.toThrow("disk full");

    expect(startSession).not.toHaveBeenCalled();
  });
});
