use std::sync::Arc;

use openless_core::{BackendError, BackendErrorCode, SessionId};
use parking_lot::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::oneshot;

pub(crate) const WINDOW_LABEL: &str = "term-replace-review";
const WINDOW_WIDTH: f64 = 620.0;
const WINDOW_HEIGHT: f64 = 460.0;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermReplaceReviewSnapshot {
    pub session_id: String,
    pub text: String,
    pub raw_text: String,
    pub polished: bool,
}

struct PendingTermReplaceReview {
    session_id: SessionId,
    snapshot: TermReplaceReviewSnapshot,
    pre_review_pid: Option<i32>,
    responder: Option<oneshot::Sender<Result<Option<String>, BackendError>>>,
}

#[derive(Default)]
pub struct TermReplaceReviewState {
    pending: Mutex<Option<PendingTermReplaceReview>>,
    #[cfg(target_os = "macos")]
    last_pre_review_pid: Mutex<Option<i32>>,
}

impl TermReplaceReviewState {
    fn replace_pending(&self, next: PendingTermReplaceReview) {
        let mut guard = self.pending.lock();
        if let Some(mut previous) = guard.take() {
            if let Some(tx) = previous.responder.take() {
                let _ = tx.send(Ok(None));
            }
        }
        *guard = Some(next);
    }

    pub(crate) fn current_snapshot(&self) -> Option<TermReplaceReviewSnapshot> {
        self.pending
            .lock()
            .as_ref()
            .map(|item| item.snapshot.clone())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn take_last_pre_review_pid(&self) -> Option<i32> {
        self.last_pre_review_pid.lock().take()
    }
}

pub(crate) async fn request_review(
    app: &AppHandle,
    session_id: SessionId,
    text: String,
    raw_text: String,
    polished: bool,
) -> Result<Option<String>, BackendError> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, session_id, raw_text, polished);
        Ok(Some(text))
    }

    #[cfg(target_os = "macos")]
    {
        let state = app.state::<Arc<TermReplaceReviewState>>();
        let pre_review_pid = crate::selection::current_front_app_pid();
        let snapshot = TermReplaceReviewSnapshot {
            session_id: session_id.to_string(),
            text,
            raw_text,
            polished,
        };
        let (tx, rx) = oneshot::channel();
        state.replace_pending(PendingTermReplaceReview {
            session_id,
            snapshot: snapshot.clone(),
            pre_review_pid,
            responder: Some(tx),
        });
        *state.last_pre_review_pid.lock() = pre_review_pid;

        if let Err(message) = show_window(app, &snapshot) {
            let mut guard = state.pending.lock();
            if guard
                .as_ref()
                .is_some_and(|item| item.session_id == session_id)
            {
                let _ = guard.take();
            }
            return Err(BackendError::new(BackendErrorCode::Platform, message));
        }

        match rx.await {
            Ok(result) => result,
            Err(_) => Ok(None),
        }
    }
}

pub(crate) fn submit_review(
    app: &AppHandle,
    session_id: &str,
    final_text: String,
) -> Result<(), String> {
    let state = app.state::<Arc<TermReplaceReviewState>>();
    let sender = {
        let mut guard = state.pending.lock();
        let matches = guard
            .as_ref()
            .is_some_and(|item| item.snapshot.session_id == session_id);
        if !matches {
            return Err("当前没有待确认的文本替换会话。".into());
        }
        let mut item = guard.take().expect("checked matching review session");
        #[cfg(target_os = "macos")]
        {
            *state.last_pre_review_pid.lock() = item.pre_review_pid;
        }
        item.responder.take()
    };
    hide_window(app);
    if let Some(tx) = sender {
        let _ = tx.send(Ok(Some(final_text)));
    }
    Ok(())
}

pub(crate) fn cancel_review(app: &AppHandle, session_id: Option<&str>) -> Result<(), String> {
    let state = app.state::<Arc<TermReplaceReviewState>>();
    let (sender, pre_review_pid) = {
        let mut guard = state.pending.lock();
        let should_clear = match (guard.as_ref(), session_id) {
            (Some(item), Some(expected)) => item.snapshot.session_id == expected,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if !should_clear {
            hide_window(app);
            return Ok(());
        }
        let mut item = guard.take().expect("checked matching review session");
        (item.responder.take(), item.pre_review_pid)
    };
    hide_window(app);
    restore_pre_review_focus(app, pre_review_pid);
    if let Some(tx) = sender {
        let _ = tx.send(Ok(None));
    }
    Ok(())
}

pub(crate) fn cancel_review_for_session(app: &AppHandle, session_id: SessionId) {
    let state = app.state::<Arc<TermReplaceReviewState>>();
    let (sender, pre_review_pid) = {
        let mut guard = state.pending.lock();
        if !guard
            .as_ref()
            .is_some_and(|item| item.session_id == session_id)
        {
            return;
        }
        let mut item = guard.take().expect("checked matching review session");
        (item.responder.take(), item.pre_review_pid)
    };
    hide_window(app);
    restore_pre_review_focus(app, pre_review_pid);
    if let Some(tx) = sender {
        let _ = tx.send(Ok(None));
    }
}

pub(crate) fn restore_pre_review_focus(app: &AppHandle, pre_review_pid: Option<i32>) {
    #[cfg(target_os = "macos")]
    {
        let self_pid = std::process::id() as i32;
        if let Some(pid) = pre_review_pid {
            if pid == self_pid {
                if let Some(main) = app.get_webview_window("main") {
                    let _ = main.set_focus();
                }
            } else {
                let _ = crate::selection::reactivate_app_pid(pid);
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, pre_review_pid);
}

fn ensure_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        return Ok(window);
    }
    let window = WebviewWindowBuilder::new(
        app,
        WINDOW_LABEL,
        WebviewUrl::App("index.html?window=term-replace-review".into()),
    )
    .title("名词或特殊词汇替换")
    .inner_size(WINDOW_WIDTH, WINDOW_HEIGHT)
    .min_inner_size(460.0, 360.0)
    .decorations(false)
    .transparent(true)
    .shadow(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .resizable(true)
    .center()
    .focused(true)
    .visible(false)
    .accept_first_mouse(true)
    .build()
    .map_err(|error| format!("Term replacement review window creation failed: {error}"))?;

    let app_handle = app.clone();
    let window_clone = window.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let _ = window_clone.hide();
            let _ = cancel_review(&app_handle, None);
        }
    });

    Ok(window)
}

pub(crate) fn show_window(
    app: &AppHandle,
    snapshot: &TermReplaceReviewSnapshot,
) -> Result<(), String> {
    let window = ensure_window(app)?;
    #[cfg(target_os = "macos")]
    {
        let window_clone = window.clone();
        app.run_on_main_thread(move || {
            position_on_active_screen_macos(&window_clone);
            focus_window_macos(&window_clone);
        })
        .map_err(|error| format!("Term replacement review show dispatch failed: {error}"))?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        window
            .show()
            .map_err(|error| format!("Term replacement review show failed: {error}"))?;
        let _ = window.set_focus();
    }
    let _ = app.emit_to(WINDOW_LABEL, "term-replace-review:show", snapshot.clone());
    Ok(())
}

pub(crate) fn hide_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        let _ = window.hide();
    }
}

#[cfg(target_os = "macos")]
fn position_on_active_screen_macos(window: &WebviewWindow) {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let Ok(handle) = window.ns_window() else {
        let _ = window.center();
        return;
    };
    if handle.is_null() {
        let _ = window.center();
        return;
    }
    let native = handle as *mut AnyObject;
    let Some(screen_class) = AnyClass::get("NSScreen") else {
        let _ = window.center();
        return;
    };
    unsafe {
        let mouse: Option<NSPoint> =
            AnyClass::get("NSEvent").map(|cls| msg_send![cls, mouseLocation]);
        let screens: *mut AnyObject = msg_send![screen_class, screens];
        let count: usize = msg_send![screens, count];
        let mut selected: *mut AnyObject = msg_send![screen_class, mainScreen];
        if let Some(point) = mouse {
            for index in 0..count {
                let screen: *mut AnyObject = msg_send![screens, objectAtIndex: index];
                let frame: NSRect = msg_send![screen, frame];
                if point.x >= frame.origin.x
                    && point.x < frame.origin.x + frame.size.width
                    && point.y >= frame.origin.y
                    && point.y < frame.origin.y + frame.size.height
                {
                    selected = screen;
                    break;
                }
            }
        }
        if selected.is_null() {
            return;
        }
        let work: NSRect = msg_send![selected, visibleFrame];
        let current_frame: NSRect = msg_send![native, frame];
        let width = current_frame
            .size
            .width
            .clamp(460.0, (work.size.width - 48.0).max(460.0));
        let height = current_frame
            .size
            .height
            .clamp(360.0, (work.size.height - 48.0).max(360.0));
        let x = work.origin.x + (work.size.width - width) / 2.0;
        let y = work.origin.y + (work.size.height - height) / 2.0;
        let next = NSRect::new(NSPoint::new(x, y), NSSize::new(width, height));
        let _: () = msg_send![native, setFrame: next, display: Bool::NO];
    }
}

#[cfg(target_os = "macos")]
fn focus_window_macos(window: &WebviewWindow) {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject, Bool};

    const MOVE_TO_ACTIVE_SPACE: usize = 1 << 1;
    const FULL_SCREEN_AUXILIARY: usize = 1 << 8;

    let Ok(handle) = window.ns_window() else {
        let _ = window.show();
        let _ = window.set_focus();
        return;
    };
    if handle.is_null() {
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }
    let native = handle as *mut AnyObject;
    unsafe {
        let _: () = msg_send![native, setCollectionBehavior: MOVE_TO_ACTIVE_SPACE | FULL_SCREEN_AUXILIARY];
        let _: () = msg_send![native, orderFrontRegardless];
        let _: () = msg_send![native, makeKeyAndOrderFront: std::ptr::null::<AnyObject>()];
        if let Some(app_cls) = AnyClass::get("NSApplication") {
            let ns_app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            let _: () = msg_send![ns_app, activateIgnoringOtherApps: Bool::YES];
        }
    }
}
