//! AWS SDK で S3 を操作する。`ObjectStore` の本番用の実装。
//!
//! 対応する要件:
//!   S-1 SDK で PutObject / DeleteObject      S-2 Content-Type を付ける
//!   S-3 大きいファイルはマルチパート          S-4 成否は API の結果で決める
//!   S-5 バケットごとにリージョンを解決        S-6 ACL は付けない
//!   S-7 一時的な失敗は再試行                  A-1, A-2 認証は SDK 標準のチェーンとプロファイル

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::Path;

use aws_config::retry::RetryConfig;
use aws_config::{BehaviorVersion, Region, SdkConfig};
use aws_sdk_s3::Client;
use aws_sdk_s3::config::ProvideCredentials;
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::{ByteStream, Length};
use aws_sdk_s3::types::{ChecksumAlgorithm, CompletedMultipartUpload, CompletedPart};

use crate::mapping::S3Target;
use crate::store::{ObjectStore, PutError};

/// これ以上のサイズならマルチパートにする（S-3）。パート1つの大きさも同じにしている。
/// パートは最大 10,000 個なので、約 160GB まで扱える。
const PART_SIZE: u64 = 16 * 1024 * 1024;

/// 1つの API 呼び出しを最大で何回試すか（S-7）。初回を含む。
/// 再試行の間隔を指数的に延ばす処理（指数バックオフ）は SDK が行う。
const MAX_ATTEMPTS: u32 = 5;

/// GetBucketLocation を投げる先。どのリージョンのバケットについても、ここで答えが返る。
const LOCATOR_REGION: &str = "us-east-1";

pub struct S3Store {
    /// 認証情報や再試行の設定。リージョンごとの Client を作るときの元にする。
    base: SdkConfig,
    /// 設定で指定されたプロファイル名。エラーの文に入れるために覚えておく。
    profile: Option<String>,
    /// バケットのリージョンを調べるための Client。
    locator: Client,
    /// バケット名 → そのバケットのリージョン向けの Client（S-5 のキャッシュ）。
    clients: HashMap<String, Client>,
}

impl S3Store {
    /// `profile` は `~/.aws/credentials` のプロファイル名。None なら SDK の既定
    /// （環境変数 AWS_PROFILE、それも無ければ default）。
    ///
    /// ここでは認証情報をまだ読みに行かない。プロファイルが無いなどの認証エラーは、
    /// 最初の操作をしたときに、その操作の失敗として出る（A-3）。
    pub async fn new(profile: Option<&str>) -> Self {
        let mut loader = aws_config::defaults(BehaviorVersion::latest())
            // リージョンはバケットごとに自分で決めるので、設定ファイルに書いてなくても困らないようにする
            .region(Region::new(LOCATOR_REGION))
            .retry_config(RetryConfig::standard().with_max_attempts(MAX_ATTEMPTS));
        if let Some(name) = profile {
            loader = loader.profile_name(name);
        }
        let base = loader.load().await;

        let locator = client_for_region(&base, LOCATOR_REGION);
        S3Store {
            base,
            profile: profile.map(str::to_string),
            locator,
            clients: HashMap::new(),
        }
    }

    /// 認証情報を読み込めるかを確かめる（A-3）。S3 への通信はしない。
    ///
    /// 失敗したときの文は、1行目が要約（通知に出す）、2行目以降が SDK の詳しい説明（ログに残す）。
    pub async fn check_credentials(&self) -> Result<(), String> {
        let name = self.profile.as_deref().unwrap_or("default");
        let Some(provider) = self.base.credentials_provider() else {
            return Err(format!("プロファイル {name} の認証情報がありません"));
        };
        match provider.provide_credentials().await {
            Ok(_) => Ok(()),
            Err(e) => Err(format!(
                "プロファイル {name} の認証情報を読み込めませんでした\n{}",
                error_chain(&e)
            )),
        }
    }

    /// `bucket` があるリージョン向けの Client を返す。初回だけ S3 に問い合わせる。
    ///
    /// Client の中身は Arc（参照カウント付きの共有ポインタ）なので、clone しても
    /// 接続などは複製されず、同じものを指すハンドルが増えるだけ。
    /// clone して返すのは、`self` を借りたままにしないため。
    async fn client_for(&mut self, bucket: &str) -> Result<Client, String> {
        if let Some(client) = self.clients.get(bucket) {
            return Ok(client.clone());
        }

        let output = self
            .locator
            .get_bucket_location()
            .bucket(bucket)
            .send()
            .await
            .map_err(|e| describe("リージョンの確認（GetBucketLocation）", e))?;

        // 歴史的な理由で、us-east-1 は空（または無し）、eu-west-1 は "EU" と返ることがある
        let region = match output.location_constraint().map(|c| c.as_str()) {
            None | Some("") => "us-east-1",
            Some("EU") => "eu-west-1",
            Some(region) => region,
        };
        tracing::info!(bucket, region, "バケットのリージョンを確認しました");

        let client = client_for_region(&self.base, region);
        self.clients.insert(bucket.to_string(), client.clone());
        Ok(client)
    }
}

impl ObjectStore for S3Store {
    async fn put(&mut self, path: &Path, target: &S3Target, content_type: &str) -> Result<(), PutError> {
        let size = match tokio::fs::metadata(path).await {
            Ok(meta) => meta.len(),
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(PutError::FileGone),
            Err(e) => return Err(PutError::Failed(format!("ファイルを読めません: {e}"))),
        };

        let client = self.client_for(&target.bucket).await.map_err(PutError::Failed)?;

        let result = if size < PART_SIZE {
            put_single(&client, path, target, content_type).await
        } else {
            put_multipart(&client, path, size, target, content_type).await
        };
        result.map_err(PutError::Failed)
    }

    async fn delete(&mut self, target: &S3Target) -> Result<(), String> {
        let client = self.client_for(&target.bucket).await?;
        client
            .delete_object()
            .bucket(&target.bucket)
            .key(&target.key)
            .send()
            .await
            .map_err(|e| describe("削除（DeleteObject）", e))?;
        Ok(())
    }
}

/// `region` 向けの Client を作る。
fn client_for_region(base: &SdkConfig, region: &str) -> Client {
    let config = aws_sdk_s3::config::Builder::from(base)
        .region(Region::new(region.to_string()))
        // URL を https://s3.<region>.amazonaws.com/<bucket>/<key> の形にする。
        // `rim.public-upload` のようにドットを含むバケット名でも証明書エラーにならない（P-1 と同じ理由）。
        .force_path_style(true)
        .build();
    Client::from_conf(config)
}

/// 1回の PutObject でアップロードする。
async fn put_single(client: &Client, path: &Path, target: &S3Target, content_type: &str) -> Result<(), String> {
    // from_path はファイルを少しずつ読みながら送る（全体をメモリに載せない）。
    // 再試行のときは、SDK がファイルを先頭から読み直す。
    let body = ByteStream::from_path(path)
        .await
        .map_err(|e| format!("ファイルを読めません: {e}"))?;

    client
        .put_object()
        .bucket(&target.bucket)
        .key(&target.key)
        .content_type(content_type)
        .body(body)
        .send()
        .await
        .map_err(|e| describe("アップロード（PutObject）", e))?;
    Ok(())
}

/// マルチパートでアップロードする（S-3）。
///
/// 流れ: 開始（CreateMultipartUpload）→ パートを順に送る（UploadPart）→ 完了（CompleteMultipartUpload）。
/// パートの送信か完了で失敗したら中止（AbortMultipartUpload）する。中止しないと、送り済みのパートが
/// S3 に残り続けて、見えないまま課金される。
async fn put_multipart(
    client: &Client,
    path: &Path,
    size: u64,
    target: &S3Target,
    content_type: &str,
) -> Result<(), String> {
    let created = client
        .create_multipart_upload()
        .bucket(&target.bucket)
        .key(&target.key)
        // Content-Type は「開始」のときに付ける。パートや完了のときには付けられない
        .content_type(content_type)
        // 各パートを CRC32 で検証する。完了のときに、パートごとの値を渡す必要がある
        .checksum_algorithm(ChecksumAlgorithm::Crc32)
        .send()
        .await
        .map_err(|e| describe("アップロードの開始（CreateMultipartUpload）", e))?;
    let upload_id = created
        .upload_id()
        .ok_or("アップロードの開始（CreateMultipartUpload）: upload_id が返ってきませんでした")?;

    // パートを全部送り、完了を伝える。どちらかで失敗したら、下で中止する
    let result = match upload_parts(client, path, size, target, upload_id).await {
        Ok(parts) => client
            .complete_multipart_upload()
            .bucket(&target.bucket)
            .key(&target.key)
            .upload_id(upload_id)
            .multipart_upload(CompletedMultipartUpload::builder().set_parts(Some(parts)).build())
            .send()
            .await
            .map(|_| ())
            .map_err(|e| describe("アップロードの完了（CompleteMultipartUpload）", e)),
        Err(reason) => Err(reason),
    };
    // let-else: 成功ならここで return する。失敗のときだけ、理由を reason に取り出して先へ進む
    let Err(reason) = result else { return Ok(()) };

    let aborted = client
        .abort_multipart_upload()
        .bucket(&target.bucket)
        .key(&target.key)
        .upload_id(upload_id)
        .send()
        .await;
    match aborted {
        Ok(_) => Err(reason),
        // 中止にも失敗したら、両方の理由を伝える（パートが S3 に残っているため）
        Err(e) => Err(format!("{reason} / {}", describe("中止（AbortMultipartUpload）", e))),
    }
}

/// ファイルを PART_SIZE ごとに区切って、順に送る。完了のときに必要な「パートの一覧」を返す。
async fn upload_parts(
    client: &Client,
    path: &Path,
    size: u64,
    target: &S3Target,
    upload_id: &str,
) -> Result<Vec<CompletedPart>, String> {
    let mut parts = Vec::new();
    let mut offset = 0;
    // パート番号は 1 から始まる
    let mut part_number = 1;

    while offset < size {
        let length = PART_SIZE.min(size - offset);
        // ファイルの offset から length バイトだけを読むストリーム。
        // Exact なので、アップロード中にファイルが短くなっていたらエラーになる
        let body = ByteStream::read_from()
            .path(path)
            .offset(offset)
            .length(Length::Exact(length))
            .build()
            .await
            .map_err(|e| format!("ファイルを読めません: {e}"))?;

        let uploaded = client
            .upload_part()
            .bucket(&target.bucket)
            .key(&target.key)
            .upload_id(upload_id)
            .part_number(part_number)
            .checksum_algorithm(ChecksumAlgorithm::Crc32)
            .body(body)
            .send()
            .await
            .map_err(|e| describe(&format!("パート {part_number} の送信（UploadPart）"), e))?;

        parts.push(
            CompletedPart::builder()
                .part_number(part_number)
                .set_e_tag(uploaded.e_tag().map(str::to_string))
                .set_checksum_crc32(uploaded.checksum_crc32().map(str::to_string))
                .build(),
        );

        offset += length;
        part_number += 1;
    }
    Ok(parts)
}

/// SDK のエラーを、利用者に見せる文にする。
///
/// SDK のエラーをそのまま表示すると "service error" としか出ない。
/// S3 が返したエラーコード（AccessDenied など）とメッセージを取り出して、操作名と一緒に並べる。
/// S3 まで届かなかった場合（ネットワーク断、認証情報が無いなど）は、原因をたどって表示する。
fn describe<E, R>(operation: &str, error: SdkError<E, R>) -> String
where
    E: ProvideErrorMetadata + std::error::Error + 'static,
    R: std::fmt::Debug + Send + Sync + 'static,
{
    match error.as_service_error() {
        Some(service) => format!(
            "{operation}: {} [{}]",
            service.message().unwrap_or("理由は返ってきませんでした"),
            service.code().unwrap_or("コードなし"),
        ),
        None => format!("{operation}: {}", error_chain(&error)),
    }
}

/// エラーと、その原因（source）を順にたどって、": " でつないだ文にする。
///
/// Rust のエラーは「原因のエラー」を中に持てる（C# の InnerException と同じ）。
/// SDK のエラーは外側が "dispatch failure" のような短い文で、知りたい内容は奥の原因に入っている。
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
