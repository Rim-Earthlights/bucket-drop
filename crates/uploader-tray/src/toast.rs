//! Windows の通知（トースト）を出す。要件メモの U-3 に対応する。
//!
//! 何を表示するか（`Notice`）は `uploader_core::notice` が決める。ここは出すだけ。
//!
//! Windows は、通知を出したアプリを「アプリ ID」で見分ける。
//! ID が Windows に登録されていないと、通知はエラーにもならず黙って捨てられる（試作で確認した）。
//! そこで、起動時に `register_app_id` で、現在のユーザーのレジストリに ID を登録する。

use tauri_winrt_notification::Toast;
use uploader_core::notice::Notice;
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

/// このアプリの ID。通知の送り主の名前としても表示される。
const APP_ID: &str = "bucket-drop";

/// アプリ ID を登録する。すでに登録済みでも、同じ内容で上書きするだけなので害はない。
///
/// 書き込むのは次の1か所（管理者権限は要らない）:
///   HKEY_CURRENT_USER\Software\Classes\AppUserModelId\bucket-drop  の  DisplayName
pub fn register_app_id() -> std::io::Result<()> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu.create_subkey(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))?;
    key.set_value("DisplayName", &APP_ID)
}

/// 通知を出す。出せなかったときは、ログに残すだけにする（通知の失敗でアプリを止めない）。
pub fn show(notice: &Notice) {
    let mut toast = Toast::new(APP_ID).title(&notice.title).text1(&notice.text);
    // `if let Some(x) = &option`: Option を借りたまま、中身への参照を取り出す
    if let Some(detail) = &notice.detail {
        toast = toast.text2(detail);
    }
    if let Err(e) = toast.show() {
        tracing::warn!("通知を出せませんでした（{}）: {e}", notice.title);
    }
}

/// 題と本文だけの通知を出す（監視の開始など、`Outcome` 以外のお知らせ用）。
pub fn show_message(title: &str, text: &str) {
    show(&Notice {
        title: title.to_string(),
        text: text.to_string(),
        detail: None,
    });
}
