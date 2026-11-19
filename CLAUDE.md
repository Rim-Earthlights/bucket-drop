# CLAUDE.md

## このプロジェクト

Windows のタスクトレイに常駐するアプリ。監視フォルダ以下のファイルの追加・変更・削除を、AWS SDK で S3 に反映する。
旧アプリ（C# / .NET Framework 4.8 の WinForms で、AWS CLI を呼び出していた）を Rust で作り直している。旧リポジトリはアーカイブ済みで、このリポジトリから参照はしない。

- 利用者の運用: スクリーンショットツールの LightScreen で保存した画像を S3 に上げ、公開 URL で共有している。
- **要件と受け入れ条件は `docs/requirements.md` が正**。要件 ID（R-1, W-2, S-2, X-8 など）で参照する。
- 保存ルール: 監視ルート直下のフォルダ名がバケット名、その下の相対パスがキー（`D:\share\my-bucket\2026\a.png` → `s3://my-bucket/2026/a.png`）。

## 決まっていること

- 言語は Rust。理由は、小さい単体 exe がほしいことと、利用者本人の学習のため。
- **形態はトレイ常駐アプリ。Windows サービスにはしない。** 通知、クリップボード、ユーザーの `~/.aws` プロファイルを使うには、ユーザーのセッションで動く必要があるため。自動起動はタスクスケジューラなどで行う。
- **進め方は「まず置き換え、改修は後」**。要件メモの [必須] 項目で旧アプリと同じことができる状態を先に作り、[推奨] と [検討] の項目は後回しにする。ログ出力（X-9）だけは、置き換えた直後の不具合調査に要るので早めに入れたい。
- S3 は SDK で直接操作する。外部コマンドは起動しない。オブジェクト ACL は付けない（公開はバケットポリシーで行う）。
- **Content-Type を必ず設定する（S-2）**。旧アプリの CLI は自動で推測していたが、SDK は推測しない。設定しないと、ブラウザで開いたとき画像が表示されずダウンロードになる。

## 構成

```
Cargo.toml                 workspace（edition 2024, resolver 3）
crates/
  uploader-core/           lib: UI に依存しない中核（Windows でなくてもテストできる）
    src/mapping.rs         パス → S3Target{bucket,key}（R-1〜R-6）       ※利用者が実装
    src/change.rs          FsChange: Created / Modified / Removed / Renamed
    src/watcher.rs         notify-debouncer-full で監視 → FsChange を mpsc で送る（W-1, W-3）
    src/plan.rs            FsChange → Vec<Action>（Upload / Delete / Warn）（W-2, R-4）  ※利用者が実装
    src/content_type.rs    拡張子 → Content-Type（S-2）                   ※利用者が実装
    src/store.rs           trait ObjectStore（put / delete）。本物の S3 とテスト用の偽物を差し替える窓口
    src/s3.rs              ObjectStore の本番実装。aws-sdk-s3（S-1, S-3, S-5〜S-7, A-1, A-2）
    src/stable.rs          書き込み完了待ち（W-4）。サイズ・更新時刻の比較と、Windows の排他オープン
    src/worker.rs          処理キュー。Action を1つずつ実行して Outcome を返す（U-5, S-4）。spawn_s3 でスレッドごと起動
  uploader-tray/           bin: トレイ常駐アプリ本体。今はコンソールで動き、変更を S3 に反映して結果を表示する
docs/requirements.md       要件・受け入れ条件
```

- クレート名を `core` にしないこと。Rust 標準の `core` クレートと衝突する。
- watcher は、フォルダについての Created / Modified / Renamed を `is_dir()` で落としている。`my.bucket` や `2026.11` のようにドットを含むフォルダ名が、拡張子付きのファイルと区別できないため。
- `watcher::watch` の戻り値（`FolderWatcher`）は、drop すると監視が止まる。監視中は持ち続けること。
- Windows では、別フォルダへの移動が `Renamed` ではなく `Removed` と `Created` の組で届くことがある。どちらでも結果は「削除してからアップロード」になるので問題ない。
- スレッドは「監視 → 変換（plan）→ S3（tokio の current_thread ランタイム）→ メイン（結果の表示）」。処理キューは1本の FIFO で、これが U-5 の順序保証になっている。並行化するときは、同じキーの順序を別の方法で守ること。
- 処理キューは、同じキーへの操作が後ろに控えているアップロードを実行しない（1回の保存で Created と Modified が別々に届いても、アップロードと通知は1回）。
- S3 の Client はすべてパス形式（`force_path_style(true)`）。リージョンは GetBucketLocation（us-east-1 に問い合わせ）で解決する。HeadBucket は `s3:ListBucket` が要るので使わない。
- マルチパートは `aws-sdk-s3` で直接書いている。`aws-sdk-s3-transfer-manager` は開発者プレビュー（本番非推奨）なので使っていない。
- `S3Target` などの利用者が書いた型に derive を足したくなったら、勝手に足さずに会話で伝える。

## コマンド

```
cargo test                                   # 全テスト
cargo run -p uploader-tray -- <監視フォルダ> [AWS プロファイル名]   # 監視して、変更を S3 に反映する（実際にアップロード・削除される）
```

## 利用者と進め方（重要）

- 利用者は **Rust 初学者**（所有権を学んだあと、Option、Result、`?`、`match`、イテレータの `map`/`collect` まで、課題を通して身につけてきた）。C# と TypeScript の経験がある。**会話もコードのコメントも日本語**。
- **分担**
  - **利用者が書く**: 純粋なロジック。Claude は次の手順で用意する。
    1. 型とシグネチャを決め、本体は `todo!()` にする。
    2. ルールとヒント（使えそうな標準ライブラリの関数）を doc コメントに書く。答えは書かない。あわせて「考えてみてほしいこと」を1つ添える（所有権まわりの問いが効果的だった）。
    3. テストを先に書く。テスト名は日本語。
    4. **テストが満たせることを、スクラッチ領域に書いた模範解答で確かめる。模範解答はリポジトリに入れない。**
  - **Claude が書く**: 非同期処理、スレッド、SDK、トレイまわりのつなぎ込み。書いたら、なぜその形になるのか（`move` クロージャ、`Arc`、チャンネルなど）を、コメントと会話の両方で説明する。
- 利用者が課題に取り組んでいる間は、**答えのコードを出さない**。代わりに次のように手伝う。
  - コンパイラのエラーを一緒に読み、「expected / found」や note が何を言っているかを説明する。
  - 課題とは関係ない題材で、書き方の例を見せる（`collect` で Result にまとめる、`@` で値に名前を付ける、など）。
  - テストが落ちる理由を「今の結果と期待値」の表で見せ、直す場所だけを指す。
  - 調べても見つけにくい構文（例: `reason @ (A | B)`）は、先に教えてよい。
- 課題が通ったら、良かった点を具体的に挙げ、最初に出した「考えてみて」の答え合わせをする。
- 利用者が書いた学習用のコメント（調べたことのメモや URL）は消さない。

## 進捗

- [x] ステップ1: パスの変換（`mapping.rs`）。利用者が実装し、テスト 9件が通った。
- [x] ステップ2: フォルダ監視（`watcher.rs` は Claude、`plan.rs` は利用者）。テスト計 28件が通った。実際のフォルダでも動作を確認済み。
  - おまけ課題（`main.rs` で `plan::plan` を呼んで Action を表示する）も利用者が実装済み。
- [x] ステップ3: S3 へのアップロード
  - [x] Claude が書いた: tokio と aws-sdk-s3、処理キュー（U-5）、書き込み完了待ち（W-4）、リージョン解決（S-5）、成否の判定（S-4）、リトライ（S-7、SDK の標準リトライで最大5回）、マルチパート（S-3）。テスト計 55件。
  - [x] 実バケット（`rim.public-upload`、ap-northeast-1）で利用者が確認した（2026-11-19）: アップロードと Content-Type、削除、リネーム、日本語と空白を含む名前、113MB の mp4（マルチパート 7 パート、Content-Type 付き）。未確認: 失敗時の経路（マルチパートの中止、ネットワーク断でのリトライ。T-11）、別リージョンのバケット（T-14）。
  - [x] 利用者の課題: 拡張子から Content-Type を判定する（S-2、`content_type.rs`）。利用者が実装し、テスト 11件が通った（計 39件）。
  - [ ] **練習（任意、利用者の希望で 2026-11-20 に開始）**: ブランチ `practice-step3` で、Claude が書いた `stable.rs` と `worker.rs` の本体を `todo!()` に戻し、利用者が実装し直している。順番は その1 `snapshot` → その2 `wait_until_stable` → その3 `is_superseded` → その4 `run` → その5 `upload`。テストは計 66件（このブランチで 11件追加）。
    - 動く実装はブランチ `step3-content-type` のコミット `c34f8e8` にある。**これが答えなので、利用者に見せない**（`git diff step3-content-type` や `git show c34f8e8` の出力を会話に貼らない）。
    - `store.rs`（trait の定義）、`s3.rs`、`worker.rs` の `spawn_s3` と `drain` は、そのまま残してある。利用者は中身を読んでいない前提で進める。
    - 利用者の実装が通ったら、練習ブランチをそのまま本線にするか、元の実装に戻すかを利用者に聞く。
- [ ] ステップ4: トレイと通知、二重起動防止、設定ファイル（`%APPDATA%` に TOML。C-1〜C-3）、ログ（X-9）。ここまでで [必須] 項目をそろえ、旧アプリと置き換える。
- [ ] それ以降: [推奨] と [検討] の項目（起動時の差分同期 X-4、URL のクリップボードコピー X-8 など）。

## crate の候補（未導入のもの）

`tray-icon` + `winit`（または `tao`）、`tauri-winrt-notification`、`arboard`、`serde` + `toml`、`tracing` + `tracing-appender`、`mime_guess`（S-2 を課題にするなら使わず自分で書く）

トレイのイベントループはメインスレッドで回す必要がある。tokio は別スレッドで動かし、両者はチャンネルでやりとりする設計にする。
