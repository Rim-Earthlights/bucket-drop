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
/// 少なくとも `interval` 1回分は待つ（2回見比べる必要があるため）。
pub async fn wait_until_stable(path: &Path, interval: Duration, timeout: Duration) -> Result<(), WaitError> {
    let deadline = Instant::now() + timeout;
    // 前回の確認結果。None は「まだ確認していない」か「前回は開けなかった」。
    let mut last: Option<Snapshot> = None;

    loop {
        let now = snapshot(path).await?;
        // 今回開けて（Some）、しかも前回と同じなら、書き込みは終わっている
        if now.is_some() && now == last {
            return Ok(());
        }
        last = now;

        if Instant::now() >= deadline {
            return Err(WaitError::Timeout);
        }
        // sleep().await の間、このスレッドは止まらず、ほかの非同期処理に順番を譲る
        tokio::time::sleep(interval).await;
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
/// - `Ok(Some(..))` … 開けた。
/// - `Ok(None)` … ファイルはあるが、今は開けない（誰かが書いている最中）。
/// - `Err(Gone)` … ファイルが無い。
async fn snapshot(path: &Path) -> Result<Option<Snapshot>, WaitError> {
    let meta = match tokio::fs::metadata(path).await {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(WaitError::Gone),
        Err(_) => return Ok(None),
    };

    match open_unless_being_written(path).await {
        // 開けたファイルはここで drop され、すぐ閉じられる
        Ok(_file) => Ok(Some(Snapshot {
            len: meta.len(),
            modified: meta.modified().ok(),
        })),
        Err(e) if e.kind() == ErrorKind::NotFound => Err(WaitError::Gone),
        Err(_) => Ok(None),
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
    tokio::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).await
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
        let result = wait_until_stable(&path, Duration::from_millis(200), Duration::from_secs(5)).await;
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
        let result = wait_until_stable(&path, Duration::from_millis(100), Duration::from_secs(5)).await;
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
        let result = wait_until_stable(&path, Duration::from_millis(50), Duration::from_millis(150)).await;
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
            let f = std::fs::OpenOptions::new().write(true).open(&holder_path).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            drop(f);
        });
        // スレッドがファイルを開くのを待つ
        std::thread::sleep(Duration::from_millis(50));

        let started = std::time::Instant::now();
        let result = wait_until_stable(&path, INTERVAL, Duration::from_secs(5)).await;
        holder.join().unwrap();

        assert_eq!(result, Ok(()));
        assert!(started.elapsed() >= Duration::from_millis(140), "開かれている間に ok になっている");
    }
}
