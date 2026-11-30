import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { CrashCause } from "./CrashCause";

const recorded = {
  message: "capacity overflow",
  location: "alloc/src/raw_vec.rs:42:13",
  thread: "acp-agent-worker",
};

describe("CrashCause", () => {
  it("shows thread and message of a recorded panic, with the source location as title", () => {
    render(<CrashCause panic={recorded} label="崩溃原因：" />);

    const line = screen.getByText(/崩溃原因：acp-agent-worker: capacity overflow/);
    expect(line.getAttribute("title")).toBe("alloc/src/raw_vec.rs:42:13");
  });

  // 反方向：没有 panic 记录就绝不能出现原因行。正对照是上面那条——
  // 同一个渲染探针能看见原因行，这里的"看不见"才算数。
  it("renders nothing when no panic was recorded", () => {
    for (const panic of [null, undefined]) {
      const { container } = render(<CrashCause panic={panic} label="崩溃原因：" />);
      expect(container).toBeEmptyDOMElement();
    }
  });
});
