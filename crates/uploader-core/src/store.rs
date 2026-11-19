//! 「オブジェクトを置く・消す」という操作の窓口（trait）。
//!
//! 処理キュー（worker.rs）は、この trait だけを知っている。相手が本物の S3 かどうかは知らない。
//! - 本番では `s3::S3Store`（AWS SDK を呼ぶ）を渡す。
//! - テストでは、呼ばれた内容を記録するだけの偽物を渡す。
//!
//! こうしておくと、キューの順序や成否の扱いを、ネットワークなしでテストできる。
//! C# や TypeScript の interface と同じ役割。

use std::path::Path;

use crate::mapping::S3Target;

/// アップロードに失敗した理由。
#[derive(Debug, PartialEq, Eq)]
pub enum PutError {
    /// アップロードしようとしたら、ローカルのファイルがもう無かった。
    /// 作ってすぐ消える一時ファイルで起きる。失敗ではなく「何もしなかった」として扱う。
    FileGone,
    /// それ以外の失敗。中身は利用者に見せる理由（操作名とエラーの内容）。
    Failed(String),
}

/// オブジェクトの置き場所。
///
/// メソッドが `&mut self` なのは、実装側がキャッシュ（バケットごとのリージョン）を
/// 書き換えられるようにするため。処理キューは1つずつ順番に呼ぶので、`&mut` で困らない。
///
/// `async fn` を trait に書くと「呼び出し側が別スレッドへ送れるか（Send）を指定できない」という
/// 警告が出る。このアプリでは処理キューを1本のスレッドの中だけで動かすので、気にしなくてよい。
#[allow(async_fn_in_trait)]
pub trait ObjectStore {
    /// ローカルの `path` の中身を `target` に置く。`content_type` を必ず付ける（S-2）。
    async fn put(&mut self, path: &Path, target: &S3Target, content_type: &str) -> Result<(), PutError>;

    /// `target` を消す。失敗したら、利用者に見せる理由を返す。
    async fn delete(&mut self, target: &S3Target) -> Result<(), String>;
}
