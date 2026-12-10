// トレイ常駐アプリの入口。二重起動の確認、ログと設定の準備をして、app::run に渡す。
//
//   cargo run -p uploader-tray                          設定は %APPDATA%\bucket-drop\config.toml
//   cargo run -p uploader-tray -- --config <ファイル>   設定ファイルの場所を指定する（動作確認用）
//
// ログは、設定ファイルと同じフォルダの logs\ に出る。

// release ビルド（cargo build --release）では、コンソールのウィンドウを出さない（U-1）。
// debug ビルド（cargo run）ではコンソールを残すので、ログがその場で見られる。
// コンソールが無いと eprintln! は誰にも見えない。だから、知らせたいことはログと通知に出す。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod icon;
mod logging;
mod toast;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use single_instance::SingleInstance;
use uploader_core::config_file::{self, Loaded};

/// 二重起動を見分けるための名前。Windows 全体で、同じ名前のものは1つしか作れない。
const INSTANCE_NAME: &str = "bucket-drop-single-instance";

fn main() -> ExitCode {
    // 通知を出せるように、アプリ ID を登録する。失敗しても続ける（通知が出ないだけ）
    let registered = toast::register_app_id();

    // 二重起動の確認（U-4）。
    // `_instance` を持っている間、ほかの bucket-drop は「すでに起動している」と分かる。
    // FolderWatcher と同じで、drop すると解放されるので、main の終わりまで持ち続ける。
    let _instance = match SingleInstance::new(INSTANCE_NAME) {
        Ok(instance) if instance.is_single() => instance,
        Ok(_) => {
            toast::show_message("bucket-drop はすでに起動しています", "トレイのアイコンを確認してください");
            return ExitCode::from(3);
        }
        Err(e) => {
            eprintln!("二重起動の確認ができませんでした: {e}");
            return ExitCode::FAILURE;
        }
    };

    // 設定ファイルの場所を決める
    let config_path = match config_path_from_args() {
        Ok(path) => path,
        Err(message) => {
            eprintln!("{message}");
            toast::show_message("bucket-drop を起動できません", &message);
            return ExitCode::from(2);
        }
    };

    // ログの準備。_log_guard は、持っている間だけログがファイルに書かれる（drop すると止まる）
    let log_dir = config_path.parent().unwrap_or(Path::new(".")).join("logs");
    let _log_guard = match logging::init(&log_dir) {
        Ok(guard) => guard,
        Err(e) => {
            let message = format!("ログを開始できませんでした（{}）: {e}", log_dir.display());
            eprintln!("{message}");
            toast::show_message("bucket-drop を起動できません", &message);
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = registered {
        tracing::warn!("通知用のアプリ ID を登録できませんでした。通知が出ないことがあります: {e}");
    }

    // 設定を読み込む（C-3）
    let config = match config_file::load(&config_path) {
        Ok(Loaded::Config(config)) => config,
        Ok(Loaded::TemplateCreated) => {
            tracing::warn!(
                "設定ファイルが無かったので、ひな形を作りました。書き換えてから起動し直してください: {}",
                config_path.display()
            );
            toast::show(&uploader_core::notice::Notice {
                title: "設定ファイルを作りました".to_string(),
                text: config_path.display().to_string(),
                detail: Some("書き換えてから、もう一度起動してください".to_string()),
            });
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            tracing::error!("{e}");
            // 通知には1行目だけを出す（書き方の間違いの説明は何行にもなるため。全文はログにある）
            let message = e.to_string();
            toast::show_message("設定を読み込めません", message.lines().next().unwrap_or(""));
            return ExitCode::FAILURE;
        }
    };

    // トレイに常駐する。「終了」が選ばれるまで戻ってこない
    match app::run(config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            tracing::error!("{message}");
            toast::show_message("bucket-drop を起動できません", &message);
            ExitCode::FAILURE
        }
    }
    // ここで _log_guard が drop され、まだ書いていないログがファイルに書き出される。
    // std::process::exit を使うと drop が実行されないので、ExitCode を返す形にしている。
}

/// 引数から、設定ファイルの場所を決める。`--config <ファイル>` が無ければ既定の場所。
fn config_path_from_args() -> Result<PathBuf, String> {
    const USAGE: &str = "使い方: bucket-drop [--config <設定ファイル>]";

    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None => config_file::default_path().map_err(|e| e.to_string()),
        Some("--config") => match args.next() {
            Some(path) => Ok(PathBuf::from(path)),
            None => Err(USAGE.to_string()),
        },
        Some(_) => Err(USAGE.to_string()),
    }
}
