// トレイ常駐アプリ本体（トレイは後で作る）。
// いまはコンソールで動く: 引数で渡したフォルダを監視して、変更を S3 に反映し、結果を表示する。
//
//   cargo run -p uploader-tray -- D:\share\ [AWS のプロファイル名]
//
// スレッドは3本:
//
//   [監視]  watcher が FsChange を送る（notify が用意するスレッド）
//      │ FsChange（std のチャンネル）
//      ▼
//   [変換]  plan() で FsChange を Action にして、処理キューへ送る
//      │ Action（tokio のチャンネル）
//      ▼
//   [S3]    処理キューが Action を1つずつ実行する（tokio のランタイム）
//      │ Outcome（std のチャンネル）
//      ▼
//   [メイン] 結果を表示する。ステップ4では、ここがトレイのイベントループになり、通知とログを出す

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use uploader_core::worker::{self, Outcome, WorkerHandle};
use uploader_core::{plan, watcher};

fn main() {
    let mut args = std::env::args().skip(1);
    let root: PathBuf = match args.next() {
        Some(arg) => arg.into(),
        None => {
            eprintln!("使い方: uploader-tray <監視フォルダ> [AWS のプロファイル名]");
            std::process::exit(2);
        }
    };
    // 省略したときは SDK の既定（環境変数 AWS_PROFILE、無ければ default）。設定ファイルはステップ4で作る
    let profile: Option<String> = args.next();

    // S3 の処理キューを、専用のスレッドで動かし始める
    let WorkerHandle { actions, outcomes } = match worker::spawn_s3(profile, worker::Options::default()) {
        Ok(handle) => handle,
        Err(e) => {
            eprintln!("S3 の処理を開始できませんでした: {e}");
            std::process::exit(1);
        }
    };

    // チャンネル: tx（送信側）は watcher に渡し、rx（受信側）は下の変換スレッドで使う
    let (tx, rx) = mpsc::channel();

    // 戻り値を変数に持っておかないと、すぐ drop されて監視が止まる
    let _watcher = match watcher::watch(&root, Duration::from_millis(800), tx) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("監視を開始できませんでした: {e}");
            std::process::exit(1);
        }
    };
    println!("監視中: {} （Ctrl+C で終了）", root.display());

    // 変換スレッド: FsChange を Action に変えて、処理キューへ送る。
    // `move` で rx, root, actions の所有権をスレッドに移す（スレッドは main の変数を借りられない）。
    // root はここで移動するので、上の println! より後に置いている。
    std::thread::spawn(move || {
        // rx は、送信側（watcher）がなくなるまで、届いた変更を1つずつ返し続ける
        for change in rx {
            for action in plan::plan(&root, change) {
                // 処理キューが終了していたら送れない。そのときは、このスレッドも終わる
                if actions.send(action).is_err() {
                    return;
                }
            }
        }
    });

    // メインスレッド: 結果を1つずつ受け取って表示する
    for outcome in outcomes {
        match outcome {
            Outcome::Uploaded { path, target } => {
                println!("アップロード完了: {} → s3://{}/{}", path.display(), target.bucket, target.key);
            }
            Outcome::Deleted { target } => {
                println!("削除完了: s3://{}/{}", target.bucket, target.key);
            }
            Outcome::UploadFailed { path, target, reason } => {
                eprintln!("アップロード失敗: {} → s3://{}/{}", path.display(), target.bucket, target.key);
                eprintln!("  理由: {reason}");
            }
            Outcome::DeleteFailed { target, reason } => {
                eprintln!("削除失敗: s3://{}/{}", target.bucket, target.key);
                eprintln!("  理由: {reason}");
            }
            Outcome::Skipped { path } => {
                println!("スキップ（ファイルがもう無い）: {}", path.display());
            }
            Outcome::Warned { path, reason } => {
                eprintln!("警告: {} はアップロードしません（{reason:?}）", path.display());
            }
        }
    }
}
