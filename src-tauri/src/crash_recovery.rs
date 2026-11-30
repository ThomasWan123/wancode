//! 崩溃恢复 + panic 诊断。
//!
//! 两个协同机制：
//!
//! 1. **Dirty marker**（v0.12.2）：会话启动时写 dirty 标记，优雅退出改 clean。
//!    下次启动发现 dirty → 前端横幅一键恢复。指标「崩溃恢复率 100%」的执行机制。
//!
//! 2. **Panic hook**：全局 panic hook 在进程因 panic 终止之前，把诊断落盘到
//!    `wancode-panic.json`（消息 / 源码位置 / 线程 / 活跃会话 / 运行标识）。
//!    发布构建是 `panic = "abort"`：没有 hook，引擎线程 panic 就是零诊断退出，
//!    横幅只能写"似乎异常退出"。panic 记录只有在**与 dirty 标记同属一次进程
//!    运行**时才随横幅展示（见 [`load_dirty_marker`]）——别的运行留下的、
//!    读不懂的记录，都不冒充这次崩溃的原因。
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::config_core::write_config_atomic;

// ── 运行标识 ─────────────────────────────────────────────────────

/// 本次进程运行的标识：首次取用时的纳秒时间戳 + pid。
///
/// dirty 标记与 panic 记录各带一份，读取时要求两者相等。缺了这道绑定，磁盘上
/// 一条旧 panic 就会被说成另一次崩溃的原因：标记每次会话启动都重写，而 panic
/// 记录只在 panic 时写、在"忽略"或正常退出时删——横幅上点"恢复会话"并不清它，
/// 所以同一次运行之后若因别的原因异常退出，那条旧记录还躺在那儿。
fn run_id() -> &'static str {
    static RUN_ID: OnceLock<String> = OnceLock::new();
    RUN_ID.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        format!("{nanos}-{}", std::process::id())
    })
}

// ── 崩溃恢复（v0.12.2）────────────────────────────────────────────
// 会话启动时写 dirty 标记，优雅退出改 clean。下次启动发现 dirty →
// 前端横幅一键恢复。指标「崩溃恢复率 100%」的执行机制。

pub(crate) fn last_session_marker_path() -> PathBuf {
    xai_grok_shell::util::grok_home::grok_home().join("wancode-last-session.json")
}

pub(crate) fn write_session_marker(
    session_id: &str,
    workspace: &str,
    clean: bool,
) -> Result<(), String> {
    write_marker_at(
        &last_session_marker_path(),
        session_id,
        workspace,
        clean,
    )
}

fn write_marker_at(
    path: &std::path::Path,
    session_id: &str,
    workspace: &str,
    clean: bool,
) -> Result<(), String> {
    let v = serde_json::json!({
        "sessionId": session_id,
        "workspace": workspace,
        "cleanExit": clean,
        "runId": run_id(),
    });
    write_config_atomic(path, &v.to_string())
}

/// Dirty marker from a previous run, if any（读取后不清除——由前端在恢复或
/// 忽略后调用 crash_recovery_ack）。同一运行留下的 panic 记录附在 `panic`。
#[tauri::command]
pub fn crash_recovery_info() -> Option<serde_json::Value> {
    load_dirty_marker(&last_session_marker_path(), &panic_detail_path())
}

/// 前端已处理（恢复或忽略）——把标记改 clean，避免横幅重复出现。
///
/// 先确认标记、后清 panic 记录：标记损坏导致确认失败时，证据必须还在。
#[tauri::command]
pub fn crash_recovery_ack() -> Result<(), String> {
    acknowledge_marker_and_panic(&last_session_marker_path(), &panic_detail_path())
}

/// Graceful-exit hook（lib.rs 在窗口关闭时调用）。
pub fn mark_clean_exit() {
    let _ = crash_recovery_ack();
}

/// 读 dirty 标记。`panic_path` 上若有**同一次运行**留下的 panic 记录，附在
/// `panic` 字段；别的运行留下的、读不懂的、字段不全的一律不附——横幅只说
/// "似乎异常退出"是诚实的，把一条来路不明的 panic 说成原因不是。
fn load_dirty_marker(marker_path: &Path, panic_path: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(marker_path).ok()?;
    let mut marker: serde_json::Value = serde_json::from_str(&text).ok()?;
    if marker.get("cleanExit").and_then(|b| b.as_bool()) != Some(false) {
        return None;
    }
    if let Some(panic) = matching_panic_detail(&marker, panic_path) {
        marker["panic"] = panic;
    }
    Some(marker)
}

/// 取与 `marker` 同一次运行的 panic 记录的 `panic` 段。
fn matching_panic_detail(
    marker: &serde_json::Value,
    panic_path: &Path,
) -> Option<serde_json::Value> {
    let run_id = marker.get("runId")?.as_str()?;
    let text = std::fs::read_to_string(panic_path).ok()?;
    let record: serde_json::Value = serde_json::from_str(&text).ok()?;
    if record.get("runId")?.as_str()? != run_id {
        return None;
    }
    // 与前端 parseCrashRecoveryInfo 同一契约：三个字段都是**非空**字符串才算
    // 原因。空串也算"没有内容"——放进去，横幅上就是一行"崩溃原因：: "。
    let panic = record.get("panic")?;
    let message = non_empty(panic.get("message")?.as_str()?)?;
    let location = non_empty(panic.get("location")?.as_str()?)?;
    let thread = non_empty(panic.get("thread")?.as_str()?)?;
    Some(serde_json::json!({
        "message": message,
        "location": location,
        "thread": thread,
    }))
}

/// 空串（或只有空白）视同缺失。
fn non_empty(text: &str) -> Option<&str> {
    (!text.trim().is_empty()).then_some(text)
}

fn acknowledge_marker_and_panic(marker_path: &Path, panic_path: &Path) -> Result<(), String> {
    acknowledge_marker(marker_path)?;
    // 标记已 clean，这条记录不会再被附到横幅上。删除是尽力而为：删不掉
    // 也无害（运行标识对不上），不该反过来挡住用户关掉横幅。
    if let Err(error) = std::fs::remove_file(panic_path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(%error, "删除 panic 诊断失败");
        }
    }
    Ok(())
}

fn acknowledge_marker(path: &std::path::Path) -> Result<(), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("读取崩溃恢复标记失败: {error}")),
    };
    let mut value = serde_json::from_str::<serde_json::Value>(&text)
        .map_err(|error| format!("解析崩溃恢复标记失败: {error}"))?;
    value["cleanExit"] = serde_json::json!(true);
    write_config_atomic(path, &value.to_string())
}

// ── Panic hook ───────────────────────────────────────────────────
// 发布构建是 panic = "abort"：任何线程 panic 直接终止整个进程，不生成
// crash dump、不写事件日志、不留 panic 信息。hook 是 abort 之前最后的执行
// 机会。它只覆盖 panic——栈溢出、OOM abort、显式 abort 不经过 hook，那些
// 情况横幅仍然只显示"异常退出"。

/// 最后一次成功启动的会话（会话标记落盘之后立刻写入，见 agent.rs）。
/// panic 记录据此归属到具体会话——横幅要恢复的就是它。
static PANIC_CONTEXT: Mutex<Option<PanicContext>> = Mutex::new(None);

#[derive(Clone)]
struct PanicContext {
    session_id: String,
    workspace: String,
}

/// panic 详情落盘路径（与会话标记分离——标记是 dirty/clean 二态，
/// panic 文件只在真正 panic 时存在）。
fn panic_detail_path() -> PathBuf {
    xai_grok_shell::util::grok_home::grok_home().join("wancode-panic.json")
}

/// 会话启动成功、标记落盘之后调用：让之后的 panic 归属到这个会话。
pub(crate) fn set_panic_context(session_id: &str, workspace: &str) {
    let context = PanicContext {
        session_id: session_id.to_string(),
        workspace: workspace.to_string(),
    };
    let mut guard = PANIC_CONTEXT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(context);
}

/// hook 专用读取：**绝不阻塞**。panic 完全可能发生在别的线程（或本线程）
/// 正持有这把锁的临界区里，那时 `lock()` 会把 hook 永久挂住——abort 永远
/// 不会到来，进程成了僵死而不是崩溃。拿不到锁就放弃会话归属。
fn panic_context_without_blocking() -> Option<PanicContext> {
    PANIC_CONTEXT.try_lock().ok().and_then(|guard| guard.clone())
}

/// 从 panic 现场提炼记录。纯函数：不做 IO、不取锁——会话上下文由调用方
/// 传入，所以能直接用真实 panic 来测。
fn panic_record(
    info: &std::panic::PanicHookInfo<'_>,
    context: Option<&PanicContext>,
    time_ms: u64,
) -> serde_json::Value {
    let payload = info.payload();
    let message = if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    };
    let location = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .filter(|location| !location.is_empty())
        .unwrap_or_else(|| "<unknown>".to_string());
    let thread = std::thread::current();
    serde_json::json!({
        "runId": run_id(),
        "timeMs": time_ms,
        "panic": {
            "message": recorded_panic_message(message),
            "location": location,
            "thread": thread
                .name()
                .filter(|name| !name.is_empty())
                .unwrap_or("<unnamed>"),
        },
        "sessionId": context.map(|c| c.session_id.as_str()),
        "workspace": context.map(|c| c.workspace.as_str()),
    })
}

/// panic 消息落盘的字符上限。`unwrap()` / `expect()` 会把错误值的 Debug 整个
/// 格式进消息，带响应体的错误能让它涨到很大；横幅只显示一行，文件里也不
/// 需要全文。
const MAX_PANIC_MESSAGE_CHARS: usize = 4096;

/// 空消息的占位。`panic!("")` 这类 panic 的源码位置仍然有用，不该因为消息
/// 为空就整条丢掉；占位文案说明消息原本是空的，不是编造出来的原因。
const EMPTY_PANIC_MESSAGE: &str = "(empty panic message)";

/// hook 写进记录的消息：空的换成占位，过长的截断并注明原始字符数。
/// 按字符（不是字节）截，不会切坏 UTF-8。
fn recorded_panic_message(message: String) -> String {
    let message = message.trim();
    if message.is_empty() {
        return EMPTY_PANIC_MESSAGE.to_string();
    }
    let total = message.chars().count();
    if total <= MAX_PANIC_MESSAGE_CHARS {
        return message.to_string();
    }
    let mut clipped: String = message.chars().take(MAX_PANIC_MESSAGE_CHARS).collect();
    clipped.push_str(&format!("…[truncated: {total} chars]"));
    clipped
}

fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

/// panic 记录落盘——刻意**自包含**，不走 `write_config_atomic`：这是进程的
/// 临终路径，不能依赖一个会被别的改动加上锁或别的语义的通用函数。写临时
/// 文件再改名，读的一方永远看不到半截记录。
///
/// 目标已存在时整体替换（Windows 上 `rename` 即带 REPLACE_EXISTING 的
/// `MoveFileExW`）。「恢复会话」不清旧记录，所以同一次安装里的下一次 panic
/// 必须盖得住它——盖不住，磁盘上还是旧的运行标识，横幅就退回"异常退出"。
fn write_panic_detail_at(path: &Path, record: &serde_json::Value) -> Result<(), String> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, record.to_string()).map_err(|e| format!("写入 panic 诊断失败: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("替换 panic 诊断失败: {e}")
    })
}

/// 安装全局 panic hook。进程只装一次：`run()` 在 worker 分流之后、其余应用
/// 代码之前调用。引擎在 WanCode 进程里不装自己的 hook（TUI 二进制才装，且
/// 都链回前一个），所以这里装上的不会被覆盖。
pub(crate) fn install_panic_hook() {
    // 路径在安装时取好：grok_home() 首次调用会初始化一个 OnceLock，那种事
    // 不该发生在 panic 现场里。
    install_panic_hook_writing_to(panic_detail_path());
}

/// 装 hook，panic 记录写到 `panic_path`。与 [`install_panic_hook`] 共用同一个
/// 闭包；单测用临时目录注入路径，绝不碰真实的 grok_home。
fn install_panic_hook_writing_to(panic_path: PathBuf) {
    use std::io::Write as _;

    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let record = panic_record(
            info,
            panic_context_without_blocking().as_ref(),
            epoch_ms(),
        );
        if let Err(error) = write_panic_detail_at(&panic_path, &record) {
            // hook 里不能再 panic（二次 panic 连默认输出都没有），也不能阻塞：
            // 落盘失败只剩 stderr 这一行，消息和位置好歹留个线索。
            let _ = std::io::stderr().write_fmt(format_args!(
                "[panic-hook] {error}；{} at {}",
                record["panic"]["message"], record["panic"]["location"]
            ));
        }
        // 链回原 hook：panic 消息照常输出到 stderr（终端/开发构建可见）。
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::{acknowledge_marker, write_marker_at};

    #[test]
    fn dirty_marker_write_is_atomic_and_complete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("marker.json");

        write_marker_at(&path, "s1", "D:/repo", false).unwrap();

        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["sessionId"], "s1");
        assert_eq!(value["workspace"], "D:/repo");
        assert_eq!(value["cleanExit"], false);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn marker_write_failure_is_visible_and_does_not_create_a_target() {
        let dir = tempfile::tempdir().unwrap();
        let missing_parent = dir.path().join("missing");
        let path = missing_parent.join("marker.json");

        let error = write_marker_at(&path, "s1", "D:/repo", false).unwrap_err();

        assert!(error.contains("写入临时配置失败"));
        assert!(!path.exists());
    }

    #[test]
    fn acknowledgement_is_atomic_and_preserves_marker_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("marker.json");
        std::fs::write(
            &path,
            r#"{"sessionId":"s1","workspace":"D:/repo","cleanExit":false}"#,
        )
        .unwrap();

        acknowledge_marker(&path).unwrap();

        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["sessionId"], "s1");
        assert_eq!(value["workspace"], "D:/repo");
        assert_eq!(value["cleanExit"], true);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn corrupt_marker_is_not_overwritten_or_silently_acknowledged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("marker.json");
        std::fs::write(&path, b"{truncated").unwrap();

        let error = acknowledge_marker(&path).unwrap_err();

        assert!(error.contains("解析崩溃恢复标记失败"));
        assert_eq!(std::fs::read(&path).unwrap(), b"{truncated");
    }

    #[test]
    fn missing_marker_acknowledgement_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        acknowledge_marker(&dir.path().join("missing.json")).unwrap();
    }
}

/// panic hook 测试的公共夹具。全局 panic hook 与 PANIC_CONTEXT 都是进程级的，
/// 动它们的测试必须串行，并在离开时还原。
#[cfg(test)]
mod test_support {
    use super::{PANIC_CONTEXT, install_panic_hook_writing_to};
    use std::cell::Cell;
    use std::panic::PanicHookInfo;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, MutexGuard, mpsc};
    use std::time::Duration;

    static SERIAL: Mutex<()> = Mutex::new(());
    thread_local! {
        static HELD_BY_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
    }

    /// 串行锁，同一线程可重入（夹具内部再取不会自锁）。测试函数**第一句**
    /// 就取得它并持到作用域结束：会话上下文的设置与清空、全局 hook 的安装
    /// 与还原因此全部落在同一个串行区里。只在夹具内部上锁是不够的——
    /// "设置上下文"发生在锁外时，会被并发运行的测试清掉。
    pub(super) fn serial() -> SerialGuard {
        if HELD_BY_THIS_THREAD.with(|held| held.replace(true)) {
            return SerialGuard {
                outer: false,
                _lock: None,
            };
        }
        SerialGuard {
            outer: true,
            _lock: Some(SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())),
        }
    }

    pub(super) struct SerialGuard {
        outer: bool,
        _lock: Option<MutexGuard<'static, ()>>,
    }

    impl Drop for SerialGuard {
        fn drop(&mut self) {
            if self.outer {
                HELD_BY_THIS_THREAD.with(|held| held.set(false));
            }
        }
    }

    /// 作用域结束时恢复原 hook——但**正在 panic 的线程除外**：std 禁止在 panic
    /// 展开中修改 hook（会以 "cannot modify the panic hook from a panicking
    /// thread" 再 panic 一次）。展开途中二次 panic 会 abort 掉整个测试进程，
    /// 失败名单都来不及打印。所以测试失败时宁可泄漏这个 hook，让那条测试
    /// 作为普通失败被报告出来。
    pub(super) struct RestoreHook(Option<Box<dyn Fn(&PanicHookInfo<'_>) + Send + Sync>>);

    impl RestoreHook {
        pub(super) fn install_to(panic_path: PathBuf) -> Self {
            let restore = Self(Some(std::panic::take_hook()));
            install_panic_hook_writing_to(panic_path);
            restore
        }
    }

    impl Drop for RestoreHook {
        fn drop(&mut self) {
            if std::thread::panicking() {
                return;
            }
            if let Some(hook) = self.0.take() {
                std::panic::set_hook(hook);
            }
        }
    }

    /// 作用域结束时清空全局 panic 上下文，不泄漏给别的测试。
    pub(super) struct ClearContext;

    impl Drop for ClearContext {
        fn drop(&mut self) {
            *PANIC_CONTEXT
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        }
    }

    pub(super) fn read_json(path: &Path) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
    }

    /// 断言记录里的源码位置指向本文件且带行列号。路径前缀随编译方式而变
    /// （可能是绝对路径），所以从右边找文件名，不能用 starts_with。
    pub(super) fn assert_panic_site(location: &str) {
        let (_, line_column) = location
            .rsplit_once("crash_recovery.rs:")
            .unwrap_or_else(|| panic!("location must name this file, got {location}"));
        assert!(
            !line_column.is_empty()
                && line_column.split_once(':').is_some_and(|(l, c)| {
                    !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit())
                        && !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit())
                }),
            "location must end in line:column, got {location}"
        );
    }

    /// 在名为 `acp-agent-worker` 的线程上真实 panic，穿过**生产** hook 闭包，
    /// 返回它落盘到 `dir/panic.json` 的记录。不在测试线程上 panic，是为了
    /// 顺带验证线程名被如实记录——引擎线程的 panic 就是这样被认出来的。
    pub(super) fn panic_through_hook(dir: &Path, message: &str) -> serde_json::Value {
        let expected = message.to_string();
        panic_through_hook_with(dir, &expected, formatted_panic(message))
    }

    /// [`panic_through_hook`] 的不断言版本：hook 阻塞时返回 `None`。调用方若
    /// 自己持有 PANIC_CONTEXT，必须先放锁、再对结果断言——断言失败本身也是
    /// 一次 panic，会经由 hook 再去拿那把锁。
    pub(super) fn try_panic_through_hook(dir: &Path, message: &str) -> Option<serde_json::Value> {
        let expected = message.to_string();
        try_panic_through_hook_with(dir, &expected, formatted_panic(message))
    }

    fn formatted_panic(message: &str) -> impl Fn() + Send + Clone + 'static {
        let message = Arc::new(message.to_string());
        move || panic!("{}", message)
    }

    /// 别的测试若恰好在此窗口 panic，会经过同一个全局 hook 并覆盖同一路径；
    /// 所以以消息为准重试，直到读回的是本测试的那条。
    pub(super) fn panic_through_hook_with(
        dir: &Path,
        expected: &str,
        provoke: impl Fn() + Send + Clone + 'static,
    ) -> serde_json::Value {
        try_panic_through_hook_with(dir, expected, provoke)
            .expect("the hook blocked: the panicking thread never finished")
    }

    /// 同上，但按条件认领记录——截断后的消息没法用相等来比。
    pub(super) fn panic_through_hook_if(
        dir: &Path,
        is_expected: impl Fn(&str) -> bool,
        provoke: impl Fn() + Send + Clone + 'static,
    ) -> serde_json::Value {
        try_panic_through_hook_if(dir, is_expected, provoke)
            .expect("the hook blocked: the panicking thread never finished")
    }

    pub(super) fn try_panic_through_hook_with(
        dir: &Path,
        expected: &str,
        provoke: impl Fn() + Send + Clone + 'static,
    ) -> Option<serde_json::Value> {
        try_panic_through_hook_if(dir, |message| message == expected, provoke)
    }

    pub(super) fn try_panic_through_hook_if(
        dir: &Path,
        is_expected: impl Fn(&str) -> bool,
        provoke: impl Fn() + Send + Clone + 'static,
    ) -> Option<serde_json::Value> {
        let _serial = serial();
        let path = dir.join("panic.json");
        let restore = RestoreHook::install_to(path.clone());

        for _ in 0..8 {
            let (tx, rx) = mpsc::channel::<bool>();
            let provoke = provoke.clone();
            std::thread::Builder::new()
                .name("acp-agent-worker".into())
                .spawn(move || {
                    let panicked =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(provoke)).is_err();
                    let _ = tx.send(panicked);
                })
                .unwrap();
            // hook 若在锁上阻塞，这个线程永远回不来。用超时把局势交还给调用方，
            // 而不是让整个测试进程挂死。
            let Ok(panicked) = rx.recv_timeout(Duration::from_secs(30)) else {
                // 不在这里恢复全局 hook：恢复要拿 panic 运行时的写锁，而被阻塞
                // 的线程正持着它的读锁。原样泄漏，由调用方先解开局势。
                std::mem::forget(restore);
                return None;
            };
            assert!(panicked, "catch_unwind must observe the panic");
            if let Ok(record) = read_json(&path) {
                let message = record["panic"]["message"].as_str().unwrap_or_default();
                if is_expected(message) {
                    return Some(record);
                }
            }
        }
        panic!(
            "hook never wrote this test's panic record to {}",
            path.display()
        );
    }
}

#[cfg(test)]
mod panic_hook_tests {
    use super::test_support::{
        ClearContext, RestoreHook, assert_panic_site, panic_through_hook, panic_through_hook_if,
        panic_through_hook_with, read_json, serial, try_panic_through_hook,
    };
    use super::*;

    #[test]
    fn hook_records_the_panic_site_thread_and_run_from_a_real_panic() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();

        let record = panic_through_hook(dir.path(), "capacity overflow");

        let panic = &record["panic"];
        assert_eq!(panic["message"], "capacity overflow");
        assert_eq!(panic["thread"], "acp-agent-worker");
        let location = panic["location"].as_str().unwrap();
        assert_panic_site(location);
        assert!(record["timeMs"].as_u64().is_some_and(|ms| ms > 0));
        assert_eq!(record["runId"], run_id());
        // 落盘不留临时文件。
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn hook_accepts_static_str_panic_payloads() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();

        let record = panic_through_hook_with(dir.path(), "static payload", || {
            panic!("static payload")
        });

        assert_eq!(record["panic"]["message"], "static payload");
    }

    // 评审 P2-2：空消息不是原因。`panic!("")` 的源码位置仍然有用，所以写入端
    // 用占位文案顶上——既不让"崩溃原因：: "进横幅，也不整条丢掉。
    #[test]
    fn hook_never_records_an_empty_panic_message() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();

        // 夹具按"消息逐字相等"认领记录，所以这里同时断言了落盘的就是占位文案。
        let blank = panic_through_hook_with(dir.path(), EMPTY_PANIC_MESSAGE, || panic!(""));
        let spaces = panic_through_hook_with(dir.path(), EMPTY_PANIC_MESSAGE, || panic!("   "));

        for record in [&blank, &spaces] {
            let location = record["panic"]["location"].as_str().unwrap();
            assert_panic_site(location);
        }
    }

    // 评审 P2-3：`unwrap()` 会把错误值的 Debug 整个格式进消息，可能很大。落盘前
    // 按字符截断并注明原始字符数；短消息原样保留（正对照是本模块其余测试，
    // 它们都断言消息逐字相等）。用多字节字符，顺带证明不是按字节截的。
    #[test]
    fn hook_clips_an_oversized_panic_message_and_says_so() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let oversized = "错".repeat(10_000);

        let record = panic_through_hook_if(
            dir.path(),
            |message| message.contains("truncated"),
            {
                let oversized = oversized.clone();
                move || panic!("{oversized}")
            },
        );

        let message = record["panic"]["message"].as_str().unwrap();
        assert!(message.starts_with(&"错".repeat(MAX_PANIC_MESSAGE_CHARS)));
        let tail: String = message.chars().rev().take(32).collect::<Vec<_>>().into_iter().rev().collect();
        assert!(
            message.ends_with("…[truncated: 10000 chars]"),
            "tail: {tail}"
        );
        assert!(message.chars().count() < MAX_PANIC_MESSAGE_CHARS + 32);
    }

    // 反方向：没有活跃会话时不得编造归属。正对照是下一条——同一个 hook
    // 在有上下文时会写会话，这里的 null 才说明"没有就不写"。
    #[test]
    fn hook_blames_no_session_when_none_is_active() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let _clear = ClearContext;
        *PANIC_CONTEXT.lock().unwrap() = None;

        let record = panic_through_hook(dir.path(), "no session");

        assert!(record["sessionId"].is_null());
        assert!(record["workspace"].is_null());
    }

    #[test]
    fn hook_attributes_the_panic_to_the_active_session() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let _clear = ClearContext;
        set_panic_context("session-42", "D:/repo");

        let record = panic_through_hook(dir.path(), "in session");

        assert_eq!(record["sessionId"], "session-42");
        assert_eq!(record["workspace"], "D:/repo");
    }

    // 反方向：会话上下文的锁正被别的线程持有时，hook 必须放弃归属并照常
    // 返回。换成阻塞的 lock()，panic 的进程就僵死在 hook 里，连 abort 都到不了。
    #[test]
    fn hook_never_waits_for_the_session_context_lock() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let _clear = ClearContext;
        set_panic_context("session-42", "D:/repo");
        let held = PANIC_CONTEXT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // 不断言的版本：hook 若阻塞，30 秒后拿到 None 而不是在这里 panic。
        let outcome = try_panic_through_hook(dir.path(), "lock is held");
        // 先放锁再断言——断言失败也是一次 panic，会经由 hook 去拿这把锁；
        // 持锁断言会让测试线程在 hook 里等自己，整个进程挂死。
        drop(held);

        let record = outcome.expect("the hook blocked on the session-context lock");
        assert!(
            record["sessionId"].is_null(),
            "must give up attribution instead of blocking"
        );
    }

    /// 落盘失败（目录不存在）时 hook 自己不能 panic，也不能吞掉这次 panic。
    /// hook 的提示是直接写 stderr、不经测试的输出捕获，所以控制台里会出现一行
    /// `[panic-hook] …`——那是这条测试的预期输出。
    #[test]
    fn hook_survives_an_unwritable_destination() {
        let _serial = serial();
        let missing = tempfile::tempdir().unwrap().path().join("no-such-dir");
        let _restore = RestoreHook::install_to(missing.clone());

        let outcome = std::panic::catch_unwind(|| panic!("nowhere to write"));

        assert!(outcome.is_err(), "the panic must still reach catch_unwind");
        assert!(!missing.exists());
        assert!(read_json(&missing).is_err());
    }

    /// 夹具自检：持着 RestoreHook 时断言失败，必须是一次普通的测试失败，不能
    /// 是进程 abort。第一版夹具在 Drop 里无条件 set_hook，而 std 禁止在 panic
    /// 展开中改 hook——任何一条 hook 测试失败都会带走整个测试进程。这里把那条
    /// 展开路径真实走一遍：能走到下面的断言，就说明展开途中没有二次 panic。
    #[test]
    fn a_failing_hook_test_is_reported_instead_of_aborting_the_process() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();

        let escaped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _restore = RestoreHook::install_to(dir.path().join("panic.json"));
            panic!("harness self-check");
        }));

        assert!(escaped.is_err(), "the panic must reach catch_unwind");
        // 展开中守卫按设计没有恢复 hook；现在线程不再 panic，把它换掉。
        std::panic::take_hook();
    }
}

#[cfg(test)]
mod marker_panic_binding_tests {
    use super::test_support::{panic_through_hook, read_json, serial};
    use super::*;

    fn write(path: &Path, body: &str) {
        std::fs::write(path, body).unwrap();
    }

    fn dirty_marker(run: &str) -> String {
        format!(r#"{{"sessionId":"s1","workspace":"D:/repo","cleanExit":false,"runId":"{run}"}}"#)
    }

    fn panic_record_file(run: &str) -> String {
        format!(
            "{{\"runId\":\"{run}\",\"timeMs\":1,\"panic\":{{\"message\":\"capacity overflow\",\
             \"location\":\"raw_vec.rs:42:13\",\"thread\":\"acp-agent-worker\"}},\
             \"sessionId\":\"s1\",\"workspace\":\"D:/repo\"}}"
        )
    }

    fn files() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker.json");
        let record = dir.path().join("panic.json");
        (dir, marker, record)
    }

    #[test]
    fn a_panic_from_the_same_run_is_shown_as_the_cause() {
        let (dir, marker, record) = files();
        write(&marker, &dirty_marker("run-a"));
        write(&record, &panic_record_file("run-a"));

        let info = load_dirty_marker(&marker, &record).unwrap();

        assert_eq!(info["sessionId"], "s1");
        assert_eq!(info["workspace"], "D:/repo");
        assert_eq!(info["panic"]["message"], "capacity overflow");
        assert_eq!(info["panic"]["thread"], "acp-agent-worker");
        assert_eq!(info["panic"]["location"], "raw_vec.rs:42:13");
        drop(dir);
    }

    // 反方向：另一运行留下的 panic 不得冒充这次崩溃的原因。"恢复会话"并不
    // 清 panic 记录，所以这是会真实出现的磁盘状态。
    #[test]
    fn a_panic_from_another_run_is_not_blamed_on_this_crash() {
        let (dir, marker, record) = files();
        write(&marker, &dirty_marker("run-b"));
        write(&record, &panic_record_file("run-a"));

        let info = load_dirty_marker(&marker, &record).unwrap();

        assert_eq!(info["sessionId"], "s1", "the session must still be offered");
        assert!(info.get("panic").is_none(), "got {:?}", info.get("panic"));
        drop(dir);
    }

    // 旧版本写的标记没有运行标识——无从验证，就不附原因。
    #[test]
    fn a_marker_without_a_run_id_attaches_no_cause() {
        let (dir, marker, record) = files();
        write(
            &marker,
            r#"{"sessionId":"s1","workspace":"D:/repo","cleanExit":false}"#,
        );
        write(&record, &panic_record_file("run-a"));

        let info = load_dirty_marker(&marker, &record).unwrap();

        assert!(info.get("panic").is_none(), "got {:?}", info.get("panic"));
        drop(dir);
    }

    // 读不懂的、字段不全的、字段为空的记录同样不附：触发条件是"同一次运行
    // 且三个字段都是非空字符串"，不是"文件存在就附"。正对照是本模块第一条
    // 测试。空串那三行是评审 P2-2：放进去，横幅上就是一行"崩溃原因：: "。
    #[test]
    fn unreadable_or_incomplete_records_are_not_attached() {
        let bodies = [
            "{truncated",
            r#"{"runId":"run-a"}"#,
            r#"{"runId":"run-a","panic":{"message":"m","location":"l"}}"#,
            r#"{"runId":7,"panic":{"message":"m","location":"l","thread":"t"}}"#,
            r#"{"runId":"run-a","panic":{"message":"","location":"l","thread":"t"}}"#,
            r#"{"runId":"run-a","panic":{"message":"m","location":"","thread":"t"}}"#,
            r#"{"runId":"run-a","panic":{"message":"m","location":"l","thread":"   "}}"#,
        ];
        for body in bodies {
            let (_dir, marker, record) = files();
            write(&marker, &dirty_marker("run-a"));
            write(&record, body);

            let info = load_dirty_marker(&marker, &record).unwrap();

            assert!(info.get("panic").is_none(), "body={body}");
        }
    }

    // 没有可恢复的会话就不出横幅，哪怕磁盘上有一条同运行的 panic。
    #[test]
    fn a_clean_or_missing_marker_yields_nothing() {
        let (dir, marker, record) = files();
        write(
            &marker,
            r#"{"sessionId":"s1","workspace":"D:/repo","cleanExit":true,"runId":"run-a"}"#,
        );
        write(&record, &panic_record_file("run-a"));
        assert!(load_dirty_marker(&marker, &record).is_none());
        drop(dir);

        let (dir, marker, record) = files();
        write(&record, &panic_record_file("run-a"));
        assert!(load_dirty_marker(&marker, &record).is_none());
        drop(dir);
    }

    // 评审 P2-1："恢复会话"不清 panic 记录，所以同一次安装里的下一次 panic 必须
    // 盖得住旧文件——盖不住，磁盘上还是旧的运行标识，横幅就退回"异常退出"，
    // 这正是运行标识绑定所依赖的那条路径。此前每个测试都写进空目录。先放
    // 一条旧记录，再让生产 hook 写，读回磁盘终态必须是新消息。
    #[test]
    fn a_new_panic_replaces_the_record_an_earlier_run_left_behind() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("panic.json");
        write(&record, &panic_record_file("run-old"));
        let markers = tempfile::tempdir().unwrap();
        let marker = markers.path().join("marker.json");

        let produced = panic_through_hook(dir.path(), "second crash");
        write_marker_at(&marker, "s1", "D:/repo", false).unwrap();

        let on_disk = read_json(&record).unwrap();
        assert_eq!(produced["panic"]["message"], "second crash");
        assert_eq!(
            on_disk["panic"]["message"], "second crash",
            "the stale record must be replaced, not left in place"
        );
        assert_eq!(on_disk["runId"], run_id());
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "replacing must not leave the temp file behind"
        );
        // 横幅读到的是新原因，而不是被旧记录顶掉之后退回"异常退出"。
        let info = load_dirty_marker(&marker, &record).unwrap();
        assert_eq!(info["panic"]["message"], "second crash");
    }

    #[test]
    fn dirty_marker_carries_the_process_run_id() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker.json");

        write_marker_at(&marker, "s1", "D:/repo", false).unwrap();

        assert_eq!(read_json(&marker).unwrap()["runId"], run_id());
    }

    // 事务式：标记走生产写入器、panic 记录走生产 hook，各自落盘后读回终态——
    // 两边对"同一次运行"的判定必须一致，否则横幅永远拿不到原因。
    #[test]
    fn production_writers_bind_the_marker_to_the_panic_of_the_same_process() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker.json");
        // 记录经生产 hook 产出后，由生产写入器落到 hook 不知道的另一个路径：
        // 否则并发失败的测试若恰好 panic，会经由同一个全局 hook 覆盖这里要
        // 读回的文件。
        let record = dir.path().join("record.json");
        write_marker_at(&marker, "s1", "D:/repo", false).unwrap();
        let produced = panic_through_hook(dir.path(), "same process");
        write_panic_detail_at(&record, &produced).unwrap();

        let info = load_dirty_marker(&marker, &record).unwrap();

        assert_eq!(info["runId"], run_id());
        assert_eq!(info["panic"]["message"], "same process");
    }
}

#[cfg(test)]
mod acknowledgement_tests {
    use super::test_support::read_json;
    use super::*;

    fn write(path: &Path, body: &str) {
        std::fs::write(path, body).unwrap();
    }

    const DIRTY: &str =
        r#"{"sessionId":"s1","workspace":"D:/repo","cleanExit":false,"runId":"run-a"}"#;

    #[test]
    fn acknowledgement_clears_the_marker_and_then_the_panic_record() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker.json");
        let record = dir.path().join("panic.json");
        write(&marker, DIRTY);
        write(&record, r#"{"runId":"run-a"}"#);

        acknowledge_marker_and_panic(&marker, &record).unwrap();

        assert_eq!(read_json(&marker).unwrap()["cleanExit"], true);
        assert!(!record.exists());
    }

    // 反方向：标记损坏导致确认失败时，panic 证据必须还在——先删后确认会
    // 让横幅留在屏幕上、原因却没了。正对照是上一条：确认成功时记录被清掉。
    #[test]
    fn a_failed_acknowledgement_keeps_the_panic_record() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker.json");
        let record = dir.path().join("panic.json");
        write(&marker, "{truncated");
        write(&record, r#"{"runId":"run-a"}"#);

        let error = acknowledge_marker_and_panic(&marker, &record).unwrap_err();

        assert!(error.contains("解析崩溃恢复标记失败"));
        assert_eq!(std::fs::read(&marker).unwrap(), b"{truncated");
        assert!(record.exists(), "evidence must survive a failed acknowledgement");
    }

    #[test]
    fn acknowledgement_succeeds_without_a_panic_record() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker.json");
        write(&marker, DIRTY);

        acknowledge_marker_and_panic(&marker, &dir.path().join("panic.json")).unwrap();

        assert_eq!(read_json(&marker).unwrap()["cleanExit"], true);
    }

    // panic 记录删不掉（别的进程占着句柄）不该挡住用户：标记照样确认成功。
    #[cfg(windows)]
    #[test]
    fn an_undeletable_panic_record_does_not_block_acknowledgement() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker.json");
        let record = dir.path().join("panic.json");
        write(&marker, DIRTY);
        write(&record, r#"{"runId":"run-a"}"#);
        // 只共享读、不共享删除：句柄开着的时候 DeleteFile 必然被拒。
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&record)
            .unwrap();
        assert!(
            std::fs::remove_file(&record).is_err(),
            "premise: the open handle must block deletion on this platform"
        );

        acknowledge_marker_and_panic(&marker, &record).unwrap();

        assert_eq!(read_json(&marker).unwrap()["cleanExit"], true);
        assert!(record.exists());
        drop(held);
    }
}
