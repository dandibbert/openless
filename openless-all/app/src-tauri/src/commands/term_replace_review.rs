use std::sync::Arc;

use tauri::State;

use crate::term_replace_review::{
    cancel_review, submit_review, TermReplaceReviewSnapshot, TermReplaceReviewState,
};

#[tauri::command]
pub fn get_term_replace_review_state(
    state: State<'_, Arc<TermReplaceReviewState>>,
) -> Option<TermReplaceReviewSnapshot> {
    state.current_snapshot()
}

#[tauri::command]
pub fn submit_term_replace_review(
    app: tauri::AppHandle,
    session_id: String,
    text: String,
) -> Result<(), String> {
    submit_review(&app, &session_id, text)
}

#[tauri::command]
pub fn cancel_term_replace_review(
    app: tauri::AppHandle,
    session_id: Option<String>,
) -> Result<(), String> {
    cancel_review(&app, session_id.as_deref())
}
