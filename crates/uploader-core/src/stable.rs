//! ファイルの書き込みが終わるのを待つ。要件メモの W-4 に対応する。
//!
//! ファイルが作られた直後は、まだ中身を書いている途中のことがある（大きいファイルのコピーなど）。
//! そのままアップロードすると、途中までの壊れたファイルが S3 に上がってしまう。
//!
//! 判定は次の2つで行う。両方を満たしたら「書き込みが終わった」とみなす。
//!   1. サイズと更新時刻が、`interval` をあけた2回の確認で変わっていない。
//!   2. ファイルを開ける。Windows では「ほかの誰も書き込み用に開いていない」ことまで確かめる。
//!      エクスプローラーのコピーは最初にサイズを確保してしまうので、1 だけでは見抜けないため。

use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime};

use tokio::time::Instant;

/// 待った結果、アップロードできなかった理由。
#[derive(Debug, PartialEq, Eq)]
pub enum WaitError {
    /// 待っている間にファイルが消えた（または最初から無かった）。
    Gone,
    /// `timeout` を過ぎても書き込みが終わらなかった（または開けないままだった）。
    Timeout,
}

/// `path` の書き込みが終わるまで待つ。
///
/// ここを実装するのが課題（その2）。先に下の `snapshot`（その1）を実装すること。
///
/// ルール（この順番で、繰り返す）:
///   1. `snapshot` で今の状態を調べる。`Err(Gone)` なら、そのまま返して終わる。
///   2. 今回が「開けた（Some）」で、しかも前回の結果と等しければ、`Ok(())` を返して終わる。
///   3. そうでなければ、今回の結果を「前回の結果」として覚える。
///   4. 期限（始めた時刻 + `timeout`）を過ぎていたら、`Err(Timeout)` を返して終わる。
///   5. `interval` だけ待って、1 に戻る。
///
///   最初の1回は「前回の結果」がまだ無い。だから、少なくとも `interval` 1回分は待つことになる。
///
/// ヒント:
///   - `async fn` の中では、ほかの `async fn` を `関数(...).await` で呼ぶ。C# / TypeScript の await と同じ読み方でよい
///   - `Result` を返す `async fn` は `関数(...).await?` と書ける（`.await` が先、`?` が後）
///   - `tokio::time::sleep(時間).await` … 待つ。待っている間、スレッドは止まらない
///   - `Instant::now()` … 今の時刻。`Instant + Duration` で「期限」を作れる。`Instant` 同士は `>=` で比べられる
///     （このファイルでは `tokio::time::Instant` を use してある）
///   - 「前回の結果」は `let mut` の変数に持つ。型は `Option<Snapshot>` がそのまま使える
///   - `Option<Snapshot>` 同士は `==` で比べられる（`Snapshot` に `PartialEq` を derive してあるため）
///   - `Option::is_some` … 中身があるかを bool で返す
///   - 繰り返しは `loop { ... }`。抜けるときは `return`
///
/// 考えてみてほしいこと:
///   ルール3で、今回の結果を「前回の結果」の変数に代入すると、今回の結果は移動（ムーブ）する。
///   その前に、ルール2で2つを `==` で比べている。比べたときには、なぜ移動が起きないのか？
///   `==` が引数をどう受け取っているか、調べてみてください（`PartialEq::eq` のシグネチャ）。
pub async fn wait_until_stable(
    path: &Path,
    interval: Duration,
    timeout: Duration,
) -> Result<(), WaitError> {
    let deadline = Instant::now() + timeout;
    let mut prev: Option<Snapshot> = None;

    loop {
        let current = snapshot(path).await?; // 1
        if current.is_some() && current == prev {
            return Ok(()); // 2
        } else {
            prev = current; // 3
        }
        if Instant::now() >= deadline {
            return Err(WaitError::Timeout); // 4
        }
        tokio::time::sleep(interval).await; // 5
    }
}

/// ある時点のファイルの状態。2回分を `==` で比べる。
#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    len: u64,
    modified: Option<SystemTime>,
}

/// 今の状態を調べる。
///
/// ここを実装するのが課題（その1）。
///
/// 戻り値の意味:
///   - `Ok(Some(..))` … 開けた。
///   - `Ok(None)` … ファイルはあるが、今は開けない（誰かが書いている最中）。
///   - `Err(Gone)` … ファイルが無い。
///
/// ルール:
///   1. `tokio::fs::metadata(path)` でメタデータ（サイズや更新時刻）を取る。
///      - 失敗の種類が「見つからない（NotFound）」なら `Err(Gone)`
///      - それ以外の失敗なら `Ok(None)`
///   2. 下の `open_unless_being_written(path)` で開いてみる。
///      - 開けたら `Ok(Some(Snapshot { .. }))`。中身は 1 のメタデータから作る
///      - 失敗の種類が NotFound なら `Err(Gone)`
///      - それ以外の失敗なら `Ok(None)`
///
/// ヒント:
///   - `tokio::fs::metadata(path).await` の型は `std::io::Result<Metadata>`。ふつうの Result なので match できる
///   - `Metadata::len` … サイズ（u64）
///   - `Metadata::modified` … 更新時刻を `io::Result<SystemTime>` で返す。`Result::ok` で `Option` にできる
///   - `std::io::Error::kind` … 失敗の種類（`ErrorKind`）を返す。`ErrorKind::NotFound` と `==` で比べられる
///   - match の腕には条件を足せる（マッチガード）。調べても見つけにくいので、関係ない題材で書き方だけ:
///     ```text
///     match "42".parse::<i32>() {
///         Ok(n) if n > 100 => println!("大きい"),   // Ok で、しかも n > 100 のときだけ
///         Ok(n) => println!("{n}"),                 // それ以外の Ok
///         Err(_) => println!("数字ではない"),
///     }
///     ```
///   - 今回は `?` で済ませられない。エラーの種類によって、返すものが `Err` だったり `Ok(None)` だったりするため
///   - 開けたファイルは使わない。変数に受けてそのままにしておけば、スコープを抜けるときに閉じられる
async fn snapshot(path: &Path) -> Result<Option<Snapshot>, WaitError> {
    let result = tokio::fs::metadata(path).await;

    let metadata = match result {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(WaitError::Gone),
        Err(_) => return Ok(None),
    };

    let file = open_unless_being_written(path).await;

    match file {
        Ok(_) => Ok(Some(Snapshot {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })),
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(WaitError::Gone),
        Err(_) => return Ok(None),
    }
}

/// 読み取り用に開く。Windows では、ほかのプロセスに「読み取りの共有」だけを許す。
///
/// - 誰かが書き込み用に開いている間は、「共有違反」で失敗する（＝まだ書いている最中）。
/// - 読んでいるだけのプロセス（ウイルス対策ソフト、画像のプレビューなど）がいても、開ける。
#[cfg(windows)]
async fn open_unless_being_written(path: &Path) -> std::io::Result<tokio::fs::File> {
    // Windows API の定数 FILE_SHARE_READ。0 にすると、読み取りの共有も許さない完全な排他になる
    const FILE_SHARE_READ: u32 = 1;
    tokio::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .await
}

/// Windows 以外には同じ仕組みが無いので、ふつうに開けるかだけを見る。
#[cfg(not(windows))]
async fn open_unless_being_written(path: &Path) -> std::io::Result<tokio::fs::File> {
    tokio::fs::File::open(path).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const INTERVAL: Duration = Duration::from_millis(30);

    /// ファイルの末尾に書き足す。
    /// 待つ側が確認のために一瞬だけ排他で開いているときは開けないので、少し待ってやり直す。
    fn append(path: &Path, data: &[u8]) {
        loop {
            match std::fs::OpenOptions::new().append(true).open(path) {
                Ok(mut f) => return f.write_all(data).unwrap(),
                Err(_) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    // --- その1: snapshot ---

    #[tokio::test]
    async fn snapshot_ファイルがあれば_サイズと更新時刻が入る() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, b"abc").unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().ok();

        let result = snapshot(&path).await;
        assert_eq!(result, Ok(Some(Snapshot { len: 3, modified })));
    }

    #[tokio::test]
    async fn snapshot_ファイルが無ければ_gone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nothing.png");

        assert_eq!(snapshot(&path).await, Err(WaitError::Gone));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn snapshot_書き込み用に開かれていたら_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, b"abc").unwrap();

        // 書き込み用に開いたままにする
        let _holder = std::fs::OpenOptions::new().write(true).open(&path).unwrap();

        assert_eq!(snapshot(&path).await, Ok(None));
    }

    // --- その2: wait_until_stable ---

    #[tokio::test]
    async fn 書き込みが終わっているファイルは_ok() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, b"abc").unwrap();

        let result = wait_until_stable(&path, INTERVAL, Duration::from_secs(5)).await;
        assert_eq!(result, Ok(()));
    }

    #[tokio::test]
    async fn ファイルが無ければ_gone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nothing.png");

        let result = wait_until_stable(&path, INTERVAL, Duration::from_secs(5)).await;
        assert_eq!(result, Err(WaitError::Gone));
    }

    #[tokio::test]
    async fn 待っている間に消えたら_gone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, b"abc").unwrap();

        // 別スレッドで、少しずつ書き足してから消す
        let writer_path = path.clone();
        let writer = std::thread::spawn(move || {
            for _ in 0..5 {
                std::thread::sleep(Duration::from_millis(10));
                append(&writer_path, b"x");
            }
            std::fs::remove_file(&writer_path).unwrap();
        });

        // 書き足しが続く間（約50ms）は安定しないように、確認の間隔を長めにする
        let result =
            wait_until_stable(&path, Duration::from_millis(200), Duration::from_secs(5)).await;
        writer.join().unwrap();
        assert_eq!(result, Err(WaitError::Gone));
    }

    #[tokio::test]
    async fn 書き込みが続いている間は待つ() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.mp4");
        std::fs::write(&path, b"").unwrap();

        // 別スレッドで、約 300ms かけて 10 バイト書く
        let writer_path = path.clone();
        let writer = std::thread::spawn(move || {
            for _ in 0..10 {
                append(&writer_path, b"x");
                std::thread::sleep(Duration::from_millis(30));
            }
        });

        // 確認の間隔（100ms）は、書き足しの間隔（30ms）より長い。
        // だから、書いている間は毎回サイズが変わって見える
        let result =
            wait_until_stable(&path, Duration::from_millis(100), Duration::from_secs(5)).await;
        let len_when_stable = std::fs::metadata(&path).unwrap().len();
        writer.join().unwrap();

        assert_eq!(result, Ok(()));
        assert_eq!(len_when_stable, 10, "書き終わる前に ok になっている");
    }

    #[tokio::test]
    async fn 書き込みが終わらなければ_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.mp4");
        std::fs::write(&path, b"").unwrap();

        let writer_path = path.clone();
        let writer = std::thread::spawn(move || {
            for _ in 0..40 {
                append(&writer_path, b"x");
                std::thread::sleep(Duration::from_millis(10));
            }
        });

        // 書き込みは約 400ms 続くが、150ms であきらめる
        let result =
            wait_until_stable(&path, Duration::from_millis(50), Duration::from_millis(150)).await;
        writer.join().unwrap();
        assert_eq!(result, Err(WaitError::Timeout));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn ほかで開かれている間は待つ() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, b"abc").unwrap();

        // 書き込み用に開いたまま 200ms 持ち続ける（サイズは変えない）
        let holder_path = path.clone();
        let holder = std::thread::spawn(move || {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&holder_path)
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));
            drop(f);
        });
        // スレッドがファイルを開くのを待つ
        std::thread::sleep(Duration::from_millis(50));

        let started = std::time::Instant::now();
        let result = wait_until_stable(&path, INTERVAL, Duration::from_secs(5)).await;
        holder.join().unwrap();

        assert_eq!(result, Ok(()));
        assert!(
            started.elapsed() >= Duration::from_millis(140),
            "開かれている間に ok になっている"
        );
    }
}
