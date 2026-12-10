//! ログ出力の準備。要件メモの X-9 に対応する。
//!
//! ログは `tracing` で出す。コードのどこからでも `tracing::info!(...)` などと書けば、
//! ここで用意した出力先（ファイルと、コンソールがあれば標準エラー出力）に流れる。
//!
//! ファイルは `<ログのフォルダ>\bucket-drop.<日付>.log` で、日付ごとに分かれる（ローテーション）。
//! 古いファイルは `MAX_LOG_FILES` 個を超えた分から消える。

use std::path::Path;

use tracing::Level;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt::time::ChronoLocal;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, fmt};

/// 残しておくログファイルの数（1日1ファイルなので、約2週間分）。
const MAX_LOG_FILES: usize = 14;

/// 日時の書式（PC のローカル時刻）。例: 2026-11-22 21:03:45.123
const TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S%.3f";

/// ログ出力を始める。
///
/// **戻り値（`WorkerGuard`）を drop すると、ファイルへの書き込みが止まる。**
/// `FolderWatcher` と同じで、アプリが動いている間は main で持ち続けること。
/// drop されるときに、まだ書いていない分をファイルへ書き出してくれる。
pub fn init(dir: &Path) -> Result<WorkerGuard, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;

    let file = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("bucket-drop")
        .filename_suffix("log")
        .max_log_files(MAX_LOG_FILES)
        .build(dir)?;
    // non_blocking: ログを書く側は、メモリ上のキューに入れるだけですぐ戻る。
    // 実際にファイルへ書くのは、裏で動く専用のスレッド。ディスクが遅くてもアプリを待たせない。
    let (file_writer, guard) = tracing_appender::non_blocking(file);

    // どのログを出すか。
    //   このアプリのログ … INFO 以上
    //   それ以外（AWS SDK など、使っている crate のログ）… WARN 以上
    // AWS SDK は細かいログを大量に出すので、絞らないとファイルが埋まる。
    let filter = Targets::new()
        .with_default(Level::WARN)
        .with_target("uploader_core", Level::INFO)
        .with_target("uploader_tray", Level::INFO);

    let file_layer = fmt::layer()
        .with_writer(file_writer)
        .with_ansi(false) // 色を付けるための制御文字を、ファイルには書かない
        .with_target(false)
        .with_timer(ChronoLocal::new(TIME_FORMAT.to_string()));
    let console_layer = fmt::layer()
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_timer(ChronoLocal::new(TIME_FORMAT.to_string()));

    tracing_subscriber::registry()
        .with(file_layer.and_then(console_layer).with_filter(filter))
        .try_init()?;

    // パニック（プログラムの異常終了）もログに残す。
    // コンソールの無い状態で落ちたときに、手がかりがファイルに残るようにするため。
    std::panic::set_hook(Box::new(|info| {
        tracing::error!("異常終了しました: {info}");
    }));

    Ok(guard)
}
