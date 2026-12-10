//! アプリ本体。スレッドを起動し、メインスレッドでトレイのイベントループを回す。
//! 要件メモの U-1（トレイに常駐）、U-2（メニュー）、U-3（通知）、W-5（一時停止と再開）、
//! U-5（UI が固まらない）に対応する。
//!
//! スレッドは4本:
//!
//! ```text
//!   [監視]  watcher が FsChange を送る（notify が用意するスレッド）
//!      │ FsChange（std のチャンネル）
//!      ▼
//!   [変換]  一時停止中なら捨てる。そうでなければ plan() で Action にして、処理キューへ送る
//!      │ Action（tokio のチャンネル）
//!      ▼
//!   [S3]    処理キューが Action を1つずつ実行する（tokio のランタイム）
//!      │ Outcome（std のチャンネル）
//!      ▼
//!   [転送]  Outcome を、イベントループ宛ての「ユーザーイベント」として送り直す
//!      │ UserEvent（イベントループの proxy）
//!      ▼
//!   [メイン] トレイのイベントループ。メニューの操作と Outcome を、届いた順に1つずつ処理する
//! ```
//!
//! なぜ「転送」のスレッドが要るか:
//!   Windows では、トレイアイコンとメニューを動かすために、メインスレッドで
//!   「イベントループ」（OS からのメッセージを待って処理する繰り返し）を回し続ける必要がある。
//!   メインスレッドはその待ちで手一杯なので、`for outcome in outcomes` のような別の待ちは書けない。
//!   そこで、別のスレッドが Outcome を待ち、届いたらイベントループを起こして渡す。
//!   C# の WinForms でいう `Control.Invoke`（別スレッドから UI スレッドへ処理を渡す）と同じ役割。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::run_return::EventLoopExtRunReturn;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder};

use crate::icon::{self, State};

use uploader_core::config::Config;
use uploader_core::notice::notice_for;
use uploader_core::worker::{self, Outcome, WorkerHandle};
use uploader_core::{plan, watcher};

use crate::toast;

/// トレイアイコンにマウスを載せたときに出る文。
const TOOLTIP_WATCHING: &str = "bucket-drop（監視中）";
const TOOLTIP_PAUSED: &str = "bucket-drop（一時停止中）";

/// ほかのスレッドから、イベントループに届けるもの。
enum UserEvent {
    /// トレイのメニューが選ばれた。
    Menu(MenuEvent),
    /// 処理キューが、1つの操作を終えた。
    Outcome(Outcome),
}

/// 監視と S3 への反映を始めて、トレイに常駐する。「終了」が選ばれたら戻る。
pub fn run(config: Config) -> Result<(), String> {
    let Config {
        watch_root: root,
        profile,
        debounce,
    } = config;

    // --- イベントループと、そこへイベントを送るための proxy ---
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();

    // メニューが選ばれたら、イベントループを起こして知らせる。
    // proxy は「ほかのスレッドからイベントループへ送るための送信口」。clone して何本でも作れる。
    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(UserEvent::Menu(event));
    }));

    // --- S3 の処理キュー ---
    let WorkerHandle { actions, outcomes } = worker::spawn_s3(profile, worker::Options::default())
        .map_err(|e| format!("S3 の処理を開始できませんでした: {e}"))?;

    // 転送スレッド: Outcome を、イベントループ宛てに送り直す
    let outcome_proxy = event_loop.create_proxy();
    std::thread::spawn(move || {
        for outcome in outcomes {
            // イベントループが終わっていたら送れない。そのときは、このスレッドも終わる
            if outcome_proxy.send_event(UserEvent::Outcome(outcome)).is_err() {
                return;
            }
        }
    });

    // --- 一時停止のフラグ（W-5） ---
    // メインスレッド（メニュー）が書き、変換スレッドが読む。2つのスレッドで同じ値を見るので:
    //   AtomicBool … 複数のスレッドから同時に読み書きしても壊れない bool。
    //                ふつうの bool は、別スレッドが書き換えるかもしれないものとしては共有できない。
    //   Arc        … 参照カウント付きの共有ポインタ。clone するとカウントが増え、
    //                最後の持ち主が drop したときに中身が解放される。
    //                どちらのスレッドが先に終わるか分からないので、「持ち主を2人」にする。
    let paused = Arc::new(AtomicBool::new(false));

    // --- フォルダの監視 ---
    let (tx, rx) = mpsc::channel();
    // 戻り値を変数に持っておかないと、すぐ drop されて監視が止まる
    let _watcher =
        watcher::watch(&root, debounce, tx).map_err(|e| format!("監視を開始できませんでした: {e}"))?;
    tracing::info!("監視を始めました: {}", root.display());
    toast::show_message("監視を始めました", &root.display().to_string());

    // 変換スレッド: FsChange を Action に変えて、処理キューへ送る。
    // Arc::clone で「持ち主」を1人増やし、増やした分を `move` でスレッドに渡す。
    let paused_for_thread = Arc::clone(&paused);
    std::thread::spawn(move || {
        for change in rx {
            // 一時停止中に起きた変更は、処理しないで捨てる（W-5）
            if paused_for_thread.load(Ordering::Relaxed) {
                continue;
            }
            for action in plan::plan(&root, change) {
                if actions.send(action).is_err() {
                    return;
                }
            }
        }
    });

    // --- トレイのメニュー（U-2） ---
    // チェック付きの項目。チェックが付いていれば一時停止中、と見て分かる
    let pause_item = CheckMenuItem::new("監視を一時停止", true, false, None);
    let quit_item = MenuItem::new("終了", true, None);
    let menu = Menu::new();
    menu.append(&pause_item)
        .and_then(|()| menu.append(&PredefinedMenuItem::separator()))
        .and_then(|()| menu.append(&quit_item))
        .map_err(|e| format!("メニューを作れませんでした: {e}"))?;

    // トレイアイコンは、イベントループが動き始めてから作る（下の StartCause::Init）。
    // それまでは None。`tray` を持っている間だけ、アイコンが表示される（drop すると消える）
    let mut tray: Option<TrayIcon> = None;
    // メニューはアイコンを作るときに渡してしまう（所有権が移る）ので、Option に入れて take する
    let mut menu = Some(menu);
    // run_return の中で起きたエラーを、外へ持ち出すための入れ物
    let mut startup_error: Option<String> = None;

    // --- イベントループ ---
    // run_return は「終了」が選ばれるまで戻らない。その間、OS からイベントが届くたびに
    // 下のクロージャが1回ずつ呼ばれる。アップロードは別スレッドなので、ここは固まらない（U-5）。
    //
    // tao にはもう1つ `run` があるが、あちらは終わるときにプロセスごと終了するので、
    // main に戻れず、ログの後始末（_log_guard の drop）ができない。
    event_loop.run_return(|event, _, control_flow| {
        // Wait: 次のイベントが届くまで眠る（CPU を使わない）
        *control_flow = ControlFlow::Wait;

        match event {
            // イベントループが動き始めた
            Event::NewEvents(StartCause::Init) => match build_tray(menu.take()) {
                Ok(icon) => tray = Some(icon),
                Err(message) => {
                    startup_error = Some(message);
                    *control_flow = ControlFlow::Exit;
                }
            },

            // メニューが選ばれた
            Event::UserEvent(UserEvent::Menu(event)) => {
                if event.id == pause_item.id() {
                    // クリックした時点で、チェックの有無は OS が切り替え済み
                    let now_paused = pause_item.is_checked();
                    paused.store(now_paused, Ordering::Relaxed);
                    if let Some(tray) = &tray {
                        let tooltip = if now_paused { TOOLTIP_PAUSED } else { TOOLTIP_WATCHING };
                        let _ = tray.set_tooltip(Some(tooltip));
                        // アイコンの絵も切り替える。作れなかったら前の絵のまま続ける
                        let state = if now_paused { State::Paused } else { State::Watching };
                        match icon::icon(state) {
                            Ok(new_icon) => {
                                if let Err(e) = tray.set_icon(Some(new_icon)) {
                                    tracing::warn!("トレイアイコンを切り替えられませんでした: {e}");
                                }
                            }
                            Err(message) => tracing::warn!("{message}"),
                        }
                    }
                    let message = if now_paused { "監視を一時停止しました" } else { "監視を再開しました" };
                    tracing::info!("{message}");
                    toast::show_message(message, "bucket-drop");
                } else if event.id == quit_item.id() {
                    tracing::info!("終了します");
                    // アイコンを消してから終わる（消さないと、マウスを載せるまでトレイに残って見える）
                    tray.take();
                    *control_flow = ControlFlow::Exit;
                }
            }

            // 処理キューから結果が届いた。ログに残し、通知するものは通知する（U-3）
            Event::UserEvent(UserEvent::Outcome(outcome)) => {
                log_outcome(&outcome);
                if let Some(notice) = notice_for(&outcome) {
                    toast::show(&notice);
                }
            }

            _ => {}
        }
    });

    match startup_error {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

/// トレイアイコンを作る。
fn build_tray(menu: Option<Menu>) -> Result<TrayIcon, String> {
    let menu = menu.ok_or("トレイのメニューがありません")?;
    TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(TOOLTIP_WATCHING)
        .with_icon(icon::icon(State::Watching)?)
        .build()
        .map_err(|e| format!("トレイアイコンを作れませんでした: {e}"))
}

/// 結果を1行のログにする（X-9: 操作、バケット、キー、結果、エラー内容）。
///
/// `bucket = %target.bucket` は「bucket という名前で、値を `{}` の形で記録する」という tracing の書き方。
/// ログには `アップロード完了 bucket=my-bucket key=2026/a.png` のように出る。
fn log_outcome(outcome: &Outcome) {
    match outcome {
        Outcome::Uploaded { path, target } => {
            tracing::info!(bucket = %target.bucket, key = %target.key, path = %path.display(), "アップロード完了");
        }
        Outcome::Deleted { target } => {
            tracing::info!(bucket = %target.bucket, key = %target.key, "削除完了");
        }
        Outcome::UploadFailed { path, target, reason } => {
            tracing::error!(bucket = %target.bucket, key = %target.key, path = %path.display(), "アップロード失敗: {reason}");
        }
        Outcome::DeleteFailed { target, reason } => {
            tracing::error!(bucket = %target.bucket, key = %target.key, "削除失敗: {reason}");
        }
        Outcome::Skipped { path } => {
            tracing::info!(path = %path.display(), "スキップ（ファイルがもう無い）");
        }
        Outcome::Warned { path, reason } => {
            tracing::warn!(path = %path.display(), "アップロードしません（{reason:?}）");
        }
        Outcome::AuthFailed { reason } => {
            tracing::error!("AWS の認証に失敗しました: {reason}");
        }
    }
}
