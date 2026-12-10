//! 設定ファイルの読み込み。要件メモの C-2（置き場所）と C-3（無いときはひな形を作る）に対応する。
//!
//! ここは入出力（ファイルを読む、作る、フォルダがあるか調べる）を担当する。
//! 値の確かめ方は `config::validate` に任せている。

use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::config::{Config, ConfigError, MAX_DEBOUNCE_MS, MIN_DEBOUNCE_MS, RawConfig, validate};

/// `%APPDATA%` の下に作る、このアプリ用のフォルダの名前。
pub const APP_DIR_NAME: &str = "bucket-drop";
/// 設定ファイルの名前。
pub const FILE_NAME: &str = "config.toml";

/// 設定ファイルが無いときに作るひな形。
///
/// `watch_root` を空にしてあるので、編集せずに起動すると「監視フォルダが書かれていません」になる。
/// TOML では、シングルクォートで囲んだ文字列は `\` をそのまま書ける（Windows のパス向き）。
pub const TEMPLATE: &str = r#"# bucket-drop の設定ファイル
# 書き換えたら、アプリを起動し直してください。

# 監視するフォルダ（必須）。
# このフォルダの直下にあるフォルダの名前が、バケット名になります。
#   例: watch_root = 'D:\share'
#       D:\share\my-bucket\2026\a.png  →  s3://my-bucket/2026/a.png
# パスはシングルクォート（'）で囲んでください。\ をそのまま書けます。
watch_root = ''

# AWS のプロファイル名（~/.aws/credentials の [ ] の中の名前）。
# 空にすると、default を使います。
profile = ""

# 連続して起きた変更をまとめる待ち時間（ミリ秒）。100〜10000。
debounce_ms = 800
"#;

/// `load` の結果。
#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    /// 設定を読み込めた。
    Config(Config),
    /// 設定ファイルが無かったので、ひな形を作った。アプリは場所を知らせて終了する（C-3）。
    TemplateCreated,
}

/// 設定を読み込めなかった理由。`{}` で表示すると、利用者に見せる文になる。
#[derive(Debug)]
pub enum LoadError {
    /// 環境変数 APPDATA が無く、設定ファイルの場所を決められない。
    NoAppData,
    /// ファイルの読み書きに失敗した。
    Io { path: PathBuf, source: std::io::Error },
    /// TOML として読めなかった（書き方の間違い、知らない項目名など）。
    Parse { path: PathBuf, message: String },
    /// 値が正しくなかった。
    Invalid { path: PathBuf, error: ConfigError },
    /// 監視フォルダが存在しない（C-3）。
    WatchRootNotFound { watch_root: PathBuf },
}

// `Display` を実装すると、`{}` や `to_string()` で文にできる。C# の `ToString()` の override に当たる。
impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::NoAppData => {
                write!(f, "設定ファイルの場所を決められません（環境変数 APPDATA がありません）")
            }
            LoadError::Io { path, source } => {
                write!(f, "設定ファイルを読み書きできません: {}（{source}）", path.display())
            }
            LoadError::Parse { path, message } => {
                write!(f, "設定ファイルの書き方に間違いがあります: {}\n{message}", path.display())
            }
            LoadError::Invalid { path, error } => {
                let reason = match error {
                    ConfigError::MissingWatchRoot => {
                        "監視フォルダ（watch_root）が書かれていません".to_string()
                    }
                    ConfigError::DebounceOutOfRange(value) => format!(
                        "debounce_ms は {MIN_DEBOUNCE_MS}〜{MAX_DEBOUNCE_MS} で指定してください（今の値: {value}）"
                    ),
                };
                write!(f, "{reason}: {}", path.display())
            }
            LoadError::WatchRootNotFound { watch_root } => {
                write!(f, "監視フォルダが見つかりません: {}", watch_root.display())
            }
        }
    }
}

impl std::error::Error for LoadError {}

/// 設定ファイルの既定の場所（`%APPDATA%\bucket-drop\config.toml`）。
pub fn default_path() -> Result<PathBuf, LoadError> {
    // var_os は、環境変数を OsString で返す。値が UTF-8 でなくても失敗しない
    let appdata = std::env::var_os("APPDATA").ok_or(LoadError::NoAppData)?;
    Ok(PathBuf::from(appdata).join(APP_DIR_NAME).join(FILE_NAME))
}

/// `path` の設定ファイルを読み込む。無ければ、ひな形を作る（C-3）。
pub fn load(path: &Path) -> Result<Loaded, LoadError> {
    // map_err の中で使う小さなクロージャ。io::Error に「どのファイルか」を添えて LoadError にする
    let io_error = |source| LoadError::Io {
        path: path.to_path_buf(),
        source,
    };

    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(io_error)?;
            }
            std::fs::write(path, TEMPLATE).map_err(io_error)?;
            return Ok(Loaded::TemplateCreated);
        }
        Err(e) => return Err(io_error(e)),
    };

    let raw = parse(&text).map_err(|message| LoadError::Parse {
        path: path.to_path_buf(),
        message,
    })?;
    let config = validate(raw).map_err(|error| LoadError::Invalid {
        path: path.to_path_buf(),
        error,
    })?;

    if !config.watch_root.is_dir() {
        return Err(LoadError::WatchRootNotFound {
            watch_root: config.watch_root,
        });
    }
    Ok(Loaded::Config(config))
}

/// TOML の文字列を `RawConfig` にする。失敗したら、利用者に見せる説明（行番号つき）を返す。
fn parse(text: &str) -> Result<RawConfig, String> {
    // メモ帳などは、ファイルの先頭に目印（BOM）を付けることがある。TOML としては余計なので取り除く
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    toml::from_str(text).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_DEBOUNCE_MS;
    use std::time::Duration;

    // --- parse（validate が未実装でも通る） ---

    #[test]
    fn すべての項目を読める() {
        let raw = parse("watch_root = 'D:\\share'\nprofile = \"bucket-drop\"\ndebounce_ms = 500\n").unwrap();
        assert_eq!(
            raw,
            RawConfig {
                watch_root: Some(r"D:\share".to_string()),
                profile: Some("bucket-drop".to_string()),
                debounce_ms: Some(500),
            }
        );
    }

    #[test]
    fn 書かれていない項目は_none() {
        assert_eq!(parse("").unwrap(), RawConfig::default());
    }

    #[test]
    fn ひな形は_そのまま読める() {
        let raw = parse(TEMPLATE).unwrap();
        assert_eq!(
            raw,
            RawConfig {
                watch_root: Some(String::new()),
                profile: Some(String::new()),
                debounce_ms: Some(DEFAULT_DEBOUNCE_MS),
            }
        );
    }

    #[test]
    fn 先頭の_bom_は無視する() {
        let raw = parse("\u{feff}watch_root = 'D:\\share'\n").unwrap();
        assert_eq!(raw.watch_root, Some(r"D:\share".to_string()));
    }

    #[test]
    fn 知らない項目名は_エラー() {
        let message = parse("watch_rooot = 'D:\\share'\n").unwrap_err();
        assert!(message.contains("watch_rooot"), "項目名が説明に入っていない: {message}");
    }

    #[test]
    fn ダブルクォートのパスで円記号を使うと_エラー() {
        // "D:\share" の \s は TOML では不正なエスケープ。ひな形でシングルクォートを勧めている理由
        assert!(parse("watch_root = \"D:\\share\"\n").is_err());
    }

    // --- load ---

    #[test]
    fn ファイルが無ければ_フォルダごとひな形を作る() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bucket-drop").join(FILE_NAME);

        let result = load(&path).unwrap();

        assert_eq!(result, Loaded::TemplateCreated);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), TEMPLATE);
    }

    #[test]
    fn 書き方の間違いは_parse_エラー() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, "watch_root = \n").unwrap();

        let error = load(&path).unwrap_err();
        assert!(matches!(error, LoadError::Parse { .. }), "{error:?}");
    }

    // --- load（ここから下は validate の実装が要る） ---

    /// `watch_root` を書いた設定ファイルを作って、そのパスを返す。
    fn write_config(dir: &Path, watch_root: &Path, rest: &str) -> PathBuf {
        let path = dir.join(FILE_NAME);
        std::fs::write(&path, format!("watch_root = '{}'\n{rest}", watch_root.display())).unwrap();
        path
    }

    #[test]
    fn 正しい設定を読み込める() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("share");
        std::fs::create_dir(&root).unwrap();
        let path = write_config(dir.path(), &root, "profile = \"bucket-drop\"\n");

        let result = load(&path).unwrap();

        assert_eq!(
            result,
            Loaded::Config(Config {
                watch_root: root,
                profile: Some("bucket-drop".to_string()),
                debounce: Duration::from_millis(DEFAULT_DEBOUNCE_MS),
            })
        );
    }

    #[test]
    fn ひな形のままなら_監視フォルダが書かれていないエラー() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, TEMPLATE).unwrap();

        let error = load(&path).unwrap_err();
        assert!(
            matches!(error, LoadError::Invalid { error: ConfigError::MissingWatchRoot, .. }),
            "{error:?}"
        );
    }

    #[test]
    fn 監視フォルダが存在しなければ_エラー() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("no-such-folder");
        let path = write_config(dir.path(), &root, "");

        let error = load(&path).unwrap_err();
        assert!(matches!(error, LoadError::WatchRootNotFound { .. }), "{error:?}");
    }

    #[test]
    fn 監視フォルダがファイルなら_エラー() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("a.txt");
        std::fs::write(&root, b"x").unwrap();
        let path = write_config(dir.path(), &root, "");

        let error = load(&path).unwrap_err();
        assert!(matches!(error, LoadError::WatchRootNotFound { .. }), "{error:?}");
    }

    #[test]
    fn エラーの文には_直し方が分かる情報が入る() {
        let text = LoadError::Invalid {
            path: PathBuf::from(r"C:\x\config.toml"),
            error: ConfigError::DebounceOutOfRange(5),
        }
        .to_string();
        assert!(text.contains("debounce_ms") && text.contains("100") && text.contains('5'), "{text}");
    }
}
