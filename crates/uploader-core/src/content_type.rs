//! ファイルの拡張子から Content-Type を判定する。
//! 要件メモの S-2 に対応する。
//!
//! AWS CLI は Content-Type を自動で推測してくれたが、SDK は推測しない。
//! 設定し忘れると、公開 URL をブラウザで開いたときに画像が表示されず、ダウンロードになってしまう。

use std::path::Path;

/// 判定できなかったときに使う Content-Type。
const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";

/// `path` の拡張子から Content-Type を返す。
///
/// ここを実装するのが課題。下の tests がすべて通れば完成。
///
/// ルール:
///   | 拡張子          | Content-Type |
///   |-----------------|--------------|
///   | png             | image/png    |
///   | jpg, jpeg       | image/jpeg   |
///   | gif             | image/gif    |
///   | webp            | image/webp   |
///   | bmp             | image/bmp    |
///   | mp4             | video/mp4    |
///   | pdf             | application/pdf |
///   | svg             | image/svg+xml   |
///   | html, htm       | text/html; charset=utf-8  |
///   | txt             | text/plain; charset=utf-8 |
///   | md              | text/plain; charset=utf-8 |
///   | それ以外、なし  | DEFAULT_CONTENT_TYPE |
///
///   大文字と小文字は区別しない（`A.PNG` も `image/png`）。
///
/// ヒント:
///   - `Path::extension` … 拡張子を `Option<&OsStr>` で返す（mapping.rs でも使った）
///   - `OsStr::to_str`   … `&OsStr` を `Option<&str>` にする（これも mapping.rs で使った）
///   - `Option::and_then` … 「Option を返す関数」をつなげるときに使う。
///     `map` だと `Option<Option<&str>>` のように二重になってしまう
///   - `str::to_ascii_lowercase` … 小文字にした `String` を返す
///   - `match` は `&str` の文字列リテラルで分岐できる。`String` は直接は比べられないので、
///     `as_str()` で `&str` にしてから渡す
///   - `Option` の中身が無いときの値は、`Option::unwrap_or` などで指定するか、`match` で処理できる
///
/// 考えてみてほしいこと:
///   戻り値が `String` ではなく `&'static str` になっている。
///   実装の途中で作る小文字の `String` は、関数が終わると消える。
///   それなのに、なぜこの関数は `&str` を返せるのか？ 返している文字列はどこにあるのか、考えてみてください。
pub fn content_type(path: &Path) -> &'static str {
    // &Path > 拡張子を&strで取り出す
    // &str > 小文字に揃える
    // String > match分岐
    // &'static str でcontent-typeを返す "image/png"など

    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "mp4" => "video/mp4",
        // 2026-12-11 追加（Claude）
        "pdf" => "application/pdf",
        "svg" => "image/svg+xml",
        // 文字のファイルは charset を付ける。付けないと、ブラウザが日本語を
        // Shift_JIS などと取り違えて文字化けすることがある
        "html" | "htm" => "text/html; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        // text/markdown だとダウンロードになるブラウザがあるので、プレーンテキストとして表示させる
        "md" => "text/plain; charset=utf-8",
        _ => DEFAULT_CONTENT_TYPE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ct(file: &str) -> &'static str {
        content_type(Path::new(file))
    }

    #[test]
    fn png() {
        assert_eq!(ct(r"D:\share\b\a.png"), "image/png");
    }

    #[test]
    fn jpg_と_jpeg_はどちらも_image_jpeg() {
        assert_eq!(ct("a.jpg"), "image/jpeg");
        assert_eq!(ct("a.jpeg"), "image/jpeg");
    }

    #[test]
    fn gif() {
        assert_eq!(ct("a.gif"), "image/gif");
    }

    #[test]
    fn webp() {
        assert_eq!(ct("a.webp"), "image/webp");
    }

    #[test]
    fn bmp() {
        assert_eq!(ct("a.bmp"), "image/bmp");
    }

    #[test]
    fn mp4() {
        assert_eq!(ct("a.mp4"), "video/mp4");
    }

    #[test]
    fn pdf() {
        assert_eq!(ct("a.pdf"), "application/pdf");
    }

    #[test]
    fn svg() {
        assert_eq!(ct("a.svg"), "image/svg+xml");
    }

    #[test]
    fn html_と_htm_は_utf8_の_text_html() {
        assert_eq!(ct("a.html"), "text/html; charset=utf-8");
        assert_eq!(ct("a.htm"), "text/html; charset=utf-8");
    }

    #[test]
    fn txt_と_md_は_utf8_のプレーンテキスト() {
        assert_eq!(ct("a.txt"), "text/plain; charset=utf-8");
        assert_eq!(ct("README.md"), "text/plain; charset=utf-8");
    }

    #[test]
    fn 大文字の拡張子も判定できる() {
        assert_eq!(ct("A.PNG"), "image/png");
        assert_eq!(ct("A.Jpeg"), "image/jpeg");
    }

    #[test]
    fn ドットが複数あるときは最後の拡張子で判定する() {
        assert_eq!(ct("2026.11.07_a.png"), "image/png");
        assert_eq!(ct("a.png.txt"), "text/plain; charset=utf-8");
        assert_eq!(ct("a.png.zip"), DEFAULT_CONTENT_TYPE);
    }

    #[test]
    fn 日本語のファイル名でも判定できる() {
        assert_eq!(ct(r"D:\share\b\2026\日本語 ファイル.jpg"), "image/jpeg");
    }

    #[test]
    fn 知らない拡張子は_octet_stream() {
        assert_eq!(ct("a.xyz"), DEFAULT_CONTENT_TYPE);
    }

    #[test]
    fn 拡張子が無ければ_octet_stream() {
        assert_eq!(ct("noext"), DEFAULT_CONTENT_TYPE);
    }
}
