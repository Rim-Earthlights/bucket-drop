//! 処理キュー。`Action` を1つずつ順番に実行し、結果を `Outcome` として返す。
//! 要件メモの U-5（非同期のキュー、同じキーへの操作は順序を守る）と S-4（成否の判定）に対応する。
//!
//! 構造:
//!
//! ```text
//!  [監視のスレッド]                      [S3 のスレッド（tokio）]             [メインスレッド]
//!   FsChange → plan() ──Action──▶ run(): 1つずつ順番に実行 ──Outcome──▶ 表示（あとで通知とログ）
//!              （tokio のチャンネル）                    （std のチャンネル）
//! ```
//!
//! なぜスレッドを分けるか:
//!   アップロードには時間がかかる。メインスレッドでやると、その間トレイのメニューが固まる。
//!   トレイのイベントループはメインスレッドで回す必要があるので、S3 の処理を別スレッドに出す。
//!
//! なぜ1本のキューで順番に処理するか:
//!   「a.png を削除 → a.png をアップロード」を並行に実行すると、削除が後から届いて
//!   ファイルが消えることがある。1つずつ届いた順に実行すれば、順序は必ず守られる。
//!   並行にして速くするのは、置き換えが終わってから考える。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::content_type::content_type;
use crate::mapping::{MapError, S3Target};
use crate::plan::Action;
use crate::s3::S3Store;
use crate::stable::{WaitError, wait_until_stable};
use crate::store::{ObjectStore, PutError};

/// 1つの `Action` を処理した結果。通知とログの元になる。
///
/// 成功（Uploaded / Deleted）は、S3 の API が成功を返したときにだけ作る（S-4）。
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// アップロードできた。
    Uploaded { path: PathBuf, target: S3Target },
    /// 削除できた。
    Deleted { target: S3Target },
    /// アップロードに失敗した。`reason` は利用者に見せる理由。
    UploadFailed {
        path: PathBuf,
        target: S3Target,
        reason: String,
    },
    /// 削除に失敗した。
    DeleteFailed { target: S3Target, reason: String },
    /// アップロードする前にファイルが消えていたので、何もしなかった（一時ファイルなど）。
    Skipped { path: PathBuf },
    /// アップロードの対象にできないファイルだった（R-4 など）。
    Warned { path: PathBuf, reason: MapError },
    /// 起動時に、AWS の認証情報を読み込めなかった（A-3）。
    /// 処理キューは動き続けるが、このあとの操作はすべて失敗する。
    AuthFailed { reason: String },
}

/// 書き込み完了待ち（W-4）の設定。
#[derive(Debug, Clone)]
pub struct Options {
    /// サイズと更新時刻を見比べる間隔。
    pub stable_interval: Duration,
    /// これだけ待っても書き込みが終わらなければ、失敗にする。
    pub stable_timeout: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            stable_interval: Duration::from_millis(300),
            stable_timeout: Duration::from_secs(300),
        }
    }
}

/// `Action` を送る側。`send` は async ではないので、ふつうのスレッドからそのまま呼べる。
pub type ActionSender = UnboundedSender<Action>;

/// `spawn_s3` が返す、処理キューとの窓口。
pub struct WorkerHandle {
    /// ここに `Action` を送ると、順番に実行される。
    pub actions: ActionSender,
    /// 実行結果がここに届く。
    pub outcomes: Receiver<Outcome>,
}

/// S3 用の処理キューを、専用のスレッドで動かし始める。
///
/// `profile` は AWS のプロファイル名（None なら SDK の既定）。
pub fn spawn_s3(profile: Option<String>, options: Options) -> std::io::Result<WorkerHandle> {
    // Action は「ふつうのスレッド → tokio」の向きなので、tokio のチャンネルを使う。
    //   受け取る側が `.await` で待てる（待っている間、スレッドを止めない）。
    // Outcome は「tokio → ふつうのスレッド」の向きなので、標準ライブラリのチャンネルを使う。
    //   受け取る側が `for outcome in rx` で待てる。
    let (action_tx, action_rx) = unbounded_channel();
    let (outcome_tx, outcome_rx) = std::sync::mpsc::channel();

    // tokio のランタイム = async fn を実際に動かす仕組み。`.await` は、これが無いと進まない。
    // `#[tokio::main]` を使うとメインスレッドがランタイムに占有されるので、自分で作って別スレッドに置く。
    // current_thread は「このスレッド1本だけで動かす」種類。処理は1つずつなので、これで足りる。
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    // `move` クロージャ: runtime, profile, options, action_rx, outcome_tx の所有権を
    // 新しいスレッドに移す。スレッドは spawn_s3 が終わったあとも動き続けるので、借用では渡せない。
    std::thread::Builder::new()
        .name("s3-worker".to_string())
        .spawn(move || {
            // block_on: 渡した async の処理が終わるまで、このスレッドで動かし続ける。
            // run は、Action を送る側がすべて無くなるまで終わらない。
            runtime.block_on(async move {
                let store = S3Store::new(profile.as_deref()).await;
            // 起動した時点で、認証情報を読み込めるかを1回確かめる（A-3）。
            // 最初のアップロードまで待つと、利用者が失敗に気づくのが遅れるため。
            if let Err(reason) = store.check_credentials().await {
                let _ = outcome_tx.send(Outcome::AuthFailed { reason });
            }
                run(store, action_rx, outcome_tx, options).await;
            });
        })?;

    Ok(WorkerHandle {
        actions: action_tx,
        outcomes: outcome_rx,
    })
}

/// 処理キューの本体。`actions` に届いた `Action` を、届いた順に1つずつ実行する。
///
/// ここを実装するのが課題（その4）。先に下の `is_superseded`（その3）を実装すること。
/// `upload`（その5）が `todo!()` のままでも、警告と削除のテストは通せる。
///
/// 送る側（`ActionSender`）がすべて drop されると、残りを処理してから終わる。
///
/// `S: ObjectStore` はジェネリクス。「`ObjectStore` を実装した型なら何でもよい」という意味で、
/// C# の `where S : IObjectStore` に当たる。本番では `S3Store`、テストでは偽物（`FakeStore`）が渡される。
///
/// ルール（繰り返す）:
///   1. `pending` が空なら、`actions` に次の `Action` が届くまで待つ。
///      - 届いたら `pending` の末尾に入れる
///      - 「送る側がもう居ない」と分かったら、繰り返しを終える（関数を終わる）
///   2. `pending` の先頭から1つ取り出す。
///   3. 取り出した `Action` の種類で分ける。
///      - Warn   … `Outcome::Warned` にする（置き場所は呼ばない）
///      - Delete … `store.delete` を呼ぶ。成功なら `Outcome::Deleted`、失敗なら `Outcome::DeleteFailed`
///      - Upload … 下の `upload` 関数に任せる。結果は `Option<Outcome>`（何もしなかったときは None）
///   4. 結果があれば `outcomes` に送る。送れなかった場合（受け取る側が終了している）は無視してよい。
///
///   `pending` は、チャンネルから取り出したがまだ実行していない `Action` の置き場。
///   チャンネルの中身は覗けないので、「このあと同じキーへの操作が控えているか」を
///   調べられるように、いったんここへ移している（移すのは `upload` の中で呼ぶ `drain`）。
///
/// ヒント:
///   - `VecDeque` は、両端から出し入れできる Vec。`push_back`（末尾に入れる）、`pop_front`（先頭を取り出す。`Option` で返る）
///   - `actions.recv().await` … 次の1つを待つ。`Option<Action>` で返り、None は「送る側がもう居ない」
///   - `store.delete(&target).await` … async の呼び出し。戻り値は `Result<(), String>`
///   - `outcomes.send(値)` … `Result` を返す。結果を使わないときは `let _ = ...;` と書くと警告が出ない
///   - `loop` は `break` で抜けられる
///   - `if let Some(x) = 式 { ... }` … Some のときだけ中身を取り出して実行する
///   - 引数の `mut store` や `mut actions` は、「この関数の中で `&mut` として使う」という印
///
/// 考えてみてほしいこと:
///   Delete の処理では、同じ `target` を `store.delete(&target)` に貸したあとで、`Outcome` の中へ移動させる。
///   「貸したもの」をそのあとで「移動」できるのはなぜか？
///   もし `Outcome` を先に作ってから `store.delete` を呼ぼうとしたら、何が起きるかも考えてみてください。
pub async fn run<S: ObjectStore>(
    mut store: S,
    mut actions: UnboundedReceiver<Action>,
    outcomes: Sender<Outcome>,
    options: Options,
) {
    let mut pending: VecDeque<Action> = VecDeque::new();
    //   1. `pending` が空なら、`actions` に次の `Action` が届くまで待つ。
    //      - 届いたら `pending` の末尾に入れる
    //      - 「送る側がもう居ない」と分かったら、繰り返しを終える（関数を終わる）
    loop {
        if pending.is_empty() {
            match actions.recv().await {
                Some(action) => pending.push_back(action),
                None => break,
            };
        }
        //   2. `pending` の先頭から1つ取り出す。
        let Some(action) = pending.pop_front() else {
            continue;
        };

        //   3. 取り出した `Action` の種類で分ける。
        //      - Warn   … `Outcome::Warned` にする（置き場所は呼ばない）
        //      - Delete … `store.delete` を呼ぶ。成功なら `Outcome::Deleted`、失敗なら `Outcome::DeleteFailed`
        //      - Upload … 下の `upload` 関数に任せる。結果は `Option<Outcome>`（何もしなかったときは None）
        let outcome: Option<Outcome> = match action {
            Action::Warn { path, reason } => Some(Outcome::Warned { path, reason }),
            Action::Delete { target } => match store.delete(&target).await {
                Ok(_) => Some(Outcome::Deleted { target }),
                Err(e) => Some(Outcome::DeleteFailed { target, reason: e }),
            },
            Action::Upload { path, target } => {
                upload(
                    &mut store,
                    &mut actions,
                    &mut pending,
                    path,
                    target,
                    &options,
                )
                .await
            }
        };
        //   4. 結果があれば `outcomes` に送る。送れなかった場合（受け取る側が終了している）は無視してよい。
        if let Some(outcome) = outcome {
            let _ = outcomes.send(outcome);
        }
    }
}

/// 1つのアップロードを処理する。何もしなかったときは None を返す。
///
/// ここを実装するのが課題（その5）。
///
/// ルール:
///   1. `wait_until_stable` で、書き込みが終わるまで待つ（W-4）。間隔と上限は `options` に入っている。
///      - `Err(Gone)`    … `Outcome::Skipped` を返す
///      - `Err(Timeout)` … `Outcome::UploadFailed` を返す。`reason` は、利用者が読んで分かる文なら自由
///   2. 待っている間に届いた `Action` を、`drain` で `pending` に取り込む。
///      そのうえで、同じキーへの操作がこのあとに控えているなら（`is_superseded`）、何もせず None を返す。
///      - 後ろがアップロード: 1回の保存で「作成」と「変更」が別々に届いたとき。
///        最後の1回だけ実行すれば、結果は同じで、通知も1回になる（W-3, T-1）。
///      - 後ろが削除: どうせ消えるので、上げる意味がない。
///   3. `store.put` を呼ぶ。Content-Type は `content_type(&path)` で決める（S-2）。
///      - `Ok(())`                      … `Outcome::Uploaded`
///      - `Err(PutError::FileGone)`     … `Outcome::Skipped`
///      - `Err(PutError::Failed(理由))` … `Outcome::UploadFailed`
///
/// ヒント:
///   - `store` はすでに `&mut S` なので、`store.put(...)` とそのまま呼べる
///   - `drain(actions, pending)` も同じ。引数がすでに `&mut` なら、渡すときに `&mut` を付け直さなくてよい
///   - 文字列の組み立ては `format!`。`Duration::as_secs` で秒数（u64）が取れる
///   - 途中で結果が決まったら `return Some(...)` / `return None` で抜ける
///   - `path` と `target` を所有で受け取っているのは、最後に `Outcome` へ移動させるため
///     （plan.rs の「考えてみてほしいこと」と同じ理由）
async fn upload<S: ObjectStore>(
    store: &mut S,
    actions: &mut UnboundedReceiver<Action>,
    pending: &mut VecDeque<Action>,
    path: PathBuf,
    target: S3Target,
    options: &Options,
) -> Option<Outcome> {
    //   1. `wait_until_stable` で、書き込みが終わるまで待つ（W-4）。間隔と上限は `options` に入っている。
    //      - `Err(Gone)`    … `Outcome::Skipped` を返す
    //      - `Err(Timeout)` … `Outcome::UploadFailed` を返す。`reason` は、利用者が読んで分かる文なら自由
    match wait_until_stable(&path, options.stable_interval, options.stable_timeout).await {
        Ok(_) => {}
        Err(WaitError::Gone) => return Some(Outcome::Skipped { path }),
        Err(WaitError::Timeout) => {
            return Some(Outcome::UploadFailed {
                path,
                target,
                reason: format!(
                    "{}秒待っても書き込みが終わりませんでした",
                    options.stable_timeout.as_secs()
                ),
            });
        }
    };

    //   2. 待っている間に届いた `Action` を、`drain` で `pending` に取り込む。
    //      そのうえで、同じキーへの操作がこのあとに控えているなら（`is_superseded`）、何もせず None を返す。
    //      - 後ろがアップロード: 1回の保存で「作成」と「変更」が別々に届いたとき。
    //        最後の1回だけ実行すれば、結果は同じで、通知も1回になる（W-3, T-1）。
    //      - 後ろが削除: どうせ消えるので、上げる意味がない。
    drain(actions, pending);
    if is_superseded(pending, &target) {
        return None;
    }

    //   3. `store.put` を呼ぶ。Content-Type は `content_type(&path)` で決める（S-2）。
    //      - `Ok(())`                      … `Outcome::Uploaded`
    //      - `Err(PutError::FileGone)`     … `Outcome::Skipped`
    //      - `Err(PutError::Failed(理由))` … `Outcome::UploadFailed`
    match store.put(&path, &target, content_type(&path)).await {
        Ok(()) => Some(Outcome::Uploaded { path, target }),
        Err(PutError::FileGone) => Some(Outcome::Skipped { path }),
        Err(PutError::Failed(reason)) => Some(Outcome::UploadFailed {
            path,
            target,
            reason,
        }),
    }
}

/// チャンネルに今たまっている分を、待たずに全部 `pending` へ移す。
fn drain(actions: &mut UnboundedReceiver<Action>, pending: &mut VecDeque<Action>) {
    // try_recv は、届いていなければすぐ Err を返す（recv().await と違って待たない）
    while let Ok(action) = actions.try_recv() {
        pending.push_back(action);
    }
}

/// `pending` の中に、`target` と同じバケット・同じキーへの操作があるか。
///
/// ここを実装するのが課題（その3）。async ではない、ふつうの関数。
///
/// ルール:
///   - `pending` の中に、`target` と等しい `S3Target` を持つ Upload か Delete が1つでもあれば true
///   - Warn は S3 への操作ではないので、数えない
///
/// ヒント:
///   - `VecDeque` も Vec と同じように `iter()` が使える
///   - `Iterator::any` … 条件に合う要素が1つでもあれば true
///   - `S3Target` 同士は `==` で比べられる（`PartialEq` を derive してあるため）
///   - 使わないフィールドは `..` で省ける（`Action::Upload { target, .. }`）
///   - plan.rs で使った `A { .. } | B { .. } => ...` の形が、ここでも使える
///   - フィールド名と違う名前で受けたいときは `Action::Delete { target: later }` と書く
///     （引数の `target` と名前がぶつかるので、ここでは必要になる）
fn is_superseded(pending: &VecDeque<Action>, target: &S3Target) -> bool {
    pending.iter().any(|action| match action {
        Action::Upload {
            target: pending_target,
            ..
        }
        | Action::Delete {
            target: pending_target,
        } => pending_target == target,
        Action::Warn { .. } => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::mpsc;

    /// 偽物の置き場所。呼ばれた内容を `calls` に送るだけで、何も保存しない。
    struct FakeStore {
        calls: mpsc::Sender<String>,
        /// true なら、すべての操作が失敗する。
        fail: bool,
    }

    impl ObjectStore for FakeStore {
        async fn put(
            &mut self,
            _path: &Path,
            target: &S3Target,
            content_type: &str,
        ) -> Result<(), PutError> {
            let _ = self.calls.send(format!(
                "put {}/{} {content_type}",
                target.bucket, target.key
            ));
            if self.fail {
                Err(PutError::Failed("だめでした".to_string()))
            } else {
                Ok(())
            }
        }

        async fn delete(&mut self, target: &S3Target) -> Result<(), String> {
            let _ = self
                .calls
                .send(format!("delete {}/{}", target.bucket, target.key));
            if self.fail {
                Err("だめでした".to_string())
            } else {
                Ok(())
            }
        }
    }

    fn t(key: &str) -> S3Target {
        S3Target {
            bucket: "b".to_string(),
            key: key.to_string(),
        }
    }

    fn upload_action(path: &Path, key: &str) -> Action {
        Action::Upload {
            path: path.to_path_buf(),
            target: t(key),
        }
    }

    /// `actions` をすべてキューに入れてから処理し、(置き場所が呼ばれた内容, 結果) を返す。
    async fn run_all(actions: Vec<Action>, fail: bool) -> (Vec<String>, Vec<Outcome>) {
        let (action_tx, action_rx) = unbounded_channel();
        let (outcome_tx, outcome_rx) = mpsc::channel();
        let (calls_tx, calls_rx) = mpsc::channel();

        for action in actions {
            action_tx.send(action).unwrap();
        }
        // 送る側を drop する。run は、残りを処理し終えたら戻ってくる
        drop(action_tx);

        let options = Options {
            stable_interval: Duration::from_millis(10),
            stable_timeout: Duration::from_secs(5),
        };
        run(
            FakeStore {
                calls: calls_tx,
                fail,
            },
            action_rx,
            outcome_tx,
            options,
        )
        .await;

        // run が終わると、送る側（FakeStore と outcome_tx）は drop されている。
        // だから iter() は、たまっている分を返したあとに終わる
        (calls_rx.iter().collect(), outcome_rx.iter().collect())
    }

    /// テスト用のフォルダに、中身のあるファイルを作る。
    fn file_in(dir: &tempfile::TempDir, name: &str) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, b"data").unwrap();
        path
    }

    // --- その3: is_superseded ---

    fn queue(actions: Vec<Action>) -> VecDeque<Action> {
        actions.into_iter().collect()
    }

    #[test]
    fn 後ろに何も無ければ_false() {
        assert!(!is_superseded(&queue(vec![]), &t("a.png")));
    }

    #[test]
    fn 後ろに同じキーへのアップロードがあれば_true() {
        let pending = queue(vec![upload_action(Path::new("x"), "a.png")]);
        assert!(is_superseded(&pending, &t("a.png")));
    }

    #[test]
    fn 後ろに同じキーへの削除があれば_true() {
        let pending = queue(vec![Action::Delete { target: t("a.png") }]);
        assert!(is_superseded(&pending, &t("a.png")));
    }

    #[test]
    fn 後ろにあるのが別のキーだけなら_false() {
        let pending = queue(vec![
            upload_action(Path::new("x"), "b.png"),
            Action::Delete { target: t("c.png") },
        ]);
        assert!(!is_superseded(&pending, &t("a.png")));
    }

    #[test]
    fn キーが同じでもバケットが違えば_false() {
        let other_bucket = S3Target {
            bucket: "other".to_string(),
            key: "a.png".to_string(),
        };
        let pending = queue(vec![Action::Delete {
            target: other_bucket,
        }]);
        assert!(!is_superseded(&pending, &t("a.png")));
    }

    #[test]
    fn 警告は数えない() {
        let pending = queue(vec![Action::Warn {
            path: PathBuf::from("a.png"),
            reason: MapError::NoBucketFolder,
        }]);
        assert!(!is_superseded(&pending, &t("a.png")));
    }

    // --- その4: run（警告と削除。upload が todo!() のままでも通る） ---

    #[tokio::test]
    async fn 警告は_置き場所を呼ばずに_そのまま結果になる() {
        let path = PathBuf::from(r"D:\share\x.png");
        let actions = vec![Action::Warn {
            path: path.clone(),
            reason: MapError::NoBucketFolder,
        }];

        let (calls, outcomes) = run_all(actions, false).await;

        assert_eq!(calls, Vec::<String>::new());
        assert_eq!(
            outcomes,
            vec![Outcome::Warned {
                path,
                reason: MapError::NoBucketFolder,
            }]
        );
    }

    #[tokio::test]
    async fn 削除に成功したら_deleted_が出る() {
        let (calls, outcomes) = run_all(vec![Action::Delete { target: t("a.png") }], false).await;

        assert_eq!(calls, vec!["delete b/a.png"]);
        assert_eq!(outcomes, vec![Outcome::Deleted { target: t("a.png") }]);
    }

    #[tokio::test]
    async fn 削除に失敗したら_成功は出ない() {
        let (_, outcomes) = run_all(vec![Action::Delete { target: t("a.png") }], true).await;

        assert_eq!(
            outcomes,
            vec![Outcome::DeleteFailed {
                target: t("a.png"),
                reason: "だめでした".to_string(),
            }]
        );
    }

    #[tokio::test]
    async fn 削除は_届いた順に実行される() {
        let actions = vec![
            Action::Delete { target: t("1.png") },
            Action::Delete { target: t("2.png") },
            Action::Delete { target: t("3.png") },
        ];
        let (calls, _) = run_all(actions, false).await;

        assert_eq!(
            calls,
            vec!["delete b/1.png", "delete b/2.png", "delete b/3.png"]
        );
    }

    // --- その5: upload ---

    #[tokio::test]
    async fn アップロードすると_content_type_が付き_成功が1回出る() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_in(&dir, "a.png");

        let (calls, outcomes) = run_all(vec![upload_action(&path, "a.png")], false).await;

        assert_eq!(calls, vec!["put b/a.png image/png"]);
        assert_eq!(
            outcomes,
            vec![Outcome::Uploaded {
                path,
                target: t("a.png")
            }]
        );
    }

    #[tokio::test]
    async fn アップロードに失敗したら_成功は出ない() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_in(&dir, "a.png");

        let (_, outcomes) = run_all(vec![upload_action(&path, "a.png")], true).await;

        assert_eq!(
            outcomes,
            vec![Outcome::UploadFailed {
                path,
                target: t("a.png"),
                reason: "だめでした".to_string(),
            }]
        );
    }

    #[tokio::test]
    async fn リネームは_削除してからアップロードの順に実行される() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_in(&dir, "new.png");

        let actions = vec![
            Action::Delete {
                target: t("old.png"),
            },
            upload_action(&path, "new.png"),
        ];
        let (calls, outcomes) = run_all(actions, false).await;

        assert_eq!(calls, vec!["delete b/old.png", "put b/new.png image/png"]);
        assert_eq!(
            outcomes,
            vec![
                Outcome::Deleted {
                    target: t("old.png")
                },
                Outcome::Uploaded {
                    path,
                    target: t("new.png")
                },
            ]
        );
    }

    #[tokio::test]
    async fn 同じキーを削除してからアップロードしても_順番は入れ替わらない() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_in(&dir, "a.png");

        let actions = vec![
            Action::Delete { target: t("a.png") },
            upload_action(&path, "a.png"),
        ];
        let (calls, _) = run_all(actions, false).await;

        assert_eq!(calls, vec!["delete b/a.png", "put b/a.png image/png"]);
    }

    #[tokio::test]
    async fn 同じキーへのアップロードが続けて届いたら_1回にまとめる() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_in(&dir, "a.png");

        // 1回の保存で、作成と変更が別々に届いた場合
        let actions = vec![upload_action(&path, "a.png"), upload_action(&path, "a.png")];
        let (calls, outcomes) = run_all(actions, false).await;

        assert_eq!(calls, vec!["put b/a.png image/png"]);
        assert_eq!(
            outcomes,
            vec![Outcome::Uploaded {
                path,
                target: t("a.png")
            }]
        );
    }

    #[tokio::test]
    async fn 別のキーへのアップロードは_まとめない() {
        let dir = tempfile::tempdir().unwrap();
        let a = file_in(&dir, "a.png");
        let b = file_in(&dir, "b.jpg");

        let actions = vec![upload_action(&a, "a.png"), upload_action(&b, "b.jpg")];
        let (calls, _) = run_all(actions, false).await;

        assert_eq!(
            calls,
            vec!["put b/a.png image/png", "put b/b.jpg image/jpeg"]
        );
    }

    #[tokio::test]
    async fn アップロードのあとに削除が控えていたら_削除だけ実行する() {
        let dir = tempfile::tempdir().unwrap();
        let path = file_in(&dir, "a.png");

        let actions = vec![
            upload_action(&path, "a.png"),
            Action::Delete { target: t("a.png") },
        ];
        let (calls, outcomes) = run_all(actions, false).await;

        assert_eq!(calls, vec!["delete b/a.png"]);
        assert_eq!(outcomes, vec![Outcome::Deleted { target: t("a.png") }]);
    }

    #[tokio::test]
    async fn ファイルがもう無ければ_アップロードせずにスキップする() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone.png");

        let (calls, outcomes) = run_all(vec![upload_action(&path, "gone.png")], false).await;

        assert_eq!(calls, Vec::<String>::new());
        assert_eq!(outcomes, vec![Outcome::Skipped { path }]);
    }
}
