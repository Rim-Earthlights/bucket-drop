//! 設定の型と、その検証。要件メモの C-1 に対応する。
//!
//! 設定ファイル（TOML）は、まず `RawConfig`（書かれていたままの値）として読み込まれる。
//! それを `validate` で確かめて、アプリが使う `Config` に変える。
//!
//! ```text
//!  設定ファイル ──（config_file.rs が読む）──▶ RawConfig ──validate()──▶ Config
//!                                             書かれていたまま         確かめた後の値
//! ```
//!
//! 2段階に分けているのは、「ファイルを読む」（失敗しうる入出力）と
//! 「値が正しいか確かめる」（純粋なロジック）を別々にテストできるようにするため。

use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

/// `debounce_ms` を書かなかったときの値。
pub const DEFAULT_DEBOUNCE_MS: u64 = 800;
/// `debounce_ms` に書ける最小の値。
pub const MIN_DEBOUNCE_MS: u64 = 100;
/// `debounce_ms` に書ける最大の値。
pub const MAX_DEBOUNCE_MS: u64 = 10_000;

/// 設定ファイルに書かれていたままの値。
///
/// どの項目も、書かれていなければ None になる。
/// `#[derive(Deserialize)]` を付けると、TOML からこの構造体を作るコードを serde が自動で用意する
/// （C# の `JsonSerializer.Deserialize<T>` に当たる）。
#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
// 知らない項目名（書き間違いなど）があったら、黙って無視せずにエラーにする
#[serde(deny_unknown_fields)]
pub struct RawConfig {
    /// 監視するフォルダ。
    pub watch_root: Option<String>,
    /// AWS のプロファイル名。
    pub profile: Option<String>,
    /// 連続する変更をまとめる待ち時間（ミリ秒）。
    pub debounce_ms: Option<u64>,
}

/// 確かめた後の設定。アプリはこちらを使う。
#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    /// 監視するフォルダ（C-1）。実際に存在するかは、ここでは確かめていない。
    pub watch_root: PathBuf,
    /// AWS のプロファイル名（A-2）。None なら SDK の既定を使う。
    pub profile: Option<String>,
    /// 連続する変更をまとめる待ち時間（W-3）。
    pub debounce: Duration,
}

/// 設定の値が正しくなかった理由。
#[derive(Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// `watch_root` が書かれていない、または空。
    MissingWatchRoot,
    /// `debounce_ms` が範囲の外。中身は、書かれていた値。
    DebounceOutOfRange(u64),
}

/// 書かれていたままの値を確かめて、`Config` にする。
///
/// 本体は Claude が書いた（利用者が「先に動かしたい」と希望したため。2026-12-10）。
/// 課題として書いてみたいときは、本体を `todo!()` に戻せばよい（課題の版はコミット `83515bd`）。
///
/// ルール:
///   | 項目          | 書かれていた値                         | 結果                                   |
///   |---------------|----------------------------------------|----------------------------------------|
///   | `watch_root`  | 無い、または空（空白だけも含む）       | `Err(MissingWatchRoot)`                |
///   |               | それ以外                               | 前後の空白を取り除いて `PathBuf` にする |
///   | `profile`     | 無い、または空（空白だけも含む）       | `None`                                 |
///   |               | それ以外                               | 前後の空白を取り除いて `Some(String)`   |
///   | `debounce_ms` | 無い                                   | `DEFAULT_DEBOUNCE_MS` を使う           |
///   |               | `MIN_DEBOUNCE_MS`〜`MAX_DEBOUNCE_MS`（両端を含む） | その値を `Duration` にする |
///   |               | 範囲の外                               | `Err(DebounceOutOfRange(その値))`      |
///
///   エラーが2つあるときは、`watch_root` のエラーを先に返す。
///
/// ヒント:
///   - `str::trim` … 前後の空白を取り除いた `&str` を返す（元の文字列の一部を指す参照で、新しく作るわけではない）
///   - `str::is_empty` … 空かどうか
///   - `Option::map` … 中身があるときだけ変換する
///   - `Option::filter` … 中身が条件に合わないとき、None に変える。クロージャには中身への参照が渡る
///   - `Option::ok_or` と `?` … None をエラーに変えて早期 return する（mapping.rs で使った）
///   - `Option::unwrap_or` … 中身が無いときの値を指定する（content_type.rs で使った）
///   - 範囲は `MIN..=MAX` と書く（`=` を付けると、右端を含む）。`(範囲).contains(&値)` で、入っているかを調べられる
///   - `PathBuf::from(文字列)`、`Duration::from_millis(ミリ秒)`
///   - `Option<String>` から `&str` を借りたいときは `Option::as_deref`（`Option<&str>` になる）
///
/// 考えてみてほしいこと:
///   `raw` を `&RawConfig`（借用）ではなく `RawConfig`（所有）で受け取っている。
///   `raw.watch_root` を取り出して使ったあとでも、`raw.profile` はまだ使える。
///   構造体の一部だけを移動させたとき、残りのフィールドと、`raw` 全体はどうなるのか？
///   （試しに、最後に `println!("{raw:?}")` を足してコンパイルすると、コンパイラが教えてくれます。）
pub fn validate(raw: RawConfig) -> Result<Config, ConfigError> {
    // 空白だけの値は「書かれていない」と同じに扱う
    let watch_root = raw
        .watch_root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(ConfigError::MissingWatchRoot)?;

    let profile = raw
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let debounce_ms = raw.debounce_ms.unwrap_or(DEFAULT_DEBOUNCE_MS);
    if !(MIN_DEBOUNCE_MS..=MAX_DEBOUNCE_MS).contains(&debounce_ms) {
        return Err(ConfigError::DebounceOutOfRange(debounce_ms));
    }

    Ok(Config {
        watch_root: PathBuf::from(watch_root),
        profile,
        debounce: Duration::from_millis(debounce_ms),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// テスト用の `RawConfig` を作る。
    fn raw(watch_root: Option<&str>, profile: Option<&str>, debounce_ms: Option<u64>) -> RawConfig {
        RawConfig {
            watch_root: watch_root.map(str::to_string),
            profile: profile.map(str::to_string),
            debounce_ms,
        }
    }

    #[test]
    fn すべて書いてあれば_そのまま使う() {
        let result = validate(raw(Some(r"D:\share"), Some("bucket-drop"), Some(500)));
        assert_eq!(
            result,
            Ok(Config {
                watch_root: PathBuf::from(r"D:\share"),
                profile: Some("bucket-drop".to_string()),
                debounce: Duration::from_millis(500),
            })
        );
    }

    #[test]
    fn 監視フォルダだけ書いてあれば_ほかは既定の値になる() {
        let result = validate(raw(Some(r"D:\share"), None, None));
        assert_eq!(
            result,
            Ok(Config {
                watch_root: PathBuf::from(r"D:\share"),
                profile: None,
                debounce: Duration::from_millis(DEFAULT_DEBOUNCE_MS),
            })
        );
    }

    // --- watch_root ---

    #[test]
    fn 監視フォルダが無ければ_エラー() {
        assert_eq!(validate(raw(None, None, None)), Err(ConfigError::MissingWatchRoot));
    }

    #[test]
    fn 監視フォルダが空なら_エラー() {
        assert_eq!(validate(raw(Some(""), None, None)), Err(ConfigError::MissingWatchRoot));
    }

    #[test]
    fn 監視フォルダが空白だけなら_エラー() {
        assert_eq!(validate(raw(Some("   "), None, None)), Err(ConfigError::MissingWatchRoot));
    }

    #[test]
    fn 監視フォルダの前後の空白は取り除く() {
        let config = validate(raw(Some(r"  D:\share  "), None, None)).unwrap();
        assert_eq!(config.watch_root, PathBuf::from(r"D:\share"));
    }

    #[test]
    fn 監視フォルダの途中の空白と日本語は残す() {
        let config = validate(raw(Some(r"D:\共有 フォルダ\share"), None, None)).unwrap();
        assert_eq!(config.watch_root, PathBuf::from(r"D:\共有 フォルダ\share"));
    }

    // --- profile ---

    #[test]
    fn プロファイルが空なら_none() {
        let config = validate(raw(Some(r"D:\share"), Some(""), None)).unwrap();
        assert_eq!(config.profile, None);
    }

    #[test]
    fn プロファイルが空白だけなら_none() {
        let config = validate(raw(Some(r"D:\share"), Some("  "), None)).unwrap();
        assert_eq!(config.profile, None);
    }

    #[test]
    fn プロファイルの前後の空白は取り除く() {
        let config = validate(raw(Some(r"D:\share"), Some(" bucket-drop "), None)).unwrap();
        assert_eq!(config.profile, Some("bucket-drop".to_string()));
    }

    // --- debounce_ms ---

    #[test]
    fn 待ち時間は_範囲の両端を含む() {
        let min = validate(raw(Some(r"D:\share"), None, Some(MIN_DEBOUNCE_MS))).unwrap();
        assert_eq!(min.debounce, Duration::from_millis(MIN_DEBOUNCE_MS));

        let max = validate(raw(Some(r"D:\share"), None, Some(MAX_DEBOUNCE_MS))).unwrap();
        assert_eq!(max.debounce, Duration::from_millis(MAX_DEBOUNCE_MS));
    }

    #[test]
    fn 待ち時間が小さすぎれば_エラー() {
        let result = validate(raw(Some(r"D:\share"), None, Some(MIN_DEBOUNCE_MS - 1)));
        assert_eq!(result, Err(ConfigError::DebounceOutOfRange(MIN_DEBOUNCE_MS - 1)));
    }

    #[test]
    fn 待ち時間が大きすぎれば_エラー() {
        let result = validate(raw(Some(r"D:\share"), None, Some(MAX_DEBOUNCE_MS + 1)));
        assert_eq!(result, Err(ConfigError::DebounceOutOfRange(MAX_DEBOUNCE_MS + 1)));
    }

    #[test]
    fn 待ち時間が_0_なら_エラー() {
        let result = validate(raw(Some(r"D:\share"), None, Some(0)));
        assert_eq!(result, Err(ConfigError::DebounceOutOfRange(0)));
    }

    // --- エラーの順番 ---

    #[test]
    fn エラーが2つあれば_監視フォルダのエラーを先に返す() {
        let result = validate(raw(None, None, Some(0)));
        assert_eq!(result, Err(ConfigError::MissingWatchRoot));
    }
}
