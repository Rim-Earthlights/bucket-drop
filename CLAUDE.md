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
    src/stable.rs          書き込み完了待ち（W-4）。サイズ・更新時刻の比較と、Windows の共有モード   ※本体は利用者が実装
    src/notice.rs          Outcome → 通知の文（Notice）（U-3）                     ※summarize / notice_for は Claude（課題の版は 83515bd）
    src/config.rs          設定の型（RawConfig / Config）と検証 validate（C-1）  ※validate は Claude（課題の版は 83515bd）
    src/config_file.rs     設定ファイルの読み込みとひな形の作成（C-2, C-3）
    src/worker.rs          処理キュー。Action を1つずつ実行して Outcome を返す（U-5, S-4）          ※run / upload / is_superseded は利用者が実装。spawn_s3（スレッドとランタイム）は Claude
  uploader-tray/           bin: トレイ常駐アプリ本体（exe 名は bucket-drop.exe）
docs/requirements.md       要件・受け入れ条件
scripts/install.ps1        ビルド → %LOCALAPPDATA%\Programs\bucket-drop にコピー → ログオン時の自動起動をタスクスケジューラに登録
README.md                  AWS 側のセットアップ（バケットポリシー、IAM、バージョニング）、インストール、設定
.cargo/config.toml         CRT の静的リンク（VCRUNTIME140.dll なしで動く単体 exe にする）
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
cargo run -p uploader-tray                          # 設定は %APPDATA%\bucket-drop\config.toml。変更を S3 に反映する（実際にアップロード・削除される）
cargo run -p uploader-tray -- --config <ファイル>   # 設定ファイルの場所を指定する（動作確認用）
cargo build --release                        # target\release\bucket-drop.exe（約15MB。lto、strip あり）
pwsh -File scripts\install.ps1               # インストールと自動起動の登録（利用者が実行する）
```

## 利用者と進め方（重要）

- 利用者は **Rust 初学者**（所有権を学んだあと、Option、Result、`?`、`match`、イテレータの `map`/`collect`、さらに `async`/`.await`、マッチガード、let-else、`if let`、クロージャ、ジェネリクス越しの呼び出しまで、課題を通して身につけてきた）。C# と TypeScript の経験がある。**会話もコードのコメントも日本語**。
- **分担**
  - **利用者が書く**: 純粋なロジック。Claude は次の手順で用意する。
    1. 型とシグネチャを決め、本体は `todo!()` にする。
    2. ルールとヒント（使えそうな標準ライブラリの関数）を doc コメントに書く。答えは書かない。あわせて「考えてみてほしいこと」を1つ添える（所有権まわりの問いが効果的だった）。
    3. テストを先に書く。テスト名は日本語。
    4. **テストが満たせることを、スクラッチ領域に書いた模範解答で確かめる。模範解答はリポジトリに入れない。**
  - **Claude が書く**: スレッドとランタイムの起動、SDK、トレイまわりのつなぎ込み。`async fn` の中身でも、ロジックが中心のものは利用者の課題にできる（ステップ3の練習で、ヒントだけで書けた）。書いたら、なぜその形になるのか（`move` クロージャ、`Arc`、チャンネルなど）を、コメントと会話の両方で説明する。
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
  - [x] 練習（利用者の希望。2026-11-20〜22）: Claude が書いた `stable.rs` の `snapshot` / `wait_until_stable` と、`worker.rs` の `is_superseded` / `run` / `upload` を `todo!()` に戻し、利用者がヒントだけで実装し直した。テスト計 66件が通り、**利用者の実装を本線にした**。
    - Claude が最初に書いた版はコミット `c34f8e8` にある（動作は同じ）。
    - [x] 利用者の実装に入れ替えたあと、実バケットで再確認した（2026-11-22。テスト用の監視ルート `D:/bd-test` で、画像の作成・上書き・削除。公開 URL も利用者が確認）。`main` に取り込み済み。
- [ ] ステップ4: トレイと通知、二重起動防止、設定ファイル（`%APPDATA%` に TOML。C-1〜C-3）、ログ（X-9）。ここまでで [必須] 項目をそろえ、旧アプリと置き換える。ブランチ `step4`。4つに区切って進める。
  - 利用者は、置き換えの前に **AWS 側（バケットとポリシー）を作り直すつもり**（2026-11-22）。バケット名や確認済みの権限を前提にしない。AWS 側には触らない。作り直しに使う README のセットアップ節（バケットポリシー例、IAM ポリシー例）は、頼まれたら先に書く。
  - [x] 4-1 設定ファイルとログ（C-1〜C-3、A-2、X-9）
    - [x] Claude: `config_file.rs`（読み込み、ひな形の作成、監視フォルダの存在確認）、`uploader-tray/src/logging.rs`（tracing。日ごとのファイル、14個まで）、`main.rs`（`--config <ファイル>` で場所を指定できる。ログは設定ファイルと同じフォルダの `logs\`）。`eprintln!` は tracing に置き換えた。
    - [x] `config.rs` の `validate`（テスト 15件）は、課題にする予定だったが Claude が実装した（下の 2026-12-10 の項）。
    - Claude が exe を動かして確かめるときは、`--config` でスクラッチ領域を指す。利用者の本物の `%APPDATA%` にひな形を作らない。
  - [ ] 4-2 トレイ、終了、一時停止と再開（U-1、U-2、W-5）。イベントループは `tao` 0.37（`tray-icon` 0.26 の例に合わせる。`winit` 0.31 は beta）。一時停止は変換スレッド側のフラグ（`Arc<AtomicBool>`）で行い、利用者が書いた `run` / `upload` のシグネチャは変えない。
    - [x] Claude: `uploader-tray/src/app.rs` を書いた（2026-11-22）。メニューは「監視を一時停止」（チェック付き）と「終了」。`run_return` を使い、終了時に main へ戻ってログを書き出す。アイコンは 2026-12-11 に `icon.rs`（コードで描く。監視中は青地に矢印とバケツ、一時停止中は灰色地に ‖ とバケツ。`set_icon` で切り替え）に替えた。模範解答入りのコピーで 12秒だけ起動し、結果がイベントループ経由でログに届くことは確認した。
    - [ ] **利用者による画面の確認が未実施**（2026-12-10 から起動できる）: アイコンとメニューの表示、一時停止のチェックとツールチップの切り替え、停止中に置いたファイルが上がらないこと、終了でアイコンが消えること。
    - 終了時に処理キューに残っている操作は、実行されずに捨てられる（今は割り切り）。
  - [ ] 4-3 通知（U-3、R-4、A-3）と二重起動防止（U-4）。起動時に認証情報を1回確かめて通知する（SDK は2回目以降 `already taken` という分かりにくい文を返すため）。利用者の課題の候補: `Outcome` から通知の題と本文を作る関数（長い日本語の理由を、文字の境界で安全に切る）。
    - 試作の結果（2026-11-22、利用者の PC）: トレイアイコンと日本語のメニューは表示された。PowerShell の ID の通知は出た。**未登録の独自 ID の通知は、`show()` が Ok を返すのに表示されない**。通知を出してすぐ終了しても表示された（終了直前のお知らせは通知でよい）。
    - 独自の ID を `HKCU\Software\Classes\AppUserModelId\<ID>` の `DisplayName` に登録すると、通知が出た。ただし**送り主には `DisplayName` ではなく ID そのものが表示された**。そこで、アプリ ID 自体を表示したい名前（`bucket-drop`）にしている。アプリは起動時に毎回この登録を行う。
    - [x] Claude（2026-11-22）: `uploader-tray/src/toast.rs`（ID の登録と通知）、二重起動防止（`single-instance`）、起動時の認証確認（`S3Store::check_credentials` と `Outcome::AuthFailed`。`spawn_s3` の中だけで行い、利用者の `run` は変えていない）、監視の開始・一時停止・再開の通知、設定のひな形作成とエラーの通知。
    - [x] `notice.rs` の `summarize` / `notice_for`（テスト 19件）は、課題にする予定だったが Claude が実装した（下の 2026-12-10 の項）。
    - 4-3 の画面での確認は、利用者が行う（Claude はログでの確認だけ。下の 2026-12-10 の項）: 監視開始の通知、アップロード・削除・失敗・警告の通知、送り主の名前が `bucket-drop` か、2つ目を起動すると通知が出て終了するか、存在しないプロファイルで認証失敗の通知が出るか（T-12）。
  - [x] **利用者の希望で、先に動かせる形にした（2026-12-10）**: 課題だった `validate` / `summarize` / `notice_for` は Claude が実装した（テスト計 113件）。課題の版（`todo!()` とテスト）はコミット `83515bd` にあり、あとで練習として `todo!()` に戻せる（ステップ3の練習と同じやり方）。
    - 2026-12-11: Content-Type に pdf / svg / html・htm / txt / md を追加した（Claude。テスト計 117件）。md は text/markdown だとダウンロードになるブラウザがあるので text/plain。
    - あわせて: exe 名を `bucket-drop.exe` に、CRT の静的リンク、release の lto/strip、`scripts/install.ps1`、`README.md`。
    - Claude が確かめたこと（release の exe、`--config` でスクラッチ領域、存在しないプロファイル）: 起動して常駐する、2つ目は終了コード 3 で終わる、認証失敗がログに出る（T-12 の経路）、監視ルート直下のファイルで R-4 の警告がログに出る。HKCU の `AppUserModelId\bucket-drop` は登録された。S3 には触れていない。
    - 未確認（利用者が画面と実バケットで確かめる）: 通知とトレイの見た目、一時停止、実バケットでの T-1〜T-15、`install.ps1` の実行。
  - [ ] 4-4 受け入れテスト T-1〜T-15 の通し。README は書いた（2026-12-10）。
  - コンソールを消す（`windows_subsystem = "windows"`）のは release ビルドだけにする。debug ビルドではコンソールを残す。
- [ ] それ以降: [推奨] と [検討] の項目（起動時の差分同期 X-4、URL のクリップボードコピー X-8 など）。

## crate の候補（未導入のもの）

`tray-icon` + `winit`（または `tao`）、`tauri-winrt-notification`、`arboard`、`serde` + `toml`、`tracing` + `tracing-appender`、`mime_guess`（S-2 を課題にするなら使わず自分で書く）

トレイのイベントループはメインスレッドで回す必要がある。tokio は別スレッドで動かし、両者はチャンネルでやりとりする設計にする。
