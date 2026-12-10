//! 通知に出す文を作る。要件メモの U-3 に対応する。
//!
//! ここは「何を表示するか」だけを決める純粋なロジック。実際に Windows の通知を出すのは
//! `uploader-tray` 側（toast.rs）の仕事で、ここで作った `Notice` をそのまま渡す。
//!
//! ```text
//!  Outcome ──notice_for()──▶ Option<Notice> ──（uploader-tray の toast.rs）──▶ Windows の通知
//!  処理の結果                 表示する文（None なら通知しない）
//! ```

use std::path::Path;

use crate::mapping::MapError;
use crate::worker::Outcome;

/// 通知に出す「失敗の理由」の最大の文字数。これより長ければ切り詰める。
pub const REASON_MAX_CHARS: usize = 80;

/// 1つの通知に表示する内容。
#[derive(Debug, PartialEq, Eq)]
pub struct Notice {
    /// 1行目（太字で表示される）。何が起きたか。
    pub title: String,
    /// 2行目。たいていはファイル名。
    pub text: String,
    /// 3行目。失敗の理由など。無ければ表示しない。
    pub detail: Option<String>,
}

/// 長い理由の文を、通知に収まる1行に縮める。
///
/// 本体は Claude が書いた（2026-12-10）。課題の版はコミット `83515bd`。
///
/// AWS SDK のエラーは、何行にもわたる長い英語の文になることがある。通知には先頭だけを出す
/// （全文はログに残る）。
///
/// ルール（この順番で）:
///   1. 最初の行だけを使う（最初の改行より前）。空の文字列なら、空のまま。
///   2. 前後の空白を取り除く。
///   3. **文字数**が `max_chars` 以下なら、そのまま返す。
///   4. 超えていたら、先頭の `max_chars` 文字に `…` を付けて返す。
///
///   数えるのは文字数で、バイト数ではない。「あ」は1文字だが、UTF-8 では3バイトある。
///
/// ヒント:
///   - `str::lines` … 行ごとに分けるイテレータ。`\n` でも `\r\n`（Windows の改行）でも分けてくれる
///   - イテレータの `next` … 最初の1つを `Option` で返す
///   - `str::chars` … 1文字ずつ返すイテレータ。`count()` で文字数、`take(n)` で先頭の n 個
///   - `chars()` の結果は `collect::<String>()` で `String` にまとめられる（`collect` は Vec 以外も作れる）
///   - `str::len` は**バイト数**を返す。文字数ではないので注意
///   - `&s[..n]` という切り出し方もあるが、n はバイト位置。日本語の文字の途中を指すと、
///     実行時にパニックする（コンパイルは通ってしまう）。下のテストに、それを確かめるものがある
///   - 文字列をつなぐのは `format!`
///
/// 考えてみてほしいこと:
///   `content_type` は `&'static str` を返せた。この関数は `String` を返している。
///   ルール3（そのまま返す）だけなら、引数の一部を指す `&str` を返すこともできる。
///   では、ルール4（`…` を付ける）の結果は、なぜ `&str` では返せないのか？
///   その文字列は、どこに置かれていて、誰が持ち主なのかを考えてみてください。
pub fn summarize(reason: &str, max_chars: usize) -> String {
    let first = reason.lines().next().unwrap_or("").trim();
    if first.chars().count() <= max_chars {
        first.to_string()
    } else {
        // バイト位置ではなく文字単位で切るので、日本語の途中でパニックしない
        let head: String = first.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

/// 処理の結果から、通知の内容を作る。通知しないものは None。
///
/// 本体は Claude が書いた（2026-12-10）。課題の版はコミット `83515bd`。
///
/// ルール:
///   | Outcome        | title                      | text                             | detail                          |
///   |----------------|----------------------------|----------------------------------|---------------------------------|
///   | `Uploaded`     | `アップロード完了`         | `path` のファイル名              | なし                            |
///   | `Deleted`      | `削除完了`                 | キーの、最後の `/` より後ろ      | なし                            |
///   | `UploadFailed` | `アップロード失敗`         | `path` のファイル名              | 理由を `summarize` したもの     |
///   | `DeleteFailed` | `削除失敗`                 | キーの、最後の `/` より後ろ      | 理由を `summarize` したもの     |
///   | `Warned`       | `アップロードできません`   | `path` のファイル名              | 下の表の文                      |
///   | `AuthFailed`   | `AWS の認証に失敗しました` | 理由を `summarize` したもの      | なし                            |
///   | `Skipped`      | （通知しない。None を返す）|                                  |                                 |
///
///   `summarize` に渡す文字数は、どれも `REASON_MAX_CHARS`。
///   キーに `/` が無ければ（例: `a.png`）、キー全体を使う。
///
///   `Warned` の detail:
///   | 理由（MapError）  | 文                                             |
///   |-------------------|------------------------------------------------|
///   | `NoBucketFolder`  | `バケット名のフォルダの中に置いてください`     |
///   | それ以外          | `ファイルの名前と場所を確認してください`       |
///
/// ヒント:
///   - `outcome` は参照（`&Outcome`）。`match outcome { Outcome::Uploaded { path, target } => ... }` と書くと、
///     `path` や `target` も参照（`&PathBuf`、`&S3Target`）として取り出される。中身は移動しない
///   - `Notice` のフィールドは `String`。`&str` からは `to_string()` で作る
///   - ファイル名を取り出す部分は、下の `file_name_of` を使ってよい（用意してある）
///   - `str::rsplit` … 後ろから区切るイテレータ。`"a/b/c".rsplit('/')` の最初の要素は `"c"`。
///     区切り文字が無いときは、文字列全体が最初の要素になる
///   - 使わないフィールドは `..` で省ける
///   - 同じ形の `Notice` を何度も書くことになる。小さな関数にまとめるかどうかは、書いてみてから決めてよい
pub fn notice_for(outcome: &Outcome) -> Option<Notice> {
    let notice = match outcome {
        Outcome::Uploaded { path, .. } => make("アップロード完了", file_name_of(path), None),
        Outcome::Deleted { target } => make("削除完了", last_segment(&target.key), None),
        Outcome::UploadFailed { path, reason, .. } => make(
            "アップロード失敗",
            file_name_of(path),
            Some(summarize(reason, REASON_MAX_CHARS)),
        ),
        Outcome::DeleteFailed { target, reason } => make(
            "削除失敗",
            last_segment(&target.key),
            Some(summarize(reason, REASON_MAX_CHARS)),
        ),
        Outcome::Warned { path, reason } => {
            let detail = match reason {
                MapError::NoBucketFolder => "バケット名のフォルダの中に置いてください",
                _ => "ファイルの名前と場所を確認してください",
            };
            make("アップロードできません", file_name_of(path), Some(detail.to_string()))
        }
        Outcome::AuthFailed { reason } => {
            make("AWS の認証に失敗しました", summarize(reason, REASON_MAX_CHARS), None)
        }
        Outcome::Skipped { .. } => return None,
    };
    Some(notice)
}

/// `Notice` を組み立てる。
fn make(title: &str, text: String, detail: Option<String>) -> Notice {
    Notice {
        title: title.to_string(),
        text,
        detail,
    }
}

/// キーの、最後の `/` より後ろ。`/` が無ければキー全体。
fn last_segment(key: &str) -> String {
    key.rsplit('/').next().unwrap_or(key).to_string()
}

/// `path` のファイル名の部分を `String` で返す。取り出せないときは、パス全体を返す。
///
/// `to_string_lossy` は、UTF-8 として読めない文字が混じっていても失敗せず、
/// その部分を `�` に置き換えた文字列を返す。表示用なので、失敗させるより読める形で出すほうがよい。
fn file_name_of(path: &Path) -> String {
    match path.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapping::S3Target;
    use std::path::PathBuf;

    // --- その1: summarize ---

    #[test]
    fn 短い文は_そのまま() {
        assert_eq!(summarize("だめでした", 80), "だめでした");
    }

    #[test]
    fn 複数行なら_最初の行だけ() {
        assert_eq!(summarize("1行目\n2行目\n3行目", 80), "1行目");
    }

    #[test]
    fn windows_の改行でも_最初の行だけ() {
        assert_eq!(summarize("1行目\r\n2行目", 80), "1行目");
    }

    #[test]
    fn 前後の空白は取り除く() {
        assert_eq!(summarize("  Access Denied  \n  next", 80), "Access Denied");
    }

    #[test]
    fn 空の文字列は_空のまま() {
        assert_eq!(summarize("", 80), "");
    }

    #[test]
    fn 長い英語は_切り詰めて_三点リーダーを付ける() {
        assert_eq!(summarize("abcdefghij", 4), "abcd…");
    }

    #[test]
    fn 長い日本語も_文字数で切る() {
        // 「あ」は3バイト。バイト位置で切ると、文字の途中になってパニックする
        assert_eq!(summarize("あいうえおかきくけこ", 4), "あいうえ…");
    }

    #[test]
    fn 日本語と英語が混ざっていても_文字数で切る() {
        assert_eq!(summarize("アップロード（PutObject）: Access Denied", 7), "アップロード（…");
    }

    #[test]
    fn ちょうど上限の長さなら_切らない() {
        assert_eq!(summarize("あいうえ", 4), "あいうえ");
        assert_eq!(summarize("abcd", 4), "abcd");
    }

    #[test]
    fn 切るのは_最初の行を取り出したあと() {
        // 1行目は短いので、2行目がどれだけ長くても切られない
        assert_eq!(summarize("短い\nとても長い2行目とても長い2行目", 4), "短い");
    }

    // --- その2: notice_for ---

    fn t(key: &str) -> S3Target {
        S3Target {
            bucket: "b".to_string(),
            key: key.to_string(),
        }
    }

    fn notice(title: &str, text: &str, detail: Option<&str>) -> Option<Notice> {
        Some(Notice {
            title: title.to_string(),
            text: text.to_string(),
            detail: detail.map(str::to_string),
        })
    }

    #[test]
    fn アップロード完了は_ファイル名を出す() {
        let outcome = Outcome::Uploaded {
            path: PathBuf::from(r"D:\share\b\2026\日本語 ファイル.jpg"),
            target: t("2026/日本語 ファイル.jpg"),
        };
        assert_eq!(notice_for(&outcome), notice("アップロード完了", "日本語 ファイル.jpg", None));
    }

    #[test]
    fn 削除完了は_キーの最後の部分を出す() {
        let outcome = Outcome::Deleted { target: t("2026/11/a.png") };
        assert_eq!(notice_for(&outcome), notice("削除完了", "a.png", None));
    }

    #[test]
    fn キーに区切りが無ければ_キー全体を出す() {
        let outcome = Outcome::Deleted { target: t("a.png") };
        assert_eq!(notice_for(&outcome), notice("削除完了", "a.png", None));
    }

    #[test]
    fn アップロード失敗は_ファイル名と理由を出す() {
        let outcome = Outcome::UploadFailed {
            path: PathBuf::from(r"D:\share\b\a.png"),
            target: t("a.png"),
            reason: "アップロード（PutObject）: Access Denied [AccessDenied]".to_string(),
        };
        assert_eq!(
            notice_for(&outcome),
            notice(
                "アップロード失敗",
                "a.png",
                Some("アップロード（PutObject）: Access Denied [AccessDenied]")
            )
        );
    }

    #[test]
    fn 失敗の理由が長ければ_切り詰める() {
        let long = "あ".repeat(REASON_MAX_CHARS + 20);
        let outcome = Outcome::DeleteFailed {
            target: t("2026/a.png"),
            reason: format!("{long}\n2行目"),
        };

        let expected = format!("{}…", "あ".repeat(REASON_MAX_CHARS));
        assert_eq!(notice_for(&outcome), notice("削除失敗", "a.png", Some(&expected)));
    }

    #[test]
    fn バケットのフォルダに入っていない警告() {
        let outcome = Outcome::Warned {
            path: PathBuf::from(r"D:\share\x.png"),
            reason: MapError::NoBucketFolder,
        };
        assert_eq!(
            notice_for(&outcome),
            notice("アップロードできません", "x.png", Some("バケット名のフォルダの中に置いてください"))
        );
    }

    #[test]
    fn それ以外の警告() {
        let outcome = Outcome::Warned {
            path: PathBuf::from(r"D:\share\b\x.png"),
            reason: MapError::InvalidUnicode,
        };
        assert_eq!(
            notice_for(&outcome),
            notice("アップロードできません", "x.png", Some("ファイルの名前と場所を確認してください"))
        );
    }

    #[test]
    fn 認証の失敗は_理由の最初の行を出す() {
        let outcome = Outcome::AuthFailed {
            reason: "プロファイル bucket-drop の認証情報を読み込めませんでした\n細かい説明".to_string(),
        };
        assert_eq!(
            notice_for(&outcome),
            notice(
                "AWS の認証に失敗しました",
                "プロファイル bucket-drop の認証情報を読み込めませんでした",
                None
            )
        );
    }

    #[test]
    fn スキップは通知しない() {
        let outcome = Outcome::Skipped {
            path: PathBuf::from(r"D:\share\b\tmp.png"),
        };
        assert_eq!(notice_for(&outcome), None);
    }
}
